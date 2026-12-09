//! 阶段二: 章节下载 + 导出
//!
//! 主流程: `download_book` 调 `resolve_book` 拿到 `BookDetail` + 章节列表, 然后调 `download_chapters`
//! 并发抓取 + 导出。关键路径: Semaphore 限并发 / per-task write / 取消用 `tokio::select`
//! 配合 reqwest future drop 实现零延迟中断。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rand::RngExt;
use reqwest::Client;
use tokio::sync::Semaphore;

use super::download_options::DownloadOptions;
use super::progress::Progress;
use super::resolve::{CrawlerError, ResolvedBook, resolve_book};
use super::retry as retry_mod;
use crate::config::AppConfig;
use crate::export::{self, RenderTarget};
use crate::models::{BookDetail, Chapter, Source};
use crate::parser::{ChapterError, TocError, parse_chapter};

/// 入口: 抓一本书并导出。**全 async**: 内部直接 await 各级 parser,
/// 配合 `tokio::select!` 让外部 `cancel` 信号瞬间中断 in-flight HTTP (reqwest 关闭连接)。
///
/// 返回成品文件路径 (一个 `.epub` / `.txt` / `.zip`)。
///
/// # Examples
///
/// ```ignore
/// let path = download_book(&cfg, &client, &source, &url, opts).await?;
/// println!("saved: {}", path.display());
/// ```
///
/// # Errors
///
/// `CrawlerError::BookDetail` / `Toc` 详情/目录解析失败; `EmptyToc` 目录返回 0 章;
/// `Cancelled` 用户取消; `Export` 导出失败。
#[tracing::instrument(
    name = "download_book",
    skip_all,
    fields(
        source_id = source.rule.id,
        source = %source.rule.name,
        %book_url,
    )
)]
pub async fn download_book(
    cfg: &AppConfig,
    client: &Client,
    source: &Source,
    book_url: &str,
    opts: DownloadOptions,
) -> Result<PathBuf, CrawlerError> {
    let cancel = opts.cancel.clone();
    let progress = opts.progress.clone();
    let notify = opts.notify.clone();

    let ResolvedBook {
        book,
        chapters: toc,
    } = resolve_book(cfg, client, source, book_url, &cancel).await?;

    if toc.is_empty() {
        // 真实失败: 书源返回 0 章, 无法继续。warn 让 trace_id 里有原因可查。
        tracing::warn!("download_book: 章节列表为空");
        return Err(CrawlerError::EmptyToc);
    }

    let book = Arc::new(book);
    let _ = progress.send(Progress::BookResolved {
        book: Arc::clone(&book),
        total_chapters: toc.len(),
    });
    if let Some(ref n) = notify {
        n();
    }

    if cancel.is_cancelled() {
        let _ = progress.send(Progress::Cancelled);
        if let Some(ref n) = notify {
            n();
        }
        return Err(CrawlerError::Cancelled);
    }

    download_chapters(cfg, client, source, &book, toc, opts).await
}

/// 阶段二: 下载指定章节 + 导出。
///
/// `chapters` 已由调用方按用户选择过滤过范围。
///
/// # Examples
///
/// ```ignore
/// let path = download_chapters(&cfg, &client, &source, &book, chapters, opts).await?;
/// ```
///
/// # Errors
///
/// `CrawlerError::Cancelled` 用户取消 (含 dispatch + drain 阶段); `EmptyToc` 全部章节失败 / 目录空;
/// `Export` 导出失败; `Io` 写盘失败。
#[tracing::instrument(
    name = "download_chapters",
    skip_all,
    fields(
        source_id = source.rule.id,
        source = %source.rule.name,
        book = %book.book_name,
        chapters = chapters.len(),
    )
)]
pub async fn download_chapters(
    cfg: &AppConfig,
    client: &Client,
    source: &Source,
    book: &BookDetail,
    chapters: Vec<Chapter>,
    opts: DownloadOptions,
) -> Result<PathBuf, CrawlerError> {
    let DownloadOptions {
        progress,
        cancel,
        notify,
    } = opts;

    if chapters.is_empty() {
        return Err(CrawlerError::EmptyToc);
    }

    let cf_bypass = if cfg.global.cf_bypass.trim().is_empty() {
        None
    } else {
        Some(cfg.global.cf_bypass.as_str())
    };

    let rule = Arc::clone(&source.rule);
    let cf_bypass_owned: Option<Arc<str>> = cf_bypass.map(Arc::from);

    let book_dir_name = export::build_book_dir_name(book, cfg.download.ext_name);
    let book_root = std::path::Path::new(&cfg.download.download_path).join(&book_dir_name);
    std::fs::create_dir_all(&book_root)?;
    // 每次任务一个独立子目录：导出只消费本次写出的文件，旧缓存 / 其他任务的
    // 同名章节不会混进成品。目录在任务结束时按 `preserve_chapter_cache` 清理。
    let chapters_dir = unique_chapter_run_dir(&book_root);
    std::fs::create_dir_all(&chapters_dir)?;

    let max_concurrent = compute_concurrency(source, chapters.len());
    let render_target: RenderTarget = cfg.download.ext_name.into();
    // 章节规则在整本书里共享；预检一次后由每个 task 从 `rule` 借用，不再逐章深拷贝。
    if rule.chapter.is_none() {
        return Err(CrawlerError::Toc(TocError::TocRuleMissing));
    }

    let semaphore = Arc::new(Semaphore::new(max_concurrent));
    let eff = source.effective_crawl.clone();
    // 源语言整本书共享，用 `Arc<str>` 免去逐章 `String` 深拷贝。
    let rule_lang: Arc<str> = Arc::from(source.rule.language.as_str());
    let mut handles = Vec::with_capacity(chapters.len());
    let chapter_count = chapters.len();
    let expected_orders: Vec<u32> = chapters.iter().map(|chapter| chapter.order).collect();

    let format = cfg.download.ext_name;
    let digit_count = expected_orders
        .iter()
        .copied()
        .max()
        .unwrap_or(1)
        .to_string()
        .len()
        .max(3);

    for chapter in chapters {
        if cancel.is_cancelled() {
            // dispatch 阶段被取消: 本次 run 目录里还没写过任何章节文件。
            cleanup_run_dir(&chapters_dir, cfg.download.preserve_chapter_cache);
            let _ = progress.send(Progress::Cancelled);
            if let Some(ref n) = notify {
                n();
            }
            return Err(CrawlerError::Cancelled);
        }
        let permit = Arc::clone(&semaphore);
        let client = client.clone();
        let rule = Arc::clone(&rule);
        let cf = cf_bypass_owned.as_ref().map(Arc::clone);
        let progress = progress.clone();
        let cancel = cancel.clone();
        let eff = eff.clone();
        let enable_retry = cfg.crawl.enable_retry;
        // 简繁转换需要源/目标语言: 源语言是整本共享的 `Arc<str>`, 目标语言 `Copy`。
        let rule_lang = Arc::clone(&rule_lang);
        let target_lang = cfg.global.language.to_book_target_lang();

        let ch_dir = chapters_dir.clone();
        let ch_format = format;
        let ch_digit_count = digit_count;
        let ch_notify = notify.clone();

        handles.push(tokio::spawn(async move {
            // 限并发。`acquire_owned` 在 Semaphore 不被 close 时永远成功, 但 API 返回 Result;
            // 防御性: 万一将来实现变化 / 有 close 信号, 把这一章记为 Failed 而不是 panic 整个任务。
            let _permit = match permit.acquire_owned().await {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("semaphore acquire 失败: {e}");
                    return ChapterOutcome::Failed;
                }
            };

            // 章节内随机间隔 (爬取礼貌性)。用 select! 配合 cancel —— 间隔常是 100ms-2s,
            // 取消应当瞬间响应, 不能傻等到 sleep 结束。
            let interval = {
                let lo = eff.min_interval_ms.max(1) as u64;
                let hi = eff.max_interval_ms.max(eff.min_interval_ms + 1) as u64;
                rand::rng().random_range(lo..=hi)
            };
            tokio::select! {
                biased;
                () = cancel.wait_cancelled() => return ChapterOutcome::Cancelled,
                () = tokio::time::sleep(Duration::from_millis(interval)) => {}
            }

            if cancel.is_cancelled() {
                return ChapterOutcome::Cancelled;
            }

            // 抓 + 重试。章节用 `Arc` 共享给每次尝试，避免每次重试深拷贝标题/URL。
            let chapter = Arc::new(chapter);
            let max_attempts = if enable_retry { eff.max_retries } else { 0 };
            let order = chapter.order;
            let title = chapter.title.clone();

            // 把章节抓取整段 (含重试) 和 cancel 信号 race; cancel 一来 future
            // 立刻被 drop, Client::send 关闭底层连接 — 真·零延迟。
            let fetch_future = retry_mod::retry_with_backoff(
                |_attempt| {
                    let client = client.clone();
                    let rule = Arc::clone(&rule);
                    let chapter = Arc::clone(&chapter);
                    let cf = cf.clone();
                    let cancel = cancel.clone();
                    async move {
                        if cancel.is_cancelled() {
                            return Err(ChapterError::Http("cancelled".to_string()));
                        }
                        parse_chapter(&client, &rule, &chapter, cf.as_deref()).await
                    }
                },
                max_attempts,
                // 重试间隔用 random_retry_interval_ms (同时受 retry-min / retry-max 约束, 与 Java 端
                // randomInterval(config, true) 一致); 自写 linear backoff 会忽略 retry-max 配置。
                move |_attempt| {
                    let dur = Duration::from_millis(crate::http::random_retry_interval_ms(&eff));
                    async move {
                        tokio::time::sleep(dur).await;
                    }
                },
            );

            let result = tokio::select! {
                biased;
                () = cancel.wait_cancelled() => {
                    return ChapterOutcome::Cancelled;
                }
                r = fetch_future => r,
            };

            match result {
                Ok(parsed) => {
                    let Some(rule_chapter) = rule.chapter.as_ref() else {
                        // 预检已保证存在；防御性处理，别让整本下载 panic。
                        tracing::error!(order, "章节规则在预检后消失");
                        return ChapterOutcome::Failed;
                    };
                    let (final_title, body) = export::render_chapter(
                        &parsed,
                        rule_chapter,
                        render_target,
                        &rule_lang,
                        target_lang,
                    );
                    if let Err(e) = export::write_single_chapter(
                        &ch_dir,
                        order,
                        &final_title,
                        &body,
                        ch_format,
                        ch_digit_count,
                    ) {
                        let reason = format!("章节文件写盘失败: {e}");
                        tracing::warn!(order, error = %e, "章节文件写盘失败");
                        let _ = progress.send(Progress::ChapterFailed {
                            index: order,
                            title: title.clone(),
                            reason,
                        });
                        if let Some(ref n) = ch_notify {
                            n();
                        }
                        return ChapterOutcome::Failed;
                    }
                    let _ = progress.send(Progress::ChapterDone {
                        index: order,
                        title: final_title,
                    });
                    if let Some(ref n) = ch_notify {
                        n();
                    }
                    ChapterOutcome::Done
                }
                Err(e) => {
                    let reason = format!("{e:#}");
                    // `sub=chapter:{order}` 让 grep `trace_id=N` 后能直接看到这次下载里所有失败的章节序号。
                    tracing::warn!(
                        order = order,
                        sub = %format!("chapter:{order}"),
                        title = %title,
                        error = %reason,
                        "章节解析失败"
                    );
                    let _ = progress.send(Progress::ChapterFailed {
                        index: order,
                        title: title.clone(),
                        reason,
                    });
                    if let Some(ref n) = ch_notify {
                        n();
                    }
                    ChapterOutcome::Failed
                }
            }
        }));
    }

    // 收尾: 用 select! race "全部 join" 与 "cancel"。
    // 用户取消 → 立即 abort 所有 chapter handle + 发 `Progress::Cancelled`; 正常完成 → 收 rendered。
    let mut rendered_count = 0usize;
    let drain_handles = async {
        for h in &mut handles {
            match h.await {
                Ok(ChapterOutcome::Done) => rendered_count += 1,
                Ok(ChapterOutcome::Failed | ChapterOutcome::Cancelled) => {}
                Err(join_err) => {
                    tracing::warn!("章节任务 join 失败: {join_err}");
                }
            }
        }
    };

    tokio::select! {
        biased;
        () = cancel.wait_cancelled() => {
            // 主动 abort 还在跑的章节 — 它们的 future 被 drop 后 reqwest 立刻关连接
            for h in &handles {
                h.abort();
            }
            cleanup_run_dir(&chapters_dir, cfg.download.preserve_chapter_cache);
            let _ = progress.send(Progress::Cancelled);
            if let Some(ref n) = notify { n() }
            return Err(CrawlerError::Cancelled);
        }
        () = drain_handles => {}
    }

    if cancel.is_cancelled() {
        cleanup_run_dir(&chapters_dir, cfg.download.preserve_chapter_cache);
        let _ = progress.send(Progress::Cancelled);
        if let Some(ref n) = notify {
            n();
        }
        return Err(CrawlerError::Cancelled);
    }
    if rendered_count == 0 {
        // 所有章节都失败：本次 run 目录没有可导出的内容，按配置清理。
        cleanup_run_dir(&chapters_dir, cfg.download.preserve_chapter_cache);
        return Err(CrawlerError::EmptyToc);
    }

    // 封面: 仅 EPUB 才下载; 失败 soft-skip。
    let cover_bytes = if matches!(render_target, RenderTarget::Epub) {
        download_cover(client, book.cover_url.as_deref()).await
    } else {
        None
    };

    let exporter = export::exporter_for(cfg.download.ext_name, &cfg.download.txt_encoding);
    let out_dir = std::path::Path::new(&cfg.download.download_path);
    // 章节文件仍落盘以支持断点续传; 合并前一次性读回内存, 导出器不再触碰目录。
    let chapters = export::load_chapter_files_filtered(
        &chapters_dir,
        cfg.download.ext_name,
        &expected_orders,
    )?;
    let final_path = exporter.merge_with_cover(book, &chapters, out_dir, cover_bytes.as_deref())?;

    cleanup_run_dir(&chapters_dir, cfg.download.preserve_chapter_cache);

    let _ = progress.send(Progress::Finished {
        output_path: final_path.clone(),
    });
    if let Some(ref n) = notify {
        n();
    }

    // 终态日志已由 ops/download.rs 覆盖; 这里留 debug 级用于排查"声称 1454 章只渲染 1400 章"之类的细节。
    // `book` / `chapters` 已在 `#[tracing::instrument]` 的 span 字段里 —— 不重复带。
    tracing::debug!(
        rendered = rendered_count,
        requested = chapter_count,
        output = %final_path.display(),
        "download_chapters: 渲染完成"
    );

    Ok(final_path)
}

/// 章节 task 的内部结果。
enum ChapterOutcome {
    Done,
    /// 失败原因已通过 `Progress::ChapterFailed` 推给 UI, 这里无需再带载荷。
    Failed,
    /// 取消时章节对象不再使用, 用 unit 变体。
    Cancelled,
}

/// 与 Java `Crawler` 中并发数计算一致: `Some(n)` 直接用但 ≤ 100; `None` (即 -1) 自动
/// = `min(50, toc.len())`; 任何情况下不超过章节数。
fn compute_concurrency(source: &Source, toc_len: usize) -> usize {
    let configured = source.effective_crawl.concurrency;
    let raw = match configured {
        Some(n) if n > 0 => n.min(100) as usize,
        _ => 50.min(toc_len.max(1)),
    };
    raw.min(toc_len.max(1)).max(1)
}

/// 为本次下载创建唯一的章节工作目录。
///
/// 用时间戳 + 进程内序号，避免同一本书并发下载 / 同一毫秒内重试时复用目录。
fn unique_chapter_run_dir(book_root: &std::path::Path) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    book_root.join(format!("chapters-{millis}-{}-{seq}", std::process::id()))
}

/// 任务结束（成功 / 取消 / 全失败）时清理本次 run 目录。
///
/// `preserve` 为 true 时保留已写出的章节文件；为 false 时整目录删除，
/// 免得下次导出或用户误以为这些是可用缓存。父目录只在为空时删除。
fn cleanup_run_dir(dir: &std::path::Path, preserve: bool) {
    if !preserve {
        if let Err(e) = std::fs::remove_dir_all(dir)
            && dir.exists()
        {
            tracing::warn!("清理章节工作目录失败（已忽略）: {} — {e}", dir.display());
        }
    } else if let Err(e) = std::fs::remove_dir(dir)
        && e.kind() != std::io::ErrorKind::DirectoryNotEmpty
        && e.kind() != std::io::ErrorKind::NotFound
    {
        // 空目录顺手删掉；非空（有章节）保留。
        tracing::warn!("清理空章节工作目录失败（已忽略）: {} — {e}", dir.display());
    }

    let Some(parent) = dir.parent() else {
        return;
    };
    let Ok(mut entries) = std::fs::read_dir(parent) else {
        return;
    };
    if entries.next().is_some() {
        return;
    }
    // read_dir 迭代器在 Windows 上持有目录句柄，显式 drop 再 remove。
    drop(entries);
    if let Err(e) = std::fs::remove_dir(parent) {
        tracing::warn!("清理空书籍目录失败（已忽略）: {} — {e}", parent.display());
    }
}

/// 下载封面字节 (EPUB 专属), 失败 soft-skip。
async fn download_cover(client: &Client, cover_url: Option<&str>) -> Option<Vec<u8>> {
    let url = cover_url?.trim();
    if url.is_empty() {
        return None;
    }
    let resp = match client
        .get(url)
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("封面下载失败（已忽略，将不带封面导出）: {e}");
            return None;
        }
    };
    if !resp.status().is_success() {
        tracing::warn!(
            "封面下载失败（已忽略，将不带封面导出）: HTTP {}",
            resp.status()
        );
        return None;
    }
    match crate::http::read_body_limited(resp, crate::http::MAX_IMAGE_BYTES).await {
        Ok(b) if !b.is_empty() => Some(b),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("封面下载失败（已忽略，将不带封面导出）: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::*;
    use crate::models::{Rule, RuleCrawl};

    fn make_source(concurrency: Option<u32>) -> Source {
        let cfg = AppConfig::default();
        let crawl = concurrency.map(|c| RuleCrawl {
            concurrency: Some(c),
            ..Default::default()
        });
        let rule = Rule {
            url: "https://x".into(),
            crawl,
            ..Rule::default()
        };
        Source::from(Arc::new(rule), &cfg)
    }

    #[test]
    fn concurrency_default_is_min_50_and_toc() {
        let s = make_source(None);
        assert_eq!(compute_concurrency(&s, 200), 50);
        assert_eq!(compute_concurrency(&s, 7), 7);
        // 0 章节也至少给 1 (避免 Semaphore::new(0))
        assert_eq!(compute_concurrency(&s, 0), 1);
    }

    #[test]
    fn concurrency_respects_rule_override_and_caps_at_100() {
        let s = make_source(Some(5));
        assert_eq!(compute_concurrency(&s, 200), 5);

        let huge = make_source(Some(500));
        assert_eq!(compute_concurrency(&huge, 200), 100);

        let s2 = make_source(Some(50));
        assert_eq!(compute_concurrency(&s2, 3), 3);
    }

    #[test]
    fn chapter_run_dirs_are_unique_and_nested_under_book_root() {
        let root = std::path::Path::new("C:/tmp/book");
        let first = unique_chapter_run_dir(root);
        let second = unique_chapter_run_dir(root);

        assert_ne!(first, second, "同一本书的两次任务不能共用工作目录");
        assert_eq!(first.parent(), Some(root));
        assert!(
            first
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("chapters-")
        );
    }
}
