//! 日志系统：`tracing_subscriber` 的全局初始化 + 输出格式选择。
//!
//! - text 模式（默认）：人类可读文本 + ANSI 颜色；JSON 模式由 `LOG_FORMAT=json` 切换，
//!   生产/容器环境用，便于聚合栈 (Loki / ELK) parse
//! - env filter 走 `RUST_LOG`（默认 `info,so_novel_rs=debug`）
//! - 同时写本地文件 `~/.sonovel/logs/so-novel-rs.<date>.log`（按天滚动，保留 7 份）；
//!   Windows release 走 GUI subsystem 没有控制台，排查问题只能靠这份文件。
//!   `LOG_FILE=0` 可关闭，`SO_NOVEL_LOG_DIR` 可改目录。
//! - **`tracing_subscriber::init` 全局唯一，二次 init 会 panic**，须由 caller 自行保证：
//!   `main` 只在启动时调一次 `logger::init()`；返回的 guard 要活到进程结束。
//!
//! tracing macro 本身与 `TraceId` 链路（`app::trace`）不在本模块。

use std::path::{Path, PathBuf};

use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::format::{DefaultFields, FormatFields, Writer};
use tracing_subscriber::{EnvFilter, fmt};

/// 本地日志保留份数（按天滚动）。
const LOG_RETENTION_FILES: usize = 7;

/// 文件 layer 专用的字段格式器。
///
/// `tracing-subscriber` 按 `FormattedFields<N>` 的类型把 span 字段缓存进
/// span extensions；控制台和文件 layer 若都用默认的 `DefaultFields`，先注册的
/// 控制台会写入带 ANSI 的字段，文件 layer 直接复用同一份缓存，日志文件里就会
/// 出现 ESC 序列。换成独立类型后两边各存一份，文件侧由 `with_ansi(false)` 生成。
#[derive(Debug, Default, Clone, Copy)]
struct FileFields;

impl<'writer> FormatFields<'writer> for FileFields {
    fn format_fields<R: RecordFields>(
        &self,
        writer: Writer<'writer>,
        fields: R,
    ) -> std::fmt::Result {
        DefaultFields::new().format_fields(writer, fields)
    }
}

/// 日志输出格式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LogFormat {
    /// 人类可读文本 (开发期常用, 带 ANSI 颜色)。**默认**。
    #[default]
    Text,
    /// JSON 行输出 (生产/容器, 聚合栈 parse 友好)。
    Json,
}

impl std::str::FromStr for LogFormat {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "json" => Ok(Self::Json),
            "text" | "pretty" | "" => Ok(Self::Text),
            other => Err(format!("未知日志格式: {other:?}; 期望 text|json")),
        }
    }
}

/// 初始化全局 tracing subscriber (text-by-default)，返回文件日志的 flush guard。
///
/// `main` 必须把返回值绑定到变量（如 `let _log_guard = logger::init();`），
/// 进程退出时 guard 析构会把非阻塞队列刷入磁盘。文件日志不可用时返回 `None`，
/// 控制台日志仍然生效。
///
/// # Examples
///
/// ```no_run
/// // 启动时调一次; 二次 init 会 panic
/// so_novel_rs::logger::init();
/// tracing::info!("hello"); // 默认输出可读文本
/// ```
///
/// 切到 JSON: `LOG_FORMAT=json so-novel-rs ...`.
///
/// # Panics
///
/// `LOG_FORMAT` 是无效值时 panic；需非 panic 路径用 `init_with_format`。
#[must_use]
pub fn init() -> Option<WorkerGuard> {
    use std::str::FromStr;

    let format = std::env::var("LOG_FORMAT")
        .ok()
        .and_then(|s| LogFormat::from_str(&s).ok())
        .unwrap_or_default();
    match init_with_format(format) {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("logger init failed: {e}");
            None
        }
    }
}

/// 用显式配置初始化, 不读 env. 测试友好.
///
/// # Errors
///
/// 日志过滤表达式非法或全局 subscriber 已初始化时返回错误文案。
pub fn init_with_format(format: LogFormat) -> Result<Option<WorkerGuard>, String> {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,so_novel_rs=debug"));

    match format {
        LogFormat::Text => {
            let layer = fmt::layer()
                .with_target(true)
                .with_thread_ids(false)
                .with_file(false)
                .with_line_number(false)
                .with_ansi(true);
            let base = tracing_subscriber::registry().with(filter).with(layer);
            if let Some((writer, guard, dir)) = open_file_writer() {
                let file = fmt::layer()
                    .with_target(true)
                    .with_thread_ids(true)
                    .with_file(true)
                    .with_line_number(true)
                    .with_ansi(false)
                    .fmt_fields(FileFields)
                    .with_writer(writer);
                base.with(file)
                    .try_init()
                    .map_err(|e| format!("tracing subscriber init 失败: {e}"))?;
                log_file_ready(&dir);
                Ok(Some(guard))
            } else {
                base.try_init()
                    .map_err(|e| format!("tracing subscriber init 失败: {e}"))?;
                Ok(None)
            }
        }
        LogFormat::Json => {
            let layer = fmt::layer()
                .json()
                .with_current_span(true)
                .with_span_list(false)
                .with_target(true)
                .with_file(false)
                .with_line_number(false);
            let base = tracing_subscriber::registry().with(filter).with(layer);
            if let Some((writer, guard, dir)) = open_file_writer() {
                let file = fmt::layer()
                    .json()
                    .with_current_span(true)
                    .with_span_list(false)
                    .with_target(true)
                    .with_file(true)
                    .with_line_number(true)
                    .fmt_fields(FileFields)
                    .with_writer(writer);
                base.with(file)
                    .try_init()
                    .map_err(|e| format!("tracing subscriber init 失败: {e}"))?;
                log_file_ready(&dir);
                Ok(Some(guard))
            } else {
                base.try_init()
                    .map_err(|e| format!("tracing subscriber init 失败: {e}"))?;
                Ok(None)
            }
        }
    }
}

fn log_file_ready(dir: &Path) {
    tracing::info!(
        log_dir = %dir.display(),
        retention_files = LOG_RETENTION_FILES,
        "本地日志已启用"
    );
}

/// 打开按天滚动的日志文件；失败时返回 `None`（只保留控制台输出）。
fn open_file_writer() -> Option<(NonBlocking, WorkerGuard, PathBuf)> {
    if !file_logging_enabled(std::env::var("LOG_FILE").ok().as_deref()) {
        return None;
    }
    let dir = std::env::var_os("SO_NOVEL_LOG_DIR").map_or_else(
        || crate::config::ConfigPaths::discover().logs_dir,
        PathBuf::from,
    );
    match build_file_appender(&dir) {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            Some((writer, guard, dir))
        }
        Err(e) => {
            eprintln!("无法启用日志文件 {}: {e}", dir.display());
            None
        }
    }
}

fn build_file_appender(dir: &Path) -> Result<RollingFileAppender, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    Ok(RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_suffix("log")
        .max_log_files(LOG_RETENTION_FILES)
        .build(dir)?)
}

/// `LOG_FILE=0|off|false|no` 关闭文件日志；未设置时默认开启。
fn file_logging_enabled(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn log_format_parses_case_insensitive() {
        assert_eq!("text".parse::<LogFormat>().unwrap(), LogFormat::Text);
        assert_eq!("TEXT".parse::<LogFormat>().unwrap(), LogFormat::Text);
        assert_eq!("pretty".parse::<LogFormat>().unwrap(), LogFormat::Text);
        assert_eq!("".parse::<LogFormat>().unwrap(), LogFormat::Text);
        assert_eq!("json".parse::<LogFormat>().unwrap(), LogFormat::Json);
    }

    #[test]
    fn log_format_default_is_text() {
        assert_eq!(LogFormat::default(), LogFormat::Text);
    }

    #[test]
    fn log_format_rejects_unknown() {
        assert!("xml".parse::<LogFormat>().is_err());
    }

    #[test]
    fn file_logging_can_be_disabled_by_env_value() {
        assert!(file_logging_enabled(None));
        assert!(file_logging_enabled(Some("1")));
        assert!(file_logging_enabled(Some("text")));
        assert!(!file_logging_enabled(Some("0")));
        assert!(!file_logging_enabled(Some(" OFF ")));
        assert!(!file_logging_enabled(Some("false")));
        assert!(!file_logging_enabled(Some("no")));
    }

    #[test]
    fn file_appender_writes_and_flushes() {
        use std::io::Write as _;

        let dir = std::env::temp_dir().join(format!("so-novel-rs-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let appender = build_file_appender(&dir).expect("build rolling appender");
        let (mut writer, guard) = tracing_appender::non_blocking(appender);
        writeln!(writer, "hello from test").expect("write log line");
        drop(writer);
        drop(guard);

        let files: Vec<_> = std::fs::read_dir(&dir)
            .expect("read log dir")
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(files.len(), 1, "expected one log file, got {files:?}");
        let content = std::fs::read_to_string(&files[0]).expect("read log file");
        assert!(content.contains("hello from test"), "content: {content:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归：控制台 layer 带 ANSI 时，文件 layer 不能复用它的 span 字段缓存。
    #[test]
    fn file_layer_does_not_reuse_console_span_ansi() {
        use std::sync::{Arc, Mutex};

        use tracing_subscriber::layer::SubscriberExt as _;

        #[derive(Clone)]
        struct BufferWriter(Arc<Mutex<Vec<u8>>>);

        impl std::io::Write for BufferWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("lock buffer").extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for BufferWriter {
            type Writer = Self;

            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let console = BufferWriter(Arc::new(Mutex::new(Vec::new())));
        let file = BufferWriter(Arc::new(Mutex::new(Vec::new())));
        let subscriber = tracing_subscriber::registry()
            .with(fmt::layer().with_ansi(true).with_writer(console.clone()))
            .with(
                fmt::layer()
                    .with_ansi(false)
                    .fmt_fields(FileFields)
                    .with_writer(file.clone()),
            );

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("demo", path = "C:\\tmp");
            let _entered = span.enter();
            tracing::info!("hello");
        });

        let console_out =
            String::from_utf8(console.0.lock().expect("console buffer").clone()).expect("utf-8");
        let file_out =
            String::from_utf8(file.0.lock().expect("file buffer").clone()).expect("utf-8");
        assert!(
            console_out.contains('\u{1b}'),
            "console should keep color: {console_out:?}"
        );
        assert!(
            !file_out.contains('\u{1b}'),
            "file log must be ANSI-free: {file_out:?}"
        );
        assert!(
            file_out.contains("path"),
            "span fields missing in file log: {file_out:?}"
        );
    }
}
