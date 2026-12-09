//! `SourcesDelegate`: `gpui_kit::component::list::List` 的 delegate，持有 page handle + 当前页 (index, Rule) + health map。

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::component::list::{ListDelegate, ListItem, ListState};
use gpui_kit::component::{ActiveTheme as _, IndexPath};
use gpui_kit::{App, Context, Entity, ParentElement, Styled, Window, px};

use super::{SourcesPage, row};
use crate::crawler::health::SourceHealth;
use crate::db::SourceQuality;
use crate::models::Rule;

pub(super) struct SourcesDelegate {
    pub(super) page_items: Vec<(usize, Arc<Rule>)>,
    pub(super) health: Arc<HashMap<i32, SourceHealth>>,
    pub(super) quality: Arc<HashMap<String, SourceQuality>>,
    pub(super) selected_index: Option<IndexPath>,
    pub(super) page_handle: Entity<SourcesPage>,
}

impl SourcesDelegate {
    pub(super) fn new(page_handle: Entity<SourcesPage>) -> Self {
        Self {
            page_items: Vec::new(),
            health: Arc::new(HashMap::new()),
            quality: Arc::new(HashMap::new()),
            selected_index: None,
            page_handle,
        }
    }
}

impl ListDelegate for SourcesDelegate {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.page_items.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        // 借用当前页条目即可 —— 渲染只读，不复制规则。
        let (global_index, rule) = self.page_items.get(ix.row)?;
        let health_status = self.health.get(&rule.id).cloned();
        let quality = self
            .quality
            .get(&crate::core::sources::rule_key(rule))
            .cloned();
        Some(
            ListItem::new(ix)
                .selected(Some(ix) == self.selected_index)
                .rounded(cx.theme().radius)
                .mb(px(4.))
                .child(row::render(
                    *global_index,
                    rule,
                    health_status.as_ref(),
                    quality.as_ref(),
                    self.page_handle.clone(),
                    &*cx,
                )),
        )
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected_index = ix;
        cx.notify();
    }
}
