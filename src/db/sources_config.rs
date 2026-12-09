//! 书源配置管理: 活跃书源文件选择 + 禁用书源列表 + 自动降权权重。
//!
//! blob 由 [`crate::db::StateStore`] 存在 `~/.sonovel/state`，这里只管字节。

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// 把任意书源 URL 标准化为跨规则文件稳定的键（`trim` + `to_lowercase`）。
///
/// `disabled_urls` 与 `quality` 共用这一套归一化；ID 在不同规则文件间会重排，
/// 只有 URL 能跨文件对应到同一站点。
#[must_use]
pub fn source_key(url: &str) -> String {
    url.trim().to_lowercase()
}

/// 单个书源的自动权重。
///
/// 评分是**有界滑动值**而不是终身成功率：成功 +20，失败 -40，范围 [-100, 100]。
/// 偶发一次失败只降到 -40，不会立刻降权；连续失败 3 次或分数 ≤ -60 才进入
/// 低权重队列，之后每次成功都会往回升，站点恢复后无需手工重置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceQuality {
    /// 当前权重分数，范围 [-100, 100]，0 为中性（新源）。
    #[serde(default)]
    pub score: i32,
    /// 连续失败次数；成功一次即清零。
    #[serde(default)]
    pub consecutive_failures: u32,
    /// 累计成功次数（仅展示 / 调试用）。
    #[serde(default)]
    pub successes: u32,
    /// 累计失败次数（仅展示 / 调试用）。
    #[serde(default)]
    pub failures: u32,
}

impl SourceQuality {
    /// 单次成功的加分。
    const SUCCESS_GAIN: i32 = 20;
    /// 单次失败的扣分。
    const FAILURE_PENALTY: i32 = 40;
    /// 分数上限。
    pub const MAX_SCORE: i32 = 100;
    /// 分数下限。
    pub const MIN_SCORE: i32 = -100;
    /// 连续失败达到该次数即降权。
    const DOWNWEIGHT_CONSECUTIVE_FAILURES: u32 = 3;
    /// 分数低于该值即降权。
    const DOWNWEIGHT_SCORE: i32 = -60;

    /// 当前是否处于低权重状态。
    #[must_use]
    pub const fn is_downweighted(&self) -> bool {
        self.score <= Self::DOWNWEIGHT_SCORE
            || self.consecutive_failures >= Self::DOWNWEIGHT_CONSECUTIVE_FAILURES
    }

    /// 记录一次真实搜索的结果。
    pub fn record(&mut self, success: bool) {
        if success {
            self.successes = self.successes.saturating_add(1);
            self.consecutive_failures = 0;
            self.score = (self.score + Self::SUCCESS_GAIN).min(Self::MAX_SCORE);
        } else {
            self.failures = self.failures.saturating_add(1);
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            self.score = (self.score - Self::FAILURE_PENALTY).max(Self::MIN_SCORE);
        }
    }
}

/// 书源选择状态，序列化后由 `StateStore` 存在 `~/.sonovel/state`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourcesConfig {
    /// 当前选中的书源 JSON 文件名（相对于 `~/.sonovel/rules/`）。
    pub active_file: String,
    /// 被禁用的书源 URL 列表（用 URL 而非 ID，因为 ID 在不同文件中不同）。
    #[serde(default)]
    pub disabled_urls: HashSet<String>,
    /// 自动降权权重：归一化 URL → 质量分。旧 blob 没有该字段时按空表加载。
    #[serde(default)]
    pub quality: HashMap<String, SourceQuality>,
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self {
            active_file: "main.json".to_string(),
            disabled_urls: HashSet::new(),
            quality: HashMap::new(),
        }
    }
}

impl SourcesConfig {
    /// 从 JSON 字节解析；损坏时记日志并回落默认值（书源选择不值得为它挡住启动）。
    #[must_use]
    pub fn from_json(bytes: &[u8]) -> Self {
        serde_json::from_slice(bytes).unwrap_or_else(|e| {
            tracing::warn!("书源选择数据解析失败，使用默认值: {e}");
            Self::default()
        })
    }

    /// 序列化成待写入的 JSON 字节。
    ///
    /// # Errors
    ///
    /// JSON 序列化失败时返回错误。
    pub fn to_json(&self) -> anyhow::Result<Vec<u8>> {
        Ok(serde_json::to_vec_pretty(self)?)
    }

    /// 切换书源禁用状态。返回切换后的"是否禁用"。
    pub fn toggle_disabled(&mut self, url: &str) -> bool {
        let key = source_key(url);
        if key.is_empty() {
            return false;
        }
        if self.disabled_urls.contains(&key) {
            self.disabled_urls.remove(&key);
            false
        } else {
            self.disabled_urls.insert(key);
            true
        }
    }

    /// 记录某个源的一次搜索成败；空 URL 直接忽略。
    pub fn record_search_outcome(&mut self, url: &str, success: bool) {
        let key = source_key(url);
        if key.is_empty() {
            return;
        }
        self.quality.entry(key).or_default().record(success);
    }

    /// 查询某个源的权重；没有历史时返回 `None`（等同中性分 0）。
    #[must_use]
    pub fn quality_for(&self, url: &str) -> Option<&SourceQuality> {
        self.quality.get(&source_key(url))
    }

    /// 某个源的当前权重分；没有历史时为 0。
    #[must_use]
    pub fn quality_score(&self, url: &str) -> i32 {
        self.quality_for(url).map_or(0, |quality| quality.score)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::*;

    fn is_disabled(cfg: &SourcesConfig, url: &str) -> bool {
        let key = source_key(url);
        cfg.disabled_urls.contains(&key)
    }

    #[test]
    fn default_config() {
        let cfg = SourcesConfig::default();
        assert_eq!(cfg.active_file, "main.json");
        assert!(cfg.disabled_urls.is_empty());
        assert!(cfg.quality.is_empty());
    }

    #[test]
    fn toggle_disabled_round_trip() {
        let mut cfg = SourcesConfig::default();
        let url = "https://example.com";

        assert!(!is_disabled(&cfg, url));
        let now_disabled = cfg.toggle_disabled(url);
        assert!(now_disabled);
        assert!(is_disabled(&cfg, url));

        let now_disabled = cfg.toggle_disabled(url);
        assert!(!now_disabled);
        assert!(!is_disabled(&cfg, url));
    }

    #[test]
    fn json_round_trip() {
        let mut cfg = SourcesConfig {
            active_file: "cloudflare.json".to_string(),
            ..Default::default()
        };
        cfg.disabled_urls.insert("https://a.com".to_string());
        cfg.disabled_urls.insert("https://b.com".to_string());

        let bytes = cfg.to_json().unwrap();
        let loaded = SourcesConfig::from_json(&bytes);
        assert_eq!(loaded.active_file, "cloudflare.json");
        assert_eq!(loaded.disabled_urls.len(), 2);
        assert!(loaded.disabled_urls.contains("https://a.com"));
        assert!(loaded.disabled_urls.contains("https://b.com"));
        assert!(loaded.quality.is_empty());
    }

    #[test]
    fn malformed_json_falls_back_to_default() {
        let cfg = SourcesConfig::from_json(b"{ not json");
        assert_eq!(cfg.active_file, "main.json");
        assert!(cfg.disabled_urls.is_empty());
    }

    #[test]
    fn old_json_without_quality_loads() {
        let bytes = br#"{"active_file":"main.json","disabled_urls":[]}"#;
        let cfg: SourcesConfig = serde_json::from_slice(bytes).unwrap();
        assert_eq!(cfg.active_file, "main.json");
        assert!(cfg.quality.is_empty(), "旧数据缺少 quality 时应回落到空表");
    }

    #[test]
    fn quality_score_starts_neutral_and_fails_downweight() {
        let mut quality = SourceQuality::default();
        assert_eq!(quality.score, 0);
        assert!(!quality.is_downweighted());

        quality.record(false);
        assert_eq!(quality.score, -40);
        assert!(!quality.is_downweighted(), "单次失败不应立刻降权");

        quality.record(false);
        assert_eq!(quality.score, -80);
        assert!(quality.is_downweighted(), "分数 ≤ -60 应降权");
        assert_eq!(quality.consecutive_failures, 2);
    }

    #[test]
    fn three_consecutive_failures_downweight_even_from_positive() {
        let mut quality = SourceQuality {
            score: 100,
            ..SourceQuality::default()
        };
        for _ in 0..2 {
            quality.record(false);
        }
        assert_eq!(quality.score, 20);
        assert!(!quality.is_downweighted(), "两次失败只降分，未到连续 3 次");

        quality.record(false);
        assert_eq!(quality.score, -20);
        assert!(
            quality.is_downweighted(),
            "连续失败 3 次必须降权，即使总分还没跌到 -60"
        );
    }

    #[test]
    fn success_resets_streak_and_recovers_score() {
        let mut quality = SourceQuality::default();
        for _ in 0..3 {
            quality.record(false);
        }
        assert!(quality.is_downweighted());

        quality.record(true);
        assert_eq!(quality.consecutive_failures, 0);
        assert_eq!(quality.score, -80, "成功 +20：-100 + 20 = -80");
        assert!(
            quality.is_downweighted(),
            "连续失败已清零，但分数仍 ≤ -60，需要继续成功才能恢复"
        );

        quality.record(true);
        quality.record(true);
        assert_eq!(quality.score, -40);
        assert!(
            !quality.is_downweighted(),
            "连续成功把分数抬回阈值以上即恢复"
        );
    }

    #[test]
    fn score_is_clamped() {
        let mut quality = SourceQuality::default();
        for _ in 0..10 {
            quality.record(true);
        }
        assert_eq!(quality.score, SourceQuality::MAX_SCORE);
        for _ in 0..10 {
            quality.record(false);
        }
        assert_eq!(quality.score, SourceQuality::MIN_SCORE);
    }

    #[test]
    fn record_search_outcome_normalizes_url() {
        let mut cfg = SourcesConfig::default();
        cfg.record_search_outcome("  HTTPS://Example.COM  ", false);
        assert_eq!(cfg.quality_score("https://example.com"), -40);
        assert!(cfg.quality.contains_key("https://example.com"));
    }
}
