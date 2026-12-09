//! `config.toml` 读写：`load_config` / `save_config` + 各种 TOML helper。
//!
//! 用 `toml_edit` 而非 serde：保留注释 + 字段顺序，UI 设置页写回不会洗掉用户注释。
//! 键名保持 kebab-case（`extname` / `min-interval`，与既有配置文件兼容）；"未指定"的
//! 整数字段一律用**键缺失**（`Option`）表示，不写哨兵值 —— `source-id` / `search-limit` /
//! `concurrency` 不写即视为未指定。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use toml_edit::{DocumentMut, Item, Table, value};

use super::defaults;
use super::types::{
    AppConfig, ExportFormat, FONT_SIZE_MAX, FONT_SIZE_MIN, Language, ProxyMode, ReaderTheme,
    ReadingMode, ThemeDynMode, ThemeKind, ThemePref,
};

/// 从 TOML 文档中取 `table.key` 对应的 `Item`。
fn toml_item<'a>(doc: &'a DocumentMut, table: &str, key: &str) -> Option<&'a Item> {
    toml_table(doc, table).and_then(|t| t.get(key))
}

/// 从 TOML 文档中取 `table` 对应的 `Table`。
pub fn toml_table<'a>(doc: &'a DocumentMut, table: &str) -> Option<&'a Table> {
    doc.get(table).and_then(|t| t.as_table())
}

/// 从 TOML 文档中取 `table.key` 对应的字符串值；空串视为 None。
fn toml_str(doc: &DocumentMut, table: &str, key: &str) -> Option<String> {
    toml_item(doc, table, key)
        .and_then(|v| v.as_str())
        .map(std::string::ToString::to_string)
        .filter(|s| !s.trim().is_empty())
}

fn toml_bool(doc: &DocumentMut, table: &str, key: &str) -> Option<bool> {
    toml_item(doc, table, key).and_then(Item::as_bool)
}

fn toml_int(doc: &DocumentMut, table: &str, key: &str) -> Option<i64> {
    toml_item(doc, table, key).and_then(Item::as_integer)
}

/// 读浮点（兼容 TOML 里写成整数 `16` 或浮点 `16.0` 两种形式）。
fn toml_float(doc: &DocumentMut, table: &str, key: &str) -> Option<f32> {
    let v = toml_item(doc, table, key)?;
    v.as_float()
        .map(|f| f as f32)
        // i 已由外层 `i32::try_from` clamp 到 i32 范围，i32→f32 只丢 9 位精度；
        // 配置值（端口 / 超时秒数）< 2^23 时无损。
        .or_else(|| {
            v.as_integer()
                .and_then(|i| i32::try_from(i).ok())
                .map(|i| (i as f64) as f32)
        })
        // TOML 合法接受 `nan` / `inf`，而 `f32::clamp` 对 NaN 原样返回——
        // 必须在解析层挡掉，否则越界值会被当成有效值传下去。
        .filter(|f| f.is_finite())
}

fn sat_i32(v: i64) -> i32 {
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

fn sat_u32(v: i64) -> u32 {
    v.max(0) as u32
}

fn sat_u16(v: i64) -> u16 {
    v.clamp(0, u16::MAX as i64) as u16
}

/// 加载收尾：把全局字号夹进 [`FONT_SIZE_MIN`, `FONT_SIZE_MAX`]，再校验整份配置。
///
/// 夹取必须发生在任何读取 `font_size` 之前（设置页 / 启动期 `themes::apply_font_size`），
/// 所以放在 `load_config` 这个唯一的反序列化出口；越界是用户手改配置，按 info 记录
/// 改前 / 改后。校验失败只 warn —— 桌面端约定启动不因配置失败而中断，用户改
/// `config.toml` 重启即可。
fn finalize(mut cfg: AppConfig) -> AppConfig {
    let requested = cfg.global.font_size;
    let clamped = requested.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX);
    // `clamp` 只回传原值或两个边界之一，逐位比较即可判断是否真的越界（避开 float_cmp）。
    if clamped.to_bits() != requested.to_bits() {
        tracing::info!(
            before = requested,
            after = clamped,
            "global.font-size 超出合法范围，已夹取"
        );
    }
    cfg.global.font_size = clamped;

    if let Err(error) = cfg.validate() {
        tracing::warn!(%error, "配置校验失败，使用已夹取的值继续启动");
    }
    cfg
}

/// 加载配置。文件不存在时返回 `Default::default()`。
///
/// # Examples
///
/// 启动路径见 `core::bootstrap`：`load_config(&paths.config_file)`。
///
/// # Errors
///
/// 文件读取失败 / `toml_edit` 语法错 / 字段类型转换失败，均由 `Context` 包装返回。
#[tracing::instrument(name = "config::load", skip_all, fields(path = %path.display()))]
pub fn load_config(path: &Path) -> Result<AppConfig> {
    if !path.exists() {
        return Ok(finalize(AppConfig::default()));
    }

    let content = std::fs::read_to_string(path)
        .with_context(|| format!("读取 config.toml 失败: {}", path.display()))?;
    let doc: DocumentMut = content
        .parse()
        .map_err(|e| anyhow::anyhow!("解析 config.toml 失败: {e}"))?;

    let mut cfg = AppConfig::default();

    // [global]：旧键 `[global].theme = "X"`（单一主题名）的兼容迁移在本函数末尾做。
    let theme_kind = toml_str(&doc, "global", "theme-kind");
    if let Some(v) = &theme_kind {
        cfg.global.theme_pref.kind = ThemeKind::parse(v);
    }
    if let Some(v) = toml_str(&doc, "global", "theme-name") {
        cfg.global.theme_pref.static_name = v;
    }
    if let Some(v) = toml_str(&doc, "global", "theme-dyn-mode") {
        cfg.global.theme_pref.dyn_mode = ThemeDynMode::parse(&v);
    }
    if let Some(v) = toml_str(&doc, "global", "theme-light") {
        cfg.global.theme_pref.dyn_light = v;
    }
    if let Some(v) = toml_str(&doc, "global", "theme-dark") {
        cfg.global.theme_pref.dyn_dark = v;
    }
    if let Some(v) = toml_str(&doc, "global", "language")
        && let Some(parsed) = Language::parse(&v)
    {
        cfg.global.language = parsed;
    }
    if let Some(v) = toml_str(&doc, "global", "gh-proxy") {
        cfg.global.gh_proxy = v;
    }
    if let Some(v) = toml_str(&doc, "global", "cf-bypass") {
        cfg.global.cf_bypass = v;
    }
    if let Some(v) = toml_bool(&doc, "global", "sidebar-collapsed") {
        cfg.global.sidebar_collapsed = v;
    }
    if let Some(v) = toml_float(&doc, "global", "font-size") {
        cfg.global.font_size = v;
    }

    if let Some(v) = toml_str(&doc, "download", "download-path") {
        cfg.download.download_path = v;
    }
    if let Some(v) = toml_str(&doc, "download", "extname") {
        cfg.download.ext_name = ExportFormat::parse(&v);
    }
    if let Some(v) = toml_str(&doc, "download", "txt-encoding") {
        cfg.download.txt_encoding = v;
    }
    if let Some(v) = toml_bool(&doc, "download", "preserve-chapter-cache") {
        cfg.download.preserve_chapter_cache = v;
    }

    cfg.source.search_limit = toml_int(&doc, "source", "search-limit").map(sat_i32);
    if let Some(v) = toml_bool(&doc, "source", "search-filter") {
        cfg.source.search_filter = v;
    }

    cfg.crawl.concurrency = toml_int(&doc, "crawl", "concurrency").map(sat_i32);
    if let Some(v) = toml_int(&doc, "crawl", "min-interval") {
        cfg.crawl.min_interval = sat_u32(v);
    }
    if let Some(v) = toml_int(&doc, "crawl", "max-interval") {
        cfg.crawl.max_interval = sat_u32(v);
    }
    if let Some(v) = toml_bool(&doc, "crawl", "enable-retry") {
        cfg.crawl.enable_retry = v;
    }
    if let Some(v) = toml_int(&doc, "crawl", "max-retries") {
        cfg.crawl.max_retries = sat_u32(v);
    }
    if let Some(v) = toml_int(&doc, "crawl", "retry-min-interval") {
        cfg.crawl.retry_min_interval = sat_u32(v);
    }
    if let Some(v) = toml_int(&doc, "crawl", "retry-max-interval") {
        cfg.crawl.retry_max_interval = sat_u32(v);
    }

    if let Some(v) = toml_str(&doc, "cookie", "qidian-cookie") {
        cfg.cookie.qidian_cookie = v;
    }

    // 旧键 `[proxy].enabled`（bool）迁移到新键 `[proxy].mode`（字符串）：`mode` 优先。
    // 两个键都在时以 `mode` 为准（用户手改过 mode 说明他知道新键）。
    if let Some(v) = toml_str(&doc, "proxy", "mode") {
        cfg.proxy.proxy_mode = ProxyMode::parse(&v);
    } else if let Some(v) = toml_bool(&doc, "proxy", "enabled") {
        cfg.proxy.proxy_mode = if v {
            ProxyMode::Manual
        } else {
            ProxyMode::None
        };
    }
    if let Some(v) = toml_str(&doc, "proxy", "host") {
        cfg.proxy.proxy_host = v;
    }
    if let Some(v) = toml_int(&doc, "proxy", "port") {
        cfg.proxy.proxy_port = sat_u16(v);
    }

    // [reader]：缺失整节时用默认值；读到的越界值统一 clamp，手改配置不会让排版崩掉。
    let mut reader = cfg.reader.clone();
    if let Some(v) = toml_float(&doc, "reader", "font-size") {
        reader.font_size = v;
    }
    if let Some(v) = toml_float(&doc, "reader", "line-height") {
        reader.line_height = v;
    }
    if let Some(v) = toml_float(&doc, "reader", "page-width") {
        reader.page_width = v;
    }
    if let Some(v) = toml_float(&doc, "reader", "paragraph-spacing") {
        reader.paragraph_spacing = v;
    }
    if let Some(v) = toml_bool(&doc, "reader", "indent") {
        reader.indent = v;
    }
    if let Some(v) = toml_str(&doc, "reader", "theme") {
        reader.theme = ReaderTheme::parse(&v);
    }
    if let Some(v) = toml_str(&doc, "reader", "default-mode") {
        reader.default_mode = ReadingMode::parse(&v);
    }
    if let Some(v) = toml_str(&doc, "reader", "font-family") {
        reader.font_family = v;
    }
    if let Some(v) = toml_int(&doc, "reader", "font-weight")
        && let Ok(weight) = u16::try_from(v)
    {
        reader.font_weight = weight;
    }
    cfg.reader = reader.clamped();

    let theme_kind_present = toml_table(&doc, "global")
        .and_then(|t| t.get("theme-kind"))
        .is_some();
    if !theme_kind_present && let Some(v) = toml_str(&doc, "global", "theme") {
        cfg.global.theme_pref = ThemePref {
            kind: ThemeKind::Static,
            static_name: v,
            ..ThemePref::default()
        };
    }

    Ok(finalize(cfg))
}

/// 把 `AppConfig` 写回 TOML：原文件存在就在它上面 in-place 改字段（保留注释），
/// 不存在则用统一模板生成。
///
/// # Examples
///
/// 设置页保存路径见 `desktop::model::ops::settings`。
///
/// # Errors
///
/// 读旧文件 / 写新文件失败；旧 `config.toml` 存在但无法解析时**拒绝覆盖**。
#[tracing::instrument(name = "config::save", skip_all, fields(path = %path.display()))]
pub fn save_config(path: &Path, cfg: &AppConfig) -> Result<()> {
    let mut doc: DocumentMut = if path.exists() {
        let content =
            std::fs::read_to_string(path).with_context(|| format!("读取 {}", path.display()))?;
        content.parse().map_err(|e| {
            anyhow::anyhow!(
                "解析 {} 失败，拒绝用默认模板覆盖原文件: {e}",
                path.display()
            )
        })?
    } else {
        defaults::default_template_doc()
    };

    // 写一行 (table, key, value)。`value()` 自动处理 toml 类型。
    fn set_item(doc: &mut DocumentMut, table: &str, key: &str, v: Item) {
        let t = doc.entry(table).or_insert(Item::Table(Table::default()));
        if let Some(t) = t.as_table_mut() {
            t[key] = v;
        }
    }
    fn set_str(doc: &mut DocumentMut, table: &str, key: &str, v: &str) {
        set_item(doc, table, key, value(v));
    }
    fn set_bool(doc: &mut DocumentMut, table: &str, key: &str, v: bool) {
        set_item(doc, table, key, value(v));
    }
    fn set_int(doc: &mut DocumentMut, table: &str, key: &str, v: i64) {
        set_item(doc, table, key, value(v));
    }
    fn set_float(doc: &mut DocumentMut, table: &str, key: &str, v: f64) {
        set_item(doc, table, key, value(v));
    }
    fn unset(doc: &mut DocumentMut, table: &str, key: &str) {
        if let Some(t) = doc.get_mut(table).and_then(|t| t.as_table_mut()) {
            t.remove(key);
        }
    }
    set_str(
        &mut doc,
        "global",
        "theme-kind",
        cfg.global.theme_pref.kind.as_str(),
    );
    set_str(
        &mut doc,
        "global",
        "theme-name",
        &cfg.global.theme_pref.static_name,
    );
    set_str(
        &mut doc,
        "global",
        "theme-dyn-mode",
        cfg.global.theme_pref.dyn_mode.as_str(),
    );
    set_str(
        &mut doc,
        "global",
        "theme-light",
        &cfg.global.theme_pref.dyn_light,
    );
    set_str(
        &mut doc,
        "global",
        "theme-dark",
        &cfg.global.theme_pref.dyn_dark,
    );
    set_str(&mut doc, "global", "language", cfg.global.language.as_str());
    set_str(&mut doc, "global", "gh-proxy", &cfg.global.gh_proxy);
    set_str(&mut doc, "global", "cf-bypass", &cfg.global.cf_bypass);
    set_bool(
        &mut doc,
        "global",
        "sidebar-collapsed",
        cfg.global.sidebar_collapsed,
    );
    set_float(&mut doc, "global", "font-size", cfg.global.font_size as f64);

    set_str(
        &mut doc,
        "download",
        "download-path",
        &cfg.download.download_path,
    );
    set_str(
        &mut doc,
        "download",
        "extname",
        cfg.download.ext_name.as_lower(),
    );
    set_str(
        &mut doc,
        "download",
        "txt-encoding",
        &cfg.download.txt_encoding,
    );
    set_bool(
        &mut doc,
        "download",
        "preserve-chapter-cache",
        cfg.download.preserve_chapter_cache,
    );

    match cfg.source.search_limit {
        Some(v) => set_int(&mut doc, "source", "search-limit", v as i64),
        None => unset(&mut doc, "source", "search-limit"),
    }
    set_bool(
        &mut doc,
        "source",
        "search-filter",
        cfg.source.search_filter,
    );

    match cfg.crawl.concurrency {
        Some(v) => set_int(&mut doc, "crawl", "concurrency", v as i64),
        None => unset(&mut doc, "crawl", "concurrency"),
    }
    set_int(
        &mut doc,
        "crawl",
        "min-interval",
        cfg.crawl.min_interval as i64,
    );
    set_int(
        &mut doc,
        "crawl",
        "max-interval",
        cfg.crawl.max_interval as i64,
    );
    set_bool(&mut doc, "crawl", "enable-retry", cfg.crawl.enable_retry);
    set_int(
        &mut doc,
        "crawl",
        "max-retries",
        cfg.crawl.max_retries as i64,
    );
    set_int(
        &mut doc,
        "crawl",
        "retry-min-interval",
        cfg.crawl.retry_min_interval as i64,
    );
    set_int(
        &mut doc,
        "crawl",
        "retry-max-interval",
        cfg.crawl.retry_max_interval as i64,
    );

    set_str(
        &mut doc,
        "cookie",
        "qidian-cookie",
        &cfg.cookie.qidian_cookie,
    );

    set_str(&mut doc, "proxy", "mode", cfg.proxy.proxy_mode.as_str());
    // 旧键删掉，避免 config.toml 里同时留着 enabled / mode 两份真值。
    unset(&mut doc, "proxy", "enabled");
    set_str(&mut doc, "proxy", "host", &cfg.proxy.proxy_host);
    set_int(&mut doc, "proxy", "port", cfg.proxy.proxy_port as i64);

    set_float(
        &mut doc,
        "reader",
        "font-size",
        f64::from(cfg.reader.font_size),
    );
    set_float(
        &mut doc,
        "reader",
        "line-height",
        f64::from(cfg.reader.line_height),
    );
    set_float(
        &mut doc,
        "reader",
        "page-width",
        f64::from(cfg.reader.page_width),
    );
    set_float(
        &mut doc,
        "reader",
        "paragraph-spacing",
        f64::from(cfg.reader.paragraph_spacing),
    );
    set_bool(&mut doc, "reader", "indent", cfg.reader.indent);
    set_str(&mut doc, "reader", "theme", cfg.reader.theme.as_str());
    set_str(
        &mut doc,
        "reader",
        "default-mode",
        cfg.reader.default_mode.as_str(),
    );
    set_str(&mut doc, "reader", "font-family", &cfg.reader.font_family);
    set_int(
        &mut doc,
        "reader",
        "font-weight",
        i64::from(cfg.reader.font_weight),
    );

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    // 原子写：同目录临时文件 → fsync → rename，避免断电/崩溃留下半截 config。
    crate::db::write_atomically(path, doc.to_string().as_bytes())
        .with_context(|| format!("原子写入 {}", path.display()))?;
    Ok(())
}

/// 把无法解析的 `config.toml` 改名为同目录下的 `.corrupt-<unix>` 备份。
///
/// 用 rename 而不是 copy：备份成功后配置文件路径被释放，首次启动逻辑可以安全地
/// 写出默认配置；原内容仍完整保存在备份里。备份失败时调用方必须进入只读模式。
///
/// # Errors
///
/// 重命名失败（权限 / 文件被占用）时返回对应的 IO 错误。
pub fn backup_corrupt_config(path: &Path) -> std::io::Result<PathBuf> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let secs = crate::utils::time::now_unix_secs();
    for suffix in 0u32.. {
        let name = if suffix == 0 {
            format!("{file_name}.corrupt-{secs}")
        } else {
            format!("{file_name}.corrupt-{secs}-{suffix}")
        };
        let candidate = path.with_file_name(name);
        if candidate.exists() {
            continue;
        }
        std::fs::rename(path, &candidate)?;
        return Ok(candidate);
    }
    unreachable!("corrupt config backup suffix space exhausted")
}
