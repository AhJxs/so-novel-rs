//! 导出器统一抽象 + 共用工具。
//!
//! 三层流程：`render` 把章节正文渲染成目标格式字符串 → `write_chapter_files` 写入临时章节目录
//! (文件名形如 `001_标题.html` / `001_.html` / `001_标题.txt`) → `load_chapter_files` 按序读回
//! 内存 → `Exporter` 的具体实现 (txt/html/epub/pdf/md) 消费内存章节、输出最终成品。
//!
//! 写盘 + 读回只在下载链路用于断点续传；工具页等新调用方可直接构造 [`RenderedChapter`]。
//!
//! 本层只做**同步**文件 IO；网络下载（如 EPUB 封面字节）由调用方或 epub.rs 自己处理。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result};
use regex::Regex;
use thiserror::Error;

use crate::config::ExportFormat;
use crate::models::BookDetail;
use crate::utils::fs;

/// 导出阶段的统一错误。
#[derive(Debug, Error)]
pub enum ExportError {
    /// 没有任何可合并的章节（目录不存在、为空或全是 `0_` 辅助文件）。
    #[error("没有可合并的章节")]
    NoChapters,
    /// 读写章节文件或输出文件失败。
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    /// EPUB 构建失败。
    #[error("EPUB 生成失败: {0}")]
    Epub(String),
    /// ZIP 容器打包失败。
    #[error("ZIP 打包失败: {0}")]
    Zip(String),
    /// 目标编码不支持或转换失败。
    #[error("编码转换失败: {0}")]
    Encoding(String),
    /// PDF 排版 / 生成失败。
    #[error("PDF 生成失败: {0}")]
    Pdf(String),
}

/// 导出器统一接口。
///
/// 实现方消费调用方渲染好的章节（按 `order` 升序），写入 `out_dir`
/// 下的最终成品（`<书名>(<作者>).<ext>` 或一个目录）。返回成品路径。
pub trait Exporter {
    /// 文件扩展名（不带点）：`txt`/`html`/`epub`。`html` 模式实际产物是 zip。
    fn ext(&self) -> &'static str;

    /// 执行合并，并把“已完成章数”报给调用方（进度条用）。每处理完一章回调一次，
    /// 回调参数从 1 递增到 `chapters.len()`。
    ///
    /// 这是唯一的必需实现；[`Self::merge`] / [`Self::merge_with_cover`] 都是它的便捷包装。
    ///
    /// # Errors
    ///
    /// 章节为空或写成品失败时返回 [`ExportError`]。
    fn merge_with_progress(
        &self,
        book: &BookDetail,
        chapters: &[RenderedChapter],
        out_dir: &Path,
        cover_bytes: Option<&[u8]>,
        on_chapter: &mut dyn FnMut(usize),
    ) -> Result<PathBuf, ExportError>;

    /// 执行合并（不带封面）。
    ///
    /// # Errors
    ///
    /// 章节为空或写成品失败时返回 [`ExportError`]。
    fn merge(
        &self,
        book: &BookDetail,
        chapters: &[RenderedChapter],
        out_dir: &Path,
    ) -> Result<PathBuf, ExportError> {
        self.merge_with_progress(book, chapters, out_dir, None, &mut |_| {})
    }

    /// 带封面的合并入口。默认实现忽略封面；EPUB 用它把封面字节写入电子书。
    /// `cover_bytes`：调用方（调度层）负责下载，失败时传 `None`，实现者降级为不带封面继续。
    ///
    /// # Errors
    ///
    /// 章节为空或写成品失败时返回 [`ExportError`]。
    fn merge_with_cover(
        &self,
        book: &BookDetail,
        chapters: &[RenderedChapter],
        out_dir: &Path,
        cover_bytes: Option<&[u8]>,
    ) -> Result<PathBuf, ExportError> {
        self.merge_with_progress(book, chapters, out_dir, cover_bytes, &mut |_| {})
    }
}

/// 按 `ExportFormat` 选择导出器。Pdf 走 `pdf_oxide` 真生成 PDF（章节文件由
/// `render_chapter(target=Pdf)` 写成 Html，`PdfExporter` 内部再合并成 PDF）；
/// Markdown 由 `md.rs` 输出单个 `.md`（含 YAML front matter、TOC 与 `<a id="chapter-N">` 锚点）。
#[must_use]
pub fn exporter_for(format: ExportFormat, txt_encoding: &str) -> Box<dyn Exporter + Send + Sync> {
    match format {
        ExportFormat::Txt => Box::new(super::txt::TxtExporter::new(txt_encoding)),
        ExportFormat::Html => Box::new(super::html::HtmlExporter),
        ExportFormat::Epub => Box::new(super::epub::EpubExporter),
        ExportFormat::Pdf => Box::new(super::pdf::PdfExporter),
        ExportFormat::Markdown => Box::new(super::md::MdExporter),
    }
}

/// 把"已渲染章节"写入 `chapters_dir`（文件名前缀为前导零 order），返回写入的文件总数。
///
/// 命名约定与 Java 端 `Crawler#generateChapterPath` 一致：`html`/`pdf` → `001_.html`
/// （下划线后无标题，便于翻页脚本拼前缀），`txt` → `001_<标题>.txt`，`epub` → `001_<标题>.html`。
///
/// # Errors
///
/// 创建章节目录或写入某个章节文件失败时返回带路径上下文的错误。
pub fn write_chapter_files(
    chapters_dir: &Path,
    rendered: &[RenderedChapter],
    format: ExportFormat,
) -> Result<usize> {
    if !chapters_dir.exists() {
        std::fs::create_dir_all(chapters_dir)
            .with_context(|| format!("create chapters dir: {}", chapters_dir.display()))?;
    }
    let total = rendered.len();
    let digit_count = total.to_string().len().max(3); // 至少 3 位

    for ch in rendered {
        let order = pad_zero(ch.order, digit_count);
        let safe_title = fs::sanitize_filename(&ch.title);
        let filename = match format {
            ExportFormat::Html | ExportFormat::Pdf => format!("{order}_.html"),
            ExportFormat::Txt => format!("{order}_{safe_title}.txt"),
            ExportFormat::Epub => format!("{order}_{safe_title}.html"),
            ExportFormat::Markdown => format!("{order}_{safe_title}.md"),
        };
        let path = unique_path(chapters_dir, &filename);
        std::fs::write(&path, &ch.body)
            .with_context(|| format!("write chapter file {}", path.display()))?;
    }
    Ok(total)
}

/// 把单章写入 `chapters_dir`（并发安全：order 唯一不会冲突）。不检查文件是否已存在
/// （全新下载不可能冲突），省掉每章一次额外 syscall。
///
/// # Errors
///
/// 写章节文件失败时返回对应的 `std::io::Error`。
pub fn write_single_chapter(
    dir: &Path,
    order: u32,
    title: &str,
    body: &str,
    format: ExportFormat,
    total_chapters: usize,
) -> std::io::Result<PathBuf> {
    let digit_count = total_chapters.to_string().len().max(3);
    let order_str = pad_zero(order, digit_count);
    let safe_title = fs::sanitize_filename(title);
    let filename = match format {
        ExportFormat::Html | ExportFormat::Pdf => format!("{order_str}_.html"),
        ExportFormat::Txt => format!("{order_str}_{safe_title}.txt"),
        ExportFormat::Epub => format!("{order_str}_{safe_title}.html"),
        ExportFormat::Markdown => format!("{order_str}_{safe_title}.md"),
    };
    let path = dir.join(&filename);
    std::fs::write(&path, body)?;
    Ok(path)
}

/// 按"前缀数字"升序枚举目录下的章节文件。
///
/// # Errors
///
/// 目录不可读时返回 [`ExportError`]。
pub fn sort_chapter_files(dir: &Path) -> Result<Vec<PathBuf>, ExportError> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();

    files.sort_by_key(|p| chapter_order_from_path(p).unwrap_or(u32::MAX));
    Ok(files)
}

/// 读取章节缓存目录，按顺序号排序并跳过 `0_` 辅助文件。
///
/// 标题来源：TXT / Markdown / EPUB 取文件名第一个 `_` 之后的部分；
/// HTML / PDF 优先取正文 `<title>`，再取 `<h1>`，最后回退文件名。
///
/// # Errors
///
/// 读取目录或章节文件失败时返回 [`ExportError::Io`]；没有章节时返回
/// [`ExportError::NoChapters`]。
pub fn load_chapter_files(
    dir: &Path,
    format: ExportFormat,
) -> Result<Vec<RenderedChapter>, ExportError> {
    load_chapter_files_impl(dir, format, None)
}

/// 只读取 `expected_orders` 里的章节，并保留文件名里的真实 `order`。
///
/// 同一 `order` 有多个文件时取修改时间最新的一个：站点改标题后重下会留下
/// `001_旧标题` / `001_新标题`，按目录顺序读取会把两章都导出。
///
/// # Errors
///
/// 目录不可读、章节文件读取失败或没有任何匹配章节时返回 [`ExportError`]。
pub fn load_chapter_files_filtered(
    dir: &Path,
    format: ExportFormat,
    expected_orders: &[u32],
) -> Result<Vec<RenderedChapter>, ExportError> {
    let expected: std::collections::HashSet<u32> = expected_orders.iter().copied().collect();
    load_chapter_files_impl(dir, format, Some(&expected))
}

fn load_chapter_files_impl(
    dir: &Path,
    format: ExportFormat,
    expected: Option<&std::collections::HashSet<u32>>,
) -> Result<Vec<RenderedChapter>, ExportError> {
    // order -> (mtime, path)。目录可能被上一次任务污染，先按 order 去重再读。
    let mut latest: HashMap<u32, (std::time::SystemTime, PathBuf)> = HashMap::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() || !has_format_ext(&path, format) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with("0_") {
            continue;
        }
        let Some(order) = chapter_order_from_path(&path) else {
            continue;
        };
        if expected.is_some_and(|set| !set.contains(&order)) {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        match latest.get_mut(&order) {
            Some((old_mtime, old_path)) => {
                // mtime 相同（粗粒度文件系统）时用路径做确定性兜底。
                if (mtime, &path) > (*old_mtime, old_path) {
                    *old_mtime = mtime;
                    *old_path = path;
                }
            }
            None => {
                latest.insert(order, (mtime, path));
            }
        }
    }

    let mut ordered: Vec<(u32, PathBuf)> = latest
        .into_iter()
        .map(|(order, (_, path))| (order, path))
        .collect();
    ordered.sort_by_key(|(order, _)| *order);

    let mut chapters = Vec::with_capacity(ordered.len());
    for (order, path) in ordered {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let body = std::fs::read_to_string(&path)?;
        let mut title = match format {
            ExportFormat::Html | ExportFormat::Pdf => extract_body_title(&body).unwrap_or_default(),
            ExportFormat::Txt | ExportFormat::Markdown | ExportFormat::Epub => String::new(),
        };
        if title.trim().is_empty() {
            title = title_from_filename(name);
        }
        if title.is_empty() {
            title = format!("第 {order} 章");
        }
        chapters.push(RenderedChapter { order, title, body });
    }
    if chapters.is_empty() {
        return Err(ExportError::NoChapters);
    }
    Ok(chapters)
}

fn chapter_order_from_path(path: &Path) -> Option<u32> {
    path.file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.split('_').next())
        .and_then(|s| s.parse::<u32>().ok())
}

fn has_format_ext(path: &Path, format: ExportFormat) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match format {
        ExportFormat::Txt => ext == "txt",
        ExportFormat::Markdown => ext == "md",
        ExportFormat::Html | ExportFormat::Pdf => ext == "html",
        ExportFormat::Epub => ext == "html" || ext == "xhtml",
    }
}

fn title_from_filename(name: &str) -> String {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    match stem.split_once('_') {
        Some((_, title)) => title.trim().to_string(),
        None => stem.trim().to_string(),
    }
}

fn extract_body_title(body: &str) -> Option<String> {
    static TITLE_RE: LazyLock<Regex> =
        LazyLock::new(|| compile_static_re(r"(?is)<title[^>]*>(.*?)</title>"));
    static H1_RE: LazyLock<Regex> =
        LazyLock::new(|| compile_static_re(r"(?is)<h1[^>]*>(.*?)</h1>"));
    for re in [&*TITLE_RE, &*H1_RE] {
        if let Some(cap) = re.captures(body) {
            let title = strip_html_tags(&cap[1]);
            if !title.is_empty() {
                return Some(title);
            }
        }
    }
    None
}

/// 工厂：用书名 + 作者构造目录名。与 Java 端
/// `"%s (%s) %s".formatted(bookName, author, extName.toUpperCase())` 一致。
#[must_use]
pub fn build_book_dir_name(book: &BookDetail, format: ExportFormat) -> String {
    let raw = format!(
        "{} ({}) {}",
        book.book_name,
        book.author,
        format.as_lower().to_uppercase()
    );
    fs::sanitize_filename(&raw)
}

/// 单个已渲染章节。
///
/// `title` 是 `ChapterFilter` 重写过的最终标题。
#[derive(Debug, Clone)]
pub struct RenderedChapter {
    /// 章节顺序号（1-based），决定输出文件排序。
    pub order: u32,
    /// 经过 `ChapterFilter` 重写后的最终标题。
    pub title: String,
    /// 渲染后的正文 HTML / 文本。
    pub body: String,
}

/// 如果 `dir/filename` 已存在，追加 ` (1)` / ` (2)` 后缀直到不冲突。
/// 正常路径（无冲突）零开销：只做一次 `exists()` 检查。
#[must_use]
pub fn unique_path(dir: &Path, filename: &str) -> PathBuf {
    let path = dir.join(filename);
    if !path.exists() {
        return path;
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("chapter");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("html");
    for i in 1u32.. {
        let candidate = dir.join(format!("{stem} ({i}).{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

pub(crate) fn pad_zero(n: u32, width: usize) -> String {
    let s = n.to_string();
    if s.len() >= width {
        s
    } else {
        let mut out = String::with_capacity(width);
        for _ in 0..(width - s.len()) {
            out.push('0');
        }
        out.push_str(&s);
        out
    }
}

// 正则由源码字面量构造，编译期确定能编译；用 `match` 走 panic 路径避免 `clippy::expect_used`。
// panic 即设计：字面量写错是程序员错误，启动期炸出来比在 lazy init 崩在半成品状态更易诊断。
#[allow(
    clippy::panic,
    reason = "static regex literal must compile; failure = programmer error"
)]
fn compile_static_re(pattern: &'static str) -> Regex {
    match Regex::new(pattern) {
        Ok(re) => re,
        Err(e) => panic!("static regex `{pattern}` should compile: {e}"),
    }
}

/// 极简 HTML 标签清理（仅用于 intro 文本）：删除 `<...>`、HTML 实体、多余空白。
/// 不引入 ammonia / scraper（intro 一般几百字，正则足够）。
pub(crate) fn strip_html_tags(s: &str) -> String {
    static TAG_RE: LazyLock<Regex> = LazyLock::new(|| compile_static_re(r"(?s)<[^>]+>"));
    static ENTITY_RE: LazyLock<Regex> = LazyLock::new(|| compile_static_re(r"&[^;]+;"));
    static WS_RE: LazyLock<Regex> = LazyLock::new(|| compile_static_re(r"\s+"));

    let no_tag = TAG_RE.replace_all(s, "").into_owned();
    let no_ent = ENTITY_RE.replace_all(&no_tag, "").into_owned();
    WS_RE.replace_all(&no_ent, " ").trim().to_string()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn load_chapter_files_sorts_and_skips_zero_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(
            dir.join("002_.html"),
            "<html><head><title>第二章</title></head><body><h1>第二章</h1><p>b</p></body></html>",
        )
        .unwrap();
        std::fs::write(
            dir.join("001_.html"),
            "<html><head><title>第一章</title></head><body><h1>第一章</h1><p>a</p></body></html>",
        )
        .unwrap();
        std::fs::write(dir.join("0_目录.txt"), "toc").unwrap();
        std::fs::write(dir.join("notes.txt"), "ignored").unwrap();

        let chapters = load_chapter_files(dir, ExportFormat::Html).unwrap();

        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].order, 1);
        assert_eq!(chapters[0].title, "第一章");
        assert!(chapters[0].body.contains("<p>a</p>"));
        assert_eq!(chapters[1].order, 2);
        assert_eq!(chapters[1].title, "第二章");
    }

    #[test]
    fn load_chapter_files_empty_returns_no_chapters() {
        let tmp = tempfile::tempdir().unwrap();
        let result = load_chapter_files(tmp.path(), ExportFormat::Txt);
        assert!(matches!(result, Err(ExportError::NoChapters)));
    }

    #[test]
    fn filtered_load_keeps_real_orders_and_newest_duplicate() {
        use std::time::{Duration, SystemTime};

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let old = dir.join("001_旧标题.txt");
        let new = dir.join("001_新标题.txt");
        std::fs::write(&old, "旧正文").unwrap();
        std::fs::write(&new, "新正文").unwrap();
        let old_file = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
        old_file
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        std::fs::write(dir.join("002_第二章.txt"), "第二章正文").unwrap();
        std::fs::write(dir.join("003_第三章.txt"), "第三章正文").unwrap();

        let chapters = load_chapter_files_filtered(dir, ExportFormat::Txt, &[1, 3]).unwrap();

        assert_eq!(chapters.len(), 2, "只应导出请求的 order");
        assert_eq!(
            chapters[0].order, 1,
            "order 必须来自文件名，不能按读取顺序重排"
        );
        assert_eq!(
            chapters[0].title, "新标题",
            "同 order 应取 mtime 最新的文件"
        );
        assert_eq!(chapters[0].body, "新正文");
        assert_eq!(chapters[1].order, 3);
        assert_eq!(chapters[1].body, "第三章正文");
    }

    #[test]
    fn pad_zero_basic() {
        assert_eq!(pad_zero(1, 3), "001");
        assert_eq!(pad_zero(99, 3), "099");
        assert_eq!(pad_zero(1234, 3), "1234"); // 超出位宽不截断
    }

    #[test]
    fn build_book_dir_name_includes_format() {
        let book = BookDetail {
            book_name: "起航".into(),
            author: "苹果".into(),
            ..BookDetail::default()
        };
        let s = build_book_dir_name(&book, ExportFormat::Epub);
        assert!(s.contains("起航"));
        assert!(s.contains("苹果"));
        assert!(s.contains("EPUB"));
    }

    #[test]
    fn build_book_dir_name_strips_path_separators() {
        let book = BookDetail {
            book_name: "a/b\\c".into(),
            author: "x".into(),
            ..BookDetail::default()
        };
        let s = build_book_dir_name(&book, ExportFormat::Txt);
        assert!(!s.contains('/'));
        assert!(!s.contains('\\'));
    }

    #[test]
    fn write_chapter_files_creates_padded_filenames_for_html() {
        let dir = tempfile::tempdir().unwrap();
        let rendered = vec![
            RenderedChapter {
                order: 1,
                title: "起".into(),
                body: "<html>1</html>".into(),
            },
            RenderedChapter {
                order: 2,
                title: "承".into(),
                body: "<html>2</html>".into(),
            },
        ];
        let count = write_chapter_files(dir.path(), &rendered, ExportFormat::Html).unwrap();
        assert_eq!(count, 2);
        assert!(dir.path().join("001_.html").exists());
        assert!(dir.path().join("002_.html").exists());
    }

    #[test]
    fn write_chapter_files_creates_titled_filenames_for_txt() {
        let dir = tempfile::tempdir().unwrap();
        let rendered = vec![RenderedChapter {
            order: 5,
            title: "起航".into(),
            body: "正文".into(),
        }];
        write_chapter_files(dir.path(), &rendered, ExportFormat::Txt).unwrap();
        assert!(dir.path().join("005_起航.txt").exists());
    }

    #[test]
    fn sort_chapter_files_by_numeric_prefix() {
        let dir = tempfile::tempdir().unwrap();
        for n in [10u32, 1, 2, 11] {
            let order_str = pad_zero(n, 3);
            std::fs::write(dir.path().join(format!("{order_str}_.html")), "x").unwrap();
        }
        let files = sort_chapter_files(dir.path()).unwrap();
        let names: Vec<_> = files
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(String::from))
            .collect();
        assert_eq!(
            names,
            vec!["001_.html", "002_.html", "010_.html", "011_.html"]
        );
    }

    #[test]
    fn sort_chapter_files_handles_zero_prefix() {
        // 0_ 前缀（封面、目录索引）排在最前面：sort 用 numeric prefix → 0 < 任何章节序号
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("001_.html"), "x").unwrap();
        std::fs::write(dir.path().join("0_目录.txt"), "x").unwrap();
        let files = sort_chapter_files(dir.path()).unwrap();
        let first = files[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(first.starts_with("0_"));
    }

    #[test]
    fn write_chapter_files_deduplicates_same_title() {
        let dir = tempfile::tempdir().unwrap();
        let rendered = vec![
            RenderedChapter {
                order: 1,
                title: "第1章 楔子".into(),
                body: "<html>first</html>".into(),
            },
            RenderedChapter {
                order: 1,
                title: "第1章 楔子".into(),
                body: "<html>second</html>".into(),
            },
        ];
        let count = write_chapter_files(dir.path(), &rendered, ExportFormat::Epub).unwrap();
        assert_eq!(count, 2);
        // 原文件 + 去重文件都应存在
        let original = dir.path().join("001_第1章 楔子.html");
        let deduped = dir.path().join("001_第1章 楔子 (1).html");
        assert!(original.exists(), "original missing");
        assert!(deduped.exists(), "deduped missing");
        assert_eq!(
            std::fs::read_to_string(&original).unwrap(),
            "<html>first</html>"
        );
        assert_eq!(
            std::fs::read_to_string(&deduped).unwrap(),
            "<html>second</html>"
        );
    }

    #[test]
    fn unique_path_returns_input_when_no_collision() {
        let dir = tempfile::tempdir().unwrap();
        let p = unique_path(dir.path(), "book.epub");
        assert_eq!(p, dir.path().join("book.epub"));
    }

    #[test]
    fn unique_path_adds_suffix_on_collision() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("book.epub"), b"old").unwrap();
        let p = unique_path(dir.path(), "book.epub");
        assert_eq!(p, dir.path().join("book (1).epub"));
    }

    #[test]
    fn unique_path_increments_suffix_chain() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("book.epub"), b"old").unwrap();
        std::fs::write(dir.path().join("book (1).epub"), b"old1").unwrap();
        let p = unique_path(dir.path(), "book.epub");
        assert_eq!(p, dir.path().join("book (2).epub"));
    }

    #[test]
    fn unique_path_preserves_extension() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("data.txt"), b"x").unwrap();
        let p = unique_path(dir.path(), "data.txt");
        assert_eq!(p, dir.path().join("data (1).txt"));
    }

    #[test]
    fn unique_path_handles_filename_without_extension() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README"), b"x").unwrap();
        let p = unique_path(dir.path(), "README");
        assert_eq!(p, dir.path().join("README (1).html"));
    }

    #[test]
    fn write_chapter_files_creates_titled_filenames_for_md() {
        let dir = tempfile::tempdir().unwrap();
        let rendered = vec![RenderedChapter {
            order: 5,
            title: "起航".into(),
            body: "## 起航\n\n正文\n\n".into(),
        }];
        write_chapter_files(dir.path(), &rendered, ExportFormat::Markdown).unwrap();
        assert!(dir.path().join("005_起航.md").exists());
    }

    #[test]
    fn write_single_chapter_uses_md_extension() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_single_chapter(dir.path(), 3, "楔子", "body", ExportFormat::Markdown, 10)
            .unwrap();
        assert_eq!(path, dir.path().join("003_楔子.md"));
    }
}
