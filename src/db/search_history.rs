//! 搜索历史：最近提交过的关键词。
//!
//! 单独存 `state:search`，不写 `config.toml` —— 历史是运行数据，用户手改配置时
//! 不应被 UI 自动写回的关键词列表干扰。解析失败时回落到空历史，由上层决定是否
//! 备份原文并进入只读。

use serde::{Deserialize, Serialize};

/// 最多保留的历史条数。搜索页一行 chip 可换行展示，10 条足够覆盖常用关键词。
pub const MAX_SEARCH_HISTORY: usize = 10;

/// 单个关键词最多保留的字符数，防止超长粘贴占满历史行。
const MAX_KEYWORD_CHARS: usize = 80;

/// 搜索历史（最新的在前）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHistory {
    #[serde(default)]
    keywords: Vec<String>,
}

impl SearchHistory {
    /// 按时间倒序返回历史关键词。
    #[must_use]
    pub fn keywords(&self) -> &[String] {
        &self.keywords
    }

    /// 记录一次搜索：去首尾空白、去重（ASCII 不区分大小写）、前插、截断到上限。
    ///
    /// 空关键词直接忽略，不产生空 chip。
    pub fn record(&mut self, keyword: &str) {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return;
        }
        let keyword: String = keyword.chars().take(MAX_KEYWORD_CHARS).collect();
        self.keywords
            .retain(|old| !old.eq_ignore_ascii_case(&keyword));
        self.keywords.insert(0, keyword);
        self.keywords.truncate(MAX_SEARCH_HISTORY);
    }

    /// 清空全部历史。
    pub fn clear(&mut self) {
        self.keywords.clear();
    }

    /// 从 JSON 字节解析；损坏时记日志并回落空历史。
    #[must_use]
    pub fn from_json(bytes: &[u8]) -> Self {
        serde_json::from_slice(bytes).unwrap_or_else(|error| {
            tracing::warn!("搜索历史数据解析失败，使用空历史: {error}");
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
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn record_trims_and_ignores_empty() {
        let mut history = SearchHistory::default();
        history.record("  诡秘之主  ");
        history.record("   ");
        history.record("");
        assert_eq!(history.keywords(), ["诡秘之主"]);
    }

    #[test]
    fn record_moves_existing_keyword_to_front() {
        let mut history = SearchHistory::default();
        history.record("a");
        history.record("b");
        history.record("A");
        assert_eq!(history.keywords(), ["A", "b"]);
    }

    #[test]
    fn record_caps_length_and_total() {
        let mut history = SearchHistory::default();
        for i in 0..(MAX_SEARCH_HISTORY + 3) {
            history.record(&format!("kw-{i}"));
        }
        assert_eq!(history.keywords().len(), MAX_SEARCH_HISTORY);
        assert_eq!(history.keywords()[0], "kw-12");
        assert_eq!(history.keywords().last().map(String::as_str), Some("kw-3"));
    }

    #[test]
    fn record_truncates_overlong_keyword() {
        let mut history = SearchHistory::default();
        history.record(&"字".repeat(MAX_KEYWORD_CHARS + 20));
        assert_eq!(
            history.keywords()[0].chars().count(),
            MAX_KEYWORD_CHARS,
            "超长关键词应按字符截断"
        );
    }

    #[test]
    fn clear_removes_all() {
        let mut history = SearchHistory::default();
        history.record("a");
        history.record("b");
        history.clear();
        assert_eq!(history.keywords().len(), 0);
    }

    #[test]
    fn json_round_trip_keeps_order() {
        let mut history = SearchHistory::default();
        history.record("斗破苍穹");
        history.record("诡秘之主");

        let bytes = history.to_json().unwrap();
        let loaded = SearchHistory::from_json(&bytes);
        assert_eq!(loaded, history);
        assert_eq!(loaded.keywords(), ["诡秘之主", "斗破苍穹"]);
    }

    #[test]
    fn missing_keywords_defaults_to_empty() {
        let loaded = SearchHistory::from_json(b"{}");
        assert_eq!(loaded.keywords().len(), 0);
    }

    #[test]
    fn malformed_json_falls_back_to_empty() {
        let loaded = SearchHistory::from_json(b"{ not json");
        assert_eq!(loaded.keywords().len(), 0);
    }
}
