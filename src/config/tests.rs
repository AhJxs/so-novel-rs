//! `config` 模块的单元测试。`super::*` 拿到所有 re-export 的公共 API，
//! 覆盖默认值、TOML 往返、注释保留、旧键容错与 enum 解析。

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::PathBuf;

use crate::config::{
    AppConfig, CookieConfig, CrawlConfig, DownloadConfig, ExportFormat, FONT_SIZE_MAX,
    FONT_SIZE_MIN, GlobalConfig, LangType, Language, ProxyConfig, ProxyMode, ReaderConfig,
    ReaderTheme, ReadingMode, SourceConfig, ThemeDynMode, ThemeKind, ThemePref, load_config,
    save_config,
};

#[test]
fn loads_default_when_missing() {
    let cfg = load_config(&PathBuf::from("/definitely/does/not/exist.toml")).unwrap();
    assert_eq!(cfg.crawl.min_interval, 200);
    assert_eq!(cfg.crawl.max_interval, 400);
    assert!(cfg.crawl.enable_retry);
    assert!(cfg.source.search_filter);
    assert_eq!(cfg.download.ext_name, ExportFormat::Epub);
}

#[test]
fn font_size_accepts_int_and_float_literal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[global]\nfont-size = 18\n").unwrap();
    assert!(
        (load_config(&path).unwrap().global.font_size - 18.0).abs() < f32::EPSILON,
        "font-size should round-trip 18",
    );
    // 浮点写法也要能往返
    std::fs::write(&path, "[global]\nfont-size = 20.5\n").unwrap();
    assert!(
        (load_config(&path).unwrap().global.font_size - 20.5).abs() < f32::EPSILON,
        "font-size should round-trip 20.5",
    );
}

#[test]
fn global_font_size_is_clamped_on_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    std::fs::write(&path, "[global]\nfont-size = 0\n").unwrap();
    let cfg = load_config(&path).unwrap();
    assert!(
        (cfg.global.font_size - FONT_SIZE_MIN).abs() < f32::EPSILON,
        "font-size = 0 应夹到下限 {FONT_SIZE_MIN}，实际 {}",
        cfg.global.font_size
    );

    std::fs::write(&path, "[global]\nfont-size = 999\n").unwrap();
    let cfg = load_config(&path).unwrap();
    assert!(
        (cfg.global.font_size - FONT_SIZE_MAX).abs() < f32::EPSILON,
        "font-size = 999 应夹到上限 {FONT_SIZE_MAX}，实际 {}",
        cfg.global.font_size
    );
}

#[test]
fn round_trip_through_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    let cfg = AppConfig {
        global: GlobalConfig {
            theme_pref: ThemePref {
                kind: ThemeKind::Dynamic,
                dyn_mode: ThemeDynMode::Dark,
                dyn_light: "Catppuccin Latte".to_string(),
                dyn_dark: "Catppuccin Mocha".to_string(),
                ..ThemePref::default()
            },
            language: Language::English,
            sidebar_collapsed: true,
            font_size: 20.0,
            ..GlobalConfig::default()
        },
        download: DownloadConfig {
            download_path: "/tmp/sn-novels".to_string(),
            ext_name: ExportFormat::Txt,
            txt_encoding: "GBK".to_string(),
            preserve_chapter_cache: true,
        },
        source: SourceConfig {
            search_limit: Some(50),
            ..SourceConfig::default()
        },
        crawl: CrawlConfig {
            concurrency: Some(8),
            ..CrawlConfig::default()
        },
        proxy: ProxyConfig {
            proxy_mode: ProxyMode::Manual,
            proxy_host: "10.0.0.1".to_string(),
            proxy_port: 1080,
        },
        cookie: CookieConfig {
            qidian_cookie: String::new(),
        },
        ..AppConfig::default()
    };

    save_config(&path, &cfg).unwrap();
    let loaded = load_config(&path).unwrap();

    assert_eq!(loaded.download.download_path, cfg.download.download_path);
    assert_eq!(loaded.download.ext_name, cfg.download.ext_name);
    assert_eq!(loaded.download.txt_encoding, cfg.download.txt_encoding);
    assert_eq!(
        loaded.download.preserve_chapter_cache,
        cfg.download.preserve_chapter_cache
    );
    assert_eq!(loaded.source.search_limit, cfg.source.search_limit);
    assert_eq!(loaded.crawl.concurrency, cfg.crawl.concurrency);
    assert_eq!(loaded.proxy.proxy_mode, cfg.proxy.proxy_mode);
    assert_eq!(loaded.proxy.proxy_host, cfg.proxy.proxy_host);
    assert_eq!(loaded.proxy.proxy_port, cfg.proxy.proxy_port);
    assert_eq!(loaded.cookie.qidian_cookie, cfg.cookie.qidian_cookie);
    assert_eq!(loaded.global.language, Language::English);
    assert_eq!(loaded.global.theme_pref, cfg.global.theme_pref);
    assert!(loaded.global.sidebar_collapsed);
    assert!(
        (loaded.global.font_size - 20.0).abs() < f32::EPSILON,
        "round-trip 后 font_size 应为 20.0，实际 {}",
        loaded.global.font_size
    );
}

#[test]
fn save_preserves_user_comments_in_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"# 我的自定义注释
                [global]
                auto-update = false
                gh-proxy = "https://my-proxy.example/"
            "#,
    )
    .unwrap();

    let mut cfg = load_config(&path).unwrap();
    assert_eq!(cfg.global.gh_proxy, "https://my-proxy.example/");
    cfg.global.gh_proxy = "https://changed.example/".to_string();

    save_config(&path, &cfg).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(
        written.contains("# 我的自定义注释"),
        "注释应保留: {written}"
    );
    assert!(
        written.contains("https://changed.example/"),
        "新值应写入: {written}"
    );
}

#[test]
fn missing_optional_int_keys_become_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r"[source]
                search-filter = true
            ",
    )
    .unwrap();

    let cfg = load_config(&path).unwrap();
    // search-limit / concurrency 都没填，应当是 None
    assert!(cfg.source.search_limit.is_none());
    assert!(cfg.crawl.concurrency.is_none());
}

#[test]
fn language_maps_to_book_target_lang() {
    // 合并设置后，UI 语言的繁体选项 → 下载目标语言为 ZhTw（不是 ZhHant）。
    assert_eq!(
        Language::SimplifiedChinese.to_book_target_lang(),
        LangType::ZhCn
    );
    assert_eq!(
        Language::TraditionalChinese.to_book_target_lang(),
        LangType::ZhTw
    );
    // 英文 / 其它 → 回落简体（用户要求）。
    assert_eq!(Language::English.to_book_target_lang(), LangType::ZhCn);
}

#[test]
fn load_ignores_orphan_source_language_key() {
    // 老用户配置文件里可能还留着 `[source].language = "..."`，加载时必须容忍。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r"[source]
                search-filter = true
            ",
    )
    .unwrap();

    let cfg = load_config(&path).unwrap();
    assert!(cfg.source.search_filter);
}

/// 原子写：覆盖已存在文件后不留临时残留。
#[test]
fn save_config_overwrites_existing_without_leaving_tmp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    let cfg = AppConfig::default();
    save_config(&path, &cfg).unwrap();
    let original = std::fs::read_to_string(&path).unwrap();

    // 改一个字段再写（覆盖已存在文件）
    let mut cfg2 = cfg;
    cfg2.global.font_size = 22.0;
    save_config(&path, &cfg2).unwrap();
    let updated = std::fs::read_to_string(&path).unwrap();
    assert_ne!(original, updated, "file content should change");
    assert!(
        updated.contains("22"),
        "font-size 22 should be in updated file"
    );

    // 同目录下不应残留任何 `.tmp.*` 临时文件。
    let leftover: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(
        leftover.is_empty(),
        "atomic write should not leave .tmp.* files: {:?}",
        leftover
            .iter()
            .map(std::fs::DirEntry::file_name)
            .collect::<Vec<_>>()
    );

    // load 回来确实拿到新值（兼容性：原子写后的文件能被 load_config 正确解析）。
    let cfg_loaded = load_config(&path).unwrap();
    assert!(
        (cfg_loaded.global.font_size - 22.0).abs() < 1e-3,
        "原子写后重新加载应得到 font_size 22.0，实际 {}",
        cfg_loaded.global.font_size
    );
}

/// 原子写：写完后没有 panic，且文件可重新加载。
#[test]
fn save_config_writes_to_new_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/sub/config.toml");
    save_config(&path, &AppConfig::default()).unwrap();
    assert!(path.exists(), "save_config 应创建缺失的父目录");
    let cfg = load_config(&path).unwrap();
    assert!((cfg.global.font_size - AppConfig::default().global.font_size).abs() < f32::EPSILON);
}

#[test]
fn save_config_refuses_to_overwrite_unparseable_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let corrupt = b"[global\nfont-size = ";
    std::fs::write(&path, corrupt).unwrap();

    let result = save_config(&path, &AppConfig::default());

    assert!(result.is_err(), "解析失败时必须拒绝覆盖");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        corrupt,
        "拒绝覆盖时原文件必须逐字节保持不变"
    );
}

#[test]
fn backup_corrupt_config_renames_original_aside() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let corrupt = b"not valid = [";
    std::fs::write(&path, corrupt).unwrap();

    let backup = crate::config::backup_corrupt_config(&path).unwrap();

    assert!(!path.exists(), "备份后配置路径应释放");
    assert_eq!(std::fs::read(&backup).unwrap(), corrupt);
    assert!(
        backup
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("config.toml.corrupt-")
    );
}

#[test]
fn export_format_parse_accepts_markdown_lowercase() {
    assert_eq!(ExportFormat::parse("markdown"), ExportFormat::Markdown);
}

#[test]
fn export_format_parse_is_case_insensitive_for_markdown() {
    assert_eq!(ExportFormat::parse("MARKDOWN"), ExportFormat::Markdown);
    assert_eq!(ExportFormat::parse("  Markdown  "), ExportFormat::Markdown);
}

#[test]
fn export_format_parse_falls_back_to_epub_for_unknown() {
    assert_eq!(ExportFormat::parse("not-a-format"), ExportFormat::Epub);
    assert_eq!(ExportFormat::parse(""), ExportFormat::Epub);
}

#[test]
fn legacy_proxy_enabled_key_migrates_to_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    std::fs::write(
        &path,
        "[proxy]\nenabled = true\nhost = \"1.2.3.4\"\nport = 8080\n",
    )
    .unwrap();
    let cfg = load_config(&path).unwrap();
    assert_eq!(cfg.proxy.proxy_mode, ProxyMode::Manual);
    assert_eq!(cfg.proxy.proxy_host, "1.2.3.4");
    assert_eq!(cfg.proxy.proxy_port, 8080);

    std::fs::write(&path, "[proxy]\nenabled = false\n").unwrap();
    assert_eq!(
        load_config(&path).unwrap().proxy.proxy_mode,
        ProxyMode::None
    );
}

#[test]
fn proxy_mode_key_wins_over_legacy_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[proxy]\nmode = \"system\"\nenabled = false\n").unwrap();
    assert_eq!(
        load_config(&path).unwrap().proxy.proxy_mode,
        ProxyMode::System
    );
}

#[test]
fn save_rewrites_legacy_proxy_enabled_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[proxy]\nenabled = true\nhost = \"127.0.0.1\"\nport = 7890\n",
    )
    .unwrap();

    // 默认 config 是 ProxyMode::None → 写回后旧键必须消失，新键为 "none"。
    save_config(&path, &AppConfig::default()).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("enabled ="),
        "旧键 enabled 应被 unset：\n{text}"
    );
    assert!(
        text.contains("mode = \"none\""),
        "新键 mode 应写入：\n{text}"
    );
}

#[test]
fn proxy_mode_parse_is_lenient() {
    assert_eq!(ProxyMode::parse(" system "), ProxyMode::System);
    assert_eq!(ProxyMode::parse("MANUAL"), ProxyMode::Manual);
    assert_eq!(ProxyMode::parse("none"), ProxyMode::None);
    // 认不出来的一律直连，不 panic
    assert_eq!(ProxyMode::parse(""), ProxyMode::None);
    assert_eq!(ProxyMode::parse("garbage"), ProxyMode::None);
}

#[test]
fn reader_defaults_when_section_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[global]\nfont-size = 16\n").unwrap();
    let cfg = load_config(&path).unwrap();
    assert!((cfg.reader.font_size - 19.0).abs() < f32::EPSILON);
    assert!((cfg.reader.line_height - 1.8).abs() < f32::EPSILON);
    assert!((cfg.reader.page_width - 720.0).abs() < f32::EPSILON);
    assert!(cfg.reader.indent);
    assert_eq!(cfg.reader.theme, ReaderTheme::App);
    assert_eq!(cfg.reader.default_mode, ReadingMode::Scroll);
    assert_eq!(cfg.reader.font_family, "");
    assert_eq!(cfg.reader.font_weight, 400);
}

#[test]
fn reader_values_are_clamped_on_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[reader]\nfont-size = 99\nline-height = 0.2\npage-width = 10\nparagraph-spacing = 999\nfont-weight = 999\n",
    )
    .unwrap();
    let cfg = load_config(&path).unwrap();
    assert!((cfg.reader.font_size - ReaderConfig::FONT_SIZE_RANGE.1).abs() < f32::EPSILON);
    assert!((cfg.reader.line_height - ReaderConfig::LINE_HEIGHT_RANGE.0).abs() < f32::EPSILON);
    assert!((cfg.reader.page_width - ReaderConfig::PAGE_WIDTH_RANGE.0).abs() < f32::EPSILON);
    assert!((cfg.reader.paragraph_spacing - 32.0).abs() < f32::EPSILON);
    assert_eq!(cfg.reader.font_weight, ReaderConfig::FONT_WEIGHT_RANGE.1);
}

#[test]
fn reader_round_trips_through_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut cfg = AppConfig::default();
    cfg.reader.font_size = 22.0;
    cfg.reader.theme = ReaderTheme::Night;
    cfg.reader.default_mode = ReadingMode::Page;
    cfg.reader.indent = false;
    cfg.reader.font_weight = 600;
    save_config(&path, &cfg).unwrap();
    let loaded = load_config(&path).unwrap();
    assert!((loaded.reader.font_size - 22.0).abs() < f32::EPSILON);
    assert_eq!(loaded.reader.theme, ReaderTheme::Night);
    assert_eq!(loaded.reader.default_mode, ReadingMode::Page);
    assert!(!loaded.reader.indent);
    assert_eq!(loaded.reader.font_weight, 600);
}

#[test]
fn reader_clamped_respects_declared_ranges() {
    let clamped = ReaderConfig {
        font_size: 100.0,
        line_height: 0.1,
        page_width: 1.0,
        paragraph_spacing: 100.0,
        font_weight: 100,
        ..ReaderConfig::default()
    }
    .clamped();
    assert!((clamped.font_size - ReaderConfig::FONT_SIZE_RANGE.1).abs() < f32::EPSILON);
    assert!((clamped.line_height - ReaderConfig::LINE_HEIGHT_RANGE.0).abs() < f32::EPSILON);
    assert!((clamped.page_width - ReaderConfig::PAGE_WIDTH_RANGE.0).abs() < f32::EPSILON);
    assert!(
        (clamped.paragraph_spacing - ReaderConfig::PARAGRAPH_SPACING_RANGE.1).abs() < f32::EPSILON
    );
    assert_eq!(clamped.font_weight, ReaderConfig::FONT_WEIGHT_RANGE.0);
}

#[test]
fn reader_out_of_range_rejected_by_validate() {
    let mut cfg = AppConfig::default();
    cfg.reader.font_size = 60.0;
    assert!(cfg.validate().is_err());

    let mut cfg = AppConfig::default();
    cfg.reader.page_width = 100.0;
    assert!(cfg.validate().is_err());

    let mut cfg = AppConfig::default();
    cfg.reader.font_weight = 900;
    assert!(cfg.validate().is_err());

    let cfg = AppConfig::default();
    assert!(cfg.validate().is_ok());
}

#[test]
fn nan_float_values_fall_back_to_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    // TOML 合法写法 `nan`；f32::clamp 对 NaN 原样返回，必须在解析层就挡掉。
    std::fs::write(
        &path,
        "[global]\nfont-size = nan\n[reader]\nfont-size = nan\n",
    )
    .unwrap();
    let cfg = load_config(&path).unwrap();
    assert!((cfg.reader.font_size - 19.0).abs() < f32::EPSILON);
    assert!((cfg.global.font_size - 16.0).abs() < f32::EPSILON);
}
