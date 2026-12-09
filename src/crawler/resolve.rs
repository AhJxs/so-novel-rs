//! 阶段一: 详情 + 目录解析
//!
//! 返回 `(BookDetail, Vec<Chapter>)`, 供 UI 层展示章节列表、让用户选择范围后再调 [`super::download::download_chapters`]。
//! 详情 + 目录都包重试 (`retry_with_backoff`), 一次瞬态 HTTP 抖动不应让整本下载失败。

use std::time::Duration;

use reqwest::Client;
use thiserror::Error;

use super::download_options::CancelToken;
use super::retry::retry_with_backoff;
use crate::config::AppConfig;
use crate::models::{BookDetail, Chapter, Rule, Source};
use crate::parser::{BookError, TocError, parse_book_detail, parse_toc};
use crate::utils::zhconv::convert_book_meta_in_place;

/// 调度层错误。
///
/// 业务方用 `From<...>` 透传: 详情 / 章节 / 目录 / 导出 / IO / 取消各自一个变体,
/// 边界层（桌面 UI）按需映射到自己的展示错误。
///
/// # Examples
///
/// ```ignore
/// use crate::crawler::{CrawlerError, download_book};
/// match download_book(...).await {
///     Err(CrawlerError::Cancelled) => log.info("user cancelled"),
///     Err(CrawlerError::EmptyToc) => log.warn("no chapters"),
///     Err(e) => log.error!("{e:#}"),
///     Ok(p) => log.info!("done: {}", p.display()),
/// }
/// ```
#[derive(Debug, Error)]
pub enum CrawlerError {
    /// 详情页解析失败 (HTTP / CF / Parse / Selector 4 子类)。
    #[error("详情页解析失败: {0}")]
    BookDetail(#[from] BookError),
    /// 目录解析失败 (HTTP / CF / Parse / Selector 4 子类)。
    #[error("目录解析失败: {0}")]
    Toc(#[from] TocError),
    /// 目录解析成功但章节数为 0，整本无法下载。
    #[error("章节抓取全部失败 — 目录返回 0 章")]
    EmptyToc,
    /// 构造本书源专用 HTTP 客户端失败。
    #[error("HTTP 客户端构造失败: {0}")]
    Client(String),
    /// 标准库 IO 错误 (写盘 / `create_dir_all` 等)。
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    /// 导出阶段失败（写盘 / 排版）。
    #[error("导出失败: {0}")]
    Export(#[from] crate::export::ExportError),
    /// 用户主动取消，未产出文件。
    #[error("用户取消")]
    Cancelled,
    /// 请求的章节范围非法（越界或起止颠倒）。
    #[error("章节范围非法: {0}")]
    InvalidRange(String),
}

/// 阶段一结果：书籍元信息 + 目录章节列表。
pub struct ResolvedBook {
    /// 详情页解析并完成简繁转换的书籍元信息。
    pub book: BookDetail,
    /// 目录解析出的章节列表。
    pub chapters: Vec<Chapter>,
}

/// 阶段一: 获取书籍元信息 + 章节列表 (不开始下载)。
///
/// # Examples
///
/// ```ignore
/// let ResolvedBook { book, chapters } = resolve_book(&cfg, &client, &source, &url, &cancel).await?;
/// println!("{}: {} 章", book.book_name, chapters.len());
/// ```
///
/// # Errors
///
/// `CrawlerError::BookDetail` — 详情页解析失败 (含重试后仍失败); `CrawlerError::Toc` — 目录解析失败;
/// `CrawlerError::Cancelled` — 取消令牌触发。
#[tracing::instrument(
    name = "resolve_book",
    skip_all,
    fields(
        source_id = source.rule.id,
        source = %source.rule.name,
        %book_url,
    )
)]
pub async fn resolve_book(
    cfg: &AppConfig,
    client: &Client,
    source: &Source,
    book_url: &str,
    cancel: &CancelToken,
) -> Result<ResolvedBook, CrawlerError> {
    let cf_bypass = if cfg.global.cf_bypass.trim().is_empty() {
        None
    } else {
        Some(cfg.global.cf_bypass.as_str())
    };

    // 全局起点 cookie (整段粘贴) 仅供详情页末尾的 CoverUpdater 用; 详情页 fetch 本身不附 Cookie。
    let qidian_cookie = if cfg.cookie.qidian_cookie.trim().is_empty() {
        None
    } else {
        Some(cfg.cookie.qidian_cookie.as_str())
    };

    // 重试闭包只捕获引用 (全部是 Copy)，不必为每次 attempt clone Rule / URL / cookie。
    let rule: &Rule = &source.rule;
    let eff = &source.effective_crawl;
    let max_attempts = if cfg.crawl.enable_retry {
        eff.max_retries
    } else {
        0
    };

    // 取消不能编码成可重试错误：否则会继续 sleep + 重试，最坏拖到重试次数耗尽。
    // select! 在取消时直接丢弃重试 future（含 in-flight 请求）。
    let mut book = tokio::select! {
        biased;
        () = cancel.wait_cancelled() => return Err(CrawlerError::Cancelled),
        result = retry_with_backoff(
            |_attempt| async move {
                parse_book_detail(client, rule, book_url, cf_bypass, qidian_cookie).await
            },
            max_attempts,
            move |_attempt| {
                let dur = Duration::from_millis(crate::http::random_retry_interval_ms(eff));
                async move {
                    tokio::time::sleep(dur).await;
                }
            },
        ) => result.map_err(CrawlerError::BookDetail)?,
    };

    if cancel.is_cancelled() {
        return Err(CrawlerError::Cancelled);
    }

    let toc: Vec<Chapter> = tokio::select! {
        biased;
        () = cancel.wait_cancelled() => return Err(CrawlerError::Cancelled),
        result = retry_with_backoff(
            |_attempt| async move { parse_toc(client, rule, book_url, cf_bypass).await },
            max_attempts,
            move |_attempt| {
                let dur = Duration::from_millis(crate::http::random_retry_interval_ms(eff));
                async move {
                    tokio::time::sleep(dur).await;
                }
            },
        ) => result.map_err(CrawlerError::Toc)?,
    };

    // 书名/作者/简介 简繁转换在此集中做一次: UI (任务页 / 书库)、缓存目录名 (`build_book_dir_name`)、
    // 导出器 (EPUB metadata + 文件名 + TXT 首页 + HTML zip 名) 全部共享同一结果, 避免各自重写 + drift。
    // 目标语言从界面语言 (`Language`) 推 (English → ZhCn 兜底)。
    let target_lang = cfg.global.language.to_book_target_lang();
    convert_book_meta_in_place(&mut book, &source.rule.language, &target_lang);

    Ok(ResolvedBook {
        book,
        chapters: toc,
    })
}
