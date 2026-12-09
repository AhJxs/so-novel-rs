//! desktop 启动期的公共资源加载。
//!
//! `AppContext::load_context` **不**返回 `Result`：内部所有 IO 失败都吞掉 + warn，返回
//! 尽力凑齐的 `AppContext`（desktop 各处自行 `tracing::warn!` + 兜底默认，不在这里 panic）。

use std::sync::Arc;

use crate::config::{AppConfig, ConfigPaths, ProxyMode};
use crate::db::{SourcesConfig, init_rules_dir, load_active_rules};
use crate::http::HttpClients;
use crate::models::Rule;

/// 启动期公共资源聚合（`paths` + `config` + `sources_config` + `rules` + `http`）。
/// desktop 拿它加 `tasks / runtime / wakeup` 拼 state。
pub struct AppContext {
    /// 解析好的配置文件与目录路径。
    pub paths: ConfigPaths,
    /// 已加载的应用配置（读取失败时为默认值）。
    pub config: AppConfig,
    /// 活跃书源文件与禁用列表。
    pub sources_config: SourcesConfig,
    /// 从活跃书源文件加载出的规则集合；与派发出的 [`crate::models::Source`] 共享。
    pub rules: Vec<Arc<Rule>>,
    /// 供各处复用的共享 HTTP 客户端。
    pub http: HttpClients,
    /// 配置损坏 / 备份失败等启动期提示；UI 启动后应展示一次。
    pub config_warning: Option<String>,
    /// 配置损坏且备份失败：本次运行拒绝写 `config.toml`。
    pub config_readonly: bool,
}

/// 启动期"凑齐所有公共资源"的统一入口。**不**返回 `Result`。
///
/// 路径与书源选择由调用方提供（它们要先从运行数据存储里读出来，规则才知道该加载哪个
/// 书源文件）。所有失败一律 `tracing::warn!` + 兜底默认：`load_config` → 默认配置；
/// 首次写 config / `init_rules_dir` → 仅 warn 不阻塞；`load_active_rules` → 空 Vec；
/// `HttpClients::new` → 默认 client。
///
/// # Panics
///
/// 不会 panic：所有失败路径都 swallow 走兜底。
pub fn load_context(paths: ConfigPaths, sources_config: SourcesConfig) -> AppContext {
    // config.toml
    let (config, config_warning, config_readonly) =
        match crate::config::load_config(&paths.config_file) {
            Ok(c) => (c, None, false),
            Err(e) => {
                tracing::warn!("config load failed: {e:#}");
                match crate::config::backup_corrupt_config(&paths.config_file) {
                    Ok(backup) => {
                        tracing::warn!(
                            "config.toml 已备份到 {}，本次使用默认配置",
                            backup.display()
                        );
                        (
                            AppConfig::default(),
                            Some(
                                rust_i18n::t!(
                                    "App.config_corrupt_backup",
                                    path = backup.display().to_string()
                                )
                                .to_string(),
                            ),
                            false,
                        )
                    }
                    Err(backup_error) => {
                        tracing::error!("config.toml 备份失败，本次运行不保存设置: {backup_error}");
                        (
                            AppConfig::default(),
                            Some(
                                rust_i18n::t!(
                                    "App.config_corrupt_readonly",
                                    err = backup_error.to_string()
                                )
                                .to_string(),
                            ),
                            true,
                        )
                    }
                }
            }
        };
    // 首次启动写出默认 config（让用户立刻能在项目根看到 config.toml 可编辑）
    if !paths.config_file.exists() {
        if let Err(e) = crate::config::save_config(&paths.config_file, &config) {
            tracing::warn!("写入默认 config.toml 失败: {e:#}");
        } else {
            tracing::info!("首次启动：已生成 {}", paths.config_file.display());
        }
    }
    // 规则目录（首次启动时复制默认规则文件）
    if let Err(e) = init_rules_dir(&paths.rules_dir) {
        tracing::warn!("规则目录初始化失败: {e:#}");
    }

    let rules = match load_active_rules(&paths.rules_dir, &sources_config) {
        Ok(rs) => rs.into_iter().map(Arc::new).collect(),
        Err(e) => {
            tracing::warn!("rules load failed: {e:#}");
            Vec::new()
        }
    };

    // 常见失败原因是 proxy URL 畸形：原始 cfg → 关闭 proxy → 空 stub 三步 fallback。
    let http = match HttpClients::new(&config) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("HttpClients init failed: {e:#}，尝试关闭 proxy 后重试");
            let mut cfg_no_proxy = config.clone();
            cfg_no_proxy.proxy.proxy_mode = ProxyMode::None;
            match HttpClients::new(&cfg_no_proxy) {
                Ok(c) => c,
                Err(e2) => {
                    tracing::error!("HttpClients init 重试仍失败: {e2:#}；fall back to empty stub");
                    HttpClients::empty()
                }
            }
        }
    };

    AppContext {
        paths,
        config,
        sources_config,
        rules,
        http,
        config_warning,
        config_readonly,
    }
}
