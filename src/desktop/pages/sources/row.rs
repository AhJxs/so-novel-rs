//! 单条书源行渲染（5 列：序号 / name + lang tag / URL / 健康状态 / Switch）。

use gpui_kit::component::link::Link;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Sizable, StyledExt, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{App, Entity, IntoElement, ParentElement, SharedString, Styled, div, rems};
use rust_i18n::t;

use super::SourcesPage;
use crate::crawler::health::{HealthStatus, SourceHealth};
use crate::db::SourceQuality;
use crate::desktop::components::{StatusBadge, StatusKind, truncate};
use crate::models::Rule;

pub(super) fn render(
    index: usize,
    rule: &Rule,
    health: Option<&SourceHealth>,
    quality: Option<&SourceQuality>,
    page: Entity<SourcesPage>,
    cx: &App,
) -> impl IntoElement {
    let name = truncate(&rule.name, 30);
    let lang_display = if rule.language.is_empty() {
        SharedString::from("--")
    } else {
        SharedString::from(rule.language.to_uppercase())
    };
    let need_proxy = rule.need_proxy;
    let downweighted = quality.filter(|quality| quality.is_downweighted());

    h_flex()
        .px_2()
        .py_2()
        .gap_2()
        .rounded(cx.theme().radius)
        .items_center()
        // ---- 序号列 ----
        .child(
            div()
                .w_12()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("#{}", index + 1)),
        )
        // ---- 书名 + 语言 tag ----
        .child(
            h_flex().flex_1().min_w_0().items_center().gap_1().child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_hidden()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child(div().whitespace_nowrap().text_ellipsis().child(name))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .child(Tag::secondary().small().child(lang_display))
                            .when(need_proxy, |d| {
                                d.child(Tag::secondary().small().child(t!("Sources.tag.proxy")))
                            })
                            .when_some(downweighted, |d, quality| {
                                d.child(Tag::warning().small().child(format!(
                                    "{} {}",
                                    t!("Sources.tag.downweighted"),
                                    quality.score
                                )))
                            }),
                    ),
            ),
        )
        .child(
            // URL 列：`Link` 点击由内置 on_click 走 `cx.open_url`。
            // Link 不实现 Sizable，按项目惯例把字号挂在**外层 div** 上。
            div()
                .w(rems(250.0 / 16.0))
                .text_xs()
                .overflow_x_hidden()
                .child(
                    Link::new(("src-url", index as u64))
                        .href(rule.url.clone())
                        .child(truncate(&rule.url, 60)),
                ),
        )
        // ---- 健康状态 Badge ----
        // 用 `h_flex` 让 `justify_end` 生效：`div` 默认 block，Taffy 会忽略
        // block 容器上的 justify_content，Badge 实际不会右对齐。
        .child(h_flex().w(rems(150.0 / 16.0)).justify_end().child({
            let (badge_kind, label) = health.map_or_else(
                || {
                    (
                        StatusKind::Neutral,
                        t!("Sources.health.not_tested").to_string(),
                    )
                },
                |h| (health_status_kind_from(h.classify()), h.label()),
            );
            StatusBadge::new(badge_kind, label.into())
                .animated(("source-health", index as u64))
        }))
        // ---- 启用开关 ----
        .child({
            let page_for_switch = page;
            let rule_url = rule.url.clone();
            Switch::new(("src-switch", index as u64))
                .checked(!rule.disabled)
                .on_click(move |checked, _window, cx| {
                    let want_disabled = !*checked;
                    page_for_switch.update(cx, |p, cx| {
                        p.model.update(cx, |m, _cx| {
                            // 只在 model 当前状态与 UI 期望不一致时才 toggle（避免重复触发）。
                            if m.rules
                                .iter()
                                .find(|r| r.url == rule_url)
                                .map(|r| r.disabled)
                                != Some(want_disabled)
                            {
                                m.toggle_source_disabled(&rule_url);
                            }
                        });
                    });
                })
        })
}

/// `HealthStatus` (domain) → `StatusKind` (UI theme) 映射。
///
/// `crawler::health` 不依赖 `desktop`（layering 解耦），映射留在 UI 侧。
const fn health_status_kind_from(status: HealthStatus) -> StatusKind {
    use HealthStatus as H;
    match status {
        H::Ok => StatusKind::Success,
        H::Redirect => StatusKind::Info,
        H::BadResponse | H::NetworkError => StatusKind::Warning,
        H::ProbeError => StatusKind::Error,
    }
}
