//! 搜索前的公共准备逻辑：选书源 / 算 `cf_bypass` / 算 limit。
//!
//! 调用方收敛为 `select_sources(&rules, &cfg, source_id, &quality)` + `cf_bypass(&cfg)` +
//! `effective_limit(limit, &cfg)`。
//!
//! `select_sources` 以 `&[Arc<Rule>]` 入参并要求传入**完整**规则列表，内部再判断
//! `is_search_enabled`；这样 core 不需要知道调用方是否已预过滤。

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::Arc;

pub use super::config_helpers::cf_bypass;
use crate::config::AppConfig;
use crate::db::SourceQuality;
use crate::models::{Rule, Source};

/// 选书源。
///
/// `source_id = Some(id)` → 精确按 id 找且**不**检查 disabled（上层决定报"已禁用"还是 404，找不到返回空 vec）；
/// `None` → 按 [`Rule::is_search_enabled`] 过滤后转 [`Source`]（`Source::from` 内部 derive EffectiveCrawl，故传全量 `cfg`）。
///
/// 聚合搜索会按 `quality` 的分数**稳定降序**排列：同分保持规则文件原顺序，低权重
/// 源排到队尾但仍参与搜索。单源搜索没有排序意义。
#[must_use]
pub fn select_sources<S: BuildHasher>(
    rules: &[Arc<Rule>],
    cfg: &AppConfig,
    source_id: Option<i32>,
    quality: &HashMap<String, SourceQuality, S>,
) -> Vec<Source> {
    source_id.map_or_else(
        || {
            let mut sources: Vec<Source> = rules
                .iter()
                .filter(|r| r.is_search_enabled())
                .map(|r| Source::from(Arc::clone(r), cfg))
                .collect();
            sources.sort_by(|left, right| {
                let left_score = quality
                    .get(&super::sources::rule_key(&left.rule))
                    .map_or(0, |entry| entry.score);
                let right_score = quality
                    .get(&super::sources::rule_key(&right.rule))
                    .map_or(0, |entry| entry.score);
                // `sort_by` 是稳定排序：同分时保留规则文件原顺序。
                right_score.cmp(&left_score)
            });
            sources
        },
        |id| {
            rules
                .iter()
                .find(|r| r.id == id)
                .map(|r| Source::from(Arc::clone(r), cfg))
                .into_iter()
                .collect()
        },
    )
}

/// 计算最终搜索结果上限，优先级：显式 `explicit`（caller 已做过 `max(0)` + `>0` 校验）→
/// `cfg.source.search_limit`（`Option<i32>`，≤0 视作未设）→ `None`（调用方兜底：书源自带 / 不限）。
///
/// query param 的校验属于调用方的输入层，不在此处做。
#[must_use]
pub fn effective_limit(explicit: Option<usize>, cfg: &AppConfig) -> Option<usize> {
    explicit.or_else(|| {
        cfg.source
            .search_limit
            .map(|v| v.max(0) as usize)
            .filter(|v| *v > 0)
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::*;
    use crate::models::{Rule, RuleSearch};

    fn rule(id: i32, disabled: bool, search_disabled: bool) -> Rule {
        Rule {
            id,
            url: format!("https://example-{id}.com"),
            name: format!("src-{id}"),
            disabled,
            search: Some(RuleSearch {
                disabled: search_disabled,
                ..RuleSearch::default()
            }),
            ..Rule::default()
        }
    }

    fn cfg_no_limit() -> AppConfig {
        AppConfig::default()
    }

    fn cfg_with_limit(n: i32) -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.source.search_limit = Some(n);
        cfg
    }

    #[test]
    fn select_sources_none_returns_all_enabled() {
        let rules = vec![
            Arc::new(rule(1, false, false)), // enabled
            Arc::new(rule(2, true, false)),  // top-level disabled → not enabled
            Arc::new(rule(3, false, true)),  // search.disabled → not enabled
            Arc::new(rule(4, false, false)), // enabled
        ];
        let cfg = cfg_no_limit();
        let sources = select_sources(&rules, &cfg, None, &HashMap::new());
        assert_eq!(sources.len(), 2, "只应选中 enabled 的源");
        assert_eq!(sources[0].rule.id, 1);
        assert_eq!(sources[1].rule.id, 4);
    }

    #[test]
    fn select_sources_orders_low_weight_sources_last() {
        let rules = vec![
            Arc::new(rule(1, false, false)),
            Arc::new(rule(2, false, false)),
            Arc::new(rule(3, false, false)),
            Arc::new(rule(4, false, false)),
        ];
        let mut quality = HashMap::new();
        quality.insert(
            "https://example-2.com".to_string(),
            SourceQuality {
                score: -80,
                consecutive_failures: 2,
                ..SourceQuality::default()
            },
        );
        quality.insert(
            "https://example-4.com".to_string(),
            SourceQuality {
                score: 40,
                ..SourceQuality::default()
            },
        );

        let sources = select_sources(&rules, &cfg_no_limit(), None, &quality);
        let ids: Vec<i32> = sources.iter().map(|source| source.rule.id).collect();
        assert_eq!(ids, [4, 1, 3, 2], "高权重在前，低权重殿后，中性源保持原序");
    }

    #[test]
    fn select_sources_some_id_filters_by_id() {
        let rules = vec![
            Arc::new(rule(1, false, false)),
            Arc::new(rule(2, false, false)),
            Arc::new(rule(3, false, false)),
        ];
        let cfg = cfg_no_limit();
        let sources = select_sources(&rules, &cfg, Some(2), &HashMap::new());
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].rule.id, 2);
    }

    #[test]
    fn select_sources_some_id_returns_disabled_too() {
        // 用户显式传 id 时不管 disabled，调用方决定怎么处理（4xx 还是 warn）
        let rules = vec![Arc::new(rule(1, true, true))];
        let cfg = cfg_no_limit();
        let sources = select_sources(&rules, &cfg, Some(1), &HashMap::new());
        assert_eq!(sources.len(), 1);
    }

    #[test]
    fn select_sources_some_id_missing_returns_empty_vec() {
        let rules = vec![Arc::new(rule(1, false, false))];
        let cfg = cfg_no_limit();
        let sources = select_sources(&rules, &cfg, Some(99), &HashMap::new());
        assert!(sources.is_empty(), "缺失的 source_id 应返回空结果");
    }

    #[test]
    fn select_sources_empty_rules_returns_empty_vec() {
        let rules: Vec<Arc<Rule>> = vec![];
        let cfg = cfg_no_limit();
        assert!(
            select_sources(&rules, &cfg, None, &HashMap::new()).is_empty(),
            "空规则列表 → 空结果"
        );
        assert!(
            select_sources(&rules, &cfg, Some(1), &HashMap::new()).is_empty(),
            "空规则列表即使指定 id 也应为空"
        );
    }

    #[test]
    fn select_sources_all_disabled_returns_empty() {
        let rules = vec![
            Arc::new(rule(1, true, true)),
            Arc::new(rule(2, true, false)),
            Arc::new(rule(3, false, true)),
        ];
        let cfg = cfg_no_limit();
        assert!(
            select_sources(&rules, &cfg, None, &HashMap::new()).is_empty(),
            "全部禁用时结果应为空"
        );
    }

    #[test]
    fn effective_limit_explicit_takes_priority() {
        let cfg = cfg_with_limit(10);
        assert_eq!(effective_limit(Some(99), &cfg), Some(99));
    }

    #[test]
    fn effective_limit_explicit_zero_still_wins_when_present() {
        // 显式 Some(0) 原样返回（不做归一）—— caller 已自己 filter。
        let cfg = cfg_no_limit();
        assert_eq!(effective_limit(Some(0), &cfg), Some(0));
    }

    #[test]
    fn effective_limit_falls_back_to_config() {
        let cfg = cfg_with_limit(20);
        assert_eq!(effective_limit(None, &cfg), Some(20));
    }

    #[test]
    fn effective_limit_config_zero_treated_as_unset() {
        assert_eq!(effective_limit(None, &cfg_with_limit(0)), None);
        assert_eq!(effective_limit(None, &cfg_with_limit(-5)), None);
    }

    #[test]
    fn effective_limit_no_config_no_explicit_returns_none() {
        let cfg = cfg_no_limit();
        assert_eq!(effective_limit(None, &cfg), None);
    }

    #[test]
    fn effective_limit_explicit_overrides_zero_config() {
        let cfg = cfg_with_limit(0);
        assert_eq!(effective_limit(Some(50), &cfg), Some(50));
    }
}
