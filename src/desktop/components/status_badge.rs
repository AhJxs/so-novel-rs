//! StatusBadge：薄封装 gpui-kit 组件库的 `Badge`。
//!
//! gpui-kit 组件库本身已有 `Badge` + `Alert`，颜色自动走 `cx.theme().info / success / warning / error`。
//! 这里只做"业务命名 → Badge"的便捷构造器，不引入新调色板。

use gpui_kit::base::motion::transition;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::badge::Badge;
use gpui_kit::{
    App, ElementId, Hsla, IntoElement, ParentElement, RenderOnce, SharedString, Styled, Window, div,
};

use crate::desktop::motion;

/// 业务状态的 4 个语义色（与 gpui-kit 组件库的主题色对齐）。
#[derive(Debug, Clone, Copy)]
pub enum StatusKind {
    /// 提示色（蓝）。
    Info,
    /// 成功色（绿）。
    Success,
    /// 警告色（黄）。
    Warning,
    /// 错误色（红）。
    Error,
    /// 中性 / 默认 — 没有特定语义，用 `muted_foreground` 兜底。
    Neutral,
}

impl StatusKind {
    fn color(self, cx: &App) -> Hsla {
        match self {
            Self::Info => cx.theme().info,
            Self::Success => cx.theme().success,
            Self::Warning => cx.theme().warning,
            Self::Error => cx.theme().danger,
            Self::Neutral => cx.theme().muted_foreground,
        }
    }
}

/// 状态徽章。`RenderOnce` — 一行小标签，用于 tasks / sources / books 等列表。
#[derive(IntoElement)]
pub struct StatusBadge {
    kind: StatusKind,
    label: SharedString,
    /// 可选的状态色过渡 key；缺省时颜色直接到位（静态徽章）。
    id: Option<ElementId>,
}

impl StatusBadge {
    /// 以语义色和标签文本构造徽章。
    #[must_use]
    pub const fn new(kind: StatusKind, label: SharedString) -> Self {
        Self {
            kind,
            label,
            id: None,
        }
    }

    /// 让语义色变化走 120ms 过渡；`id` 必须在同一列表内唯一且稳定。
    #[must_use]
    pub fn animated(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }
}

impl RenderOnce for StatusBadge {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { kind, label, id } = self;
        let color = kind.color(cx);
        let color = id.map_or(color, |id| {
            transition((id, "color"), color, motion::fast(cx), window, cx)
        });
        // gpui-kit 组件库的 Badge 自带样式；这里只覆盖 .text_color 让"业务名 → 主题色"
        // 的映射集中在一处。
        div()
            .text_sm()
            .text_color(color)
            .child(Badge::new().child(label))
    }
}
