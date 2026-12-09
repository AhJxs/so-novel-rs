//! `SearchHistoryDelegate`：接到关键词输入框 `Input::list` 的下拉列表上。
//!
//! 输入框内容变化时由 `ListState` 调 `perform_search`，这里按关键词过滤最近
//! 搜索历史；点击或回车选中一行后写回输入框并立即发起搜索。下拉只在有匹配
//! 项时出现，因此不会给空历史或无关输入留一块空白面板。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::list::{ListDelegate, ListItem, ListState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, IndexPath, Sizable, h_flex};
use gpui_kit::{App, Context, Entity, IntoElement, ParentElement, Styled, Task, Window, div};
use rust_i18n::t;

use super::SearchPage;
use crate::desktop::components::truncate;

/// 单条历史最长展示字符数，超出用省略号，避免下拉行被撑开。
const HISTORY_LABEL_MAX_CHARS: usize = 48;

/// 关键词输入框的历史下拉。
pub(super) struct SearchHistoryDelegate {
    /// 当前查询过滤后的历史关键词，保持模型里的“最近优先”顺序。
    items: Vec<String>,
    /// 下拉内的选中行，由 `ListState` 维护。
    selected: Option<IndexPath>,
    /// 选中后写回输入框、发起搜索都要回到页面。
    page: Entity<SearchPage>,
}

impl SearchHistoryDelegate {
    pub(super) const fn new(page: Entity<SearchPage>) -> Self {
        Self {
            items: Vec::new(),
            selected: None,
            page,
        }
    }

    /// 清空缓存行；模型侧的历史由 `SearchPage` 一并清掉。
    pub(super) fn clear(&mut self) {
        self.items.clear();
        self.selected = None;
    }
}

/// 按输入框文本过滤历史。
///
/// - 空查询返回全部历史（用户点开输入框按 ↓ 就能看到最近搜索）；
/// - 非空查询忽略大小写做包含匹配；
/// - 与查询完全相同的条目不再重复展示，避免“选中后还是同一个词”。
fn matching(history: &[String], query: &str) -> Vec<String> {
    let query = query.trim().to_lowercase();
    history
        .iter()
        .filter(|keyword| {
            if query.is_empty() {
                return true;
            }
            let keyword = keyword.to_lowercase();
            keyword.contains(&query) && keyword != query
        })
        .cloned()
        .collect()
}

impl ListDelegate for SearchHistoryDelegate {
    type Item = ListItem;

    fn perform_search(
        &mut self,
        query: &str,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        let history = self
            .page
            .read(cx)
            .model
            .read(cx)
            .search_history
            .keywords()
            .to_vec();
        self.items = matching(&history, query);
        self.selected = None;
        cx.notify();
        Task::ready(())
    }

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.items.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let keyword = self.items.get(ix.row)?;
        Some(
            ListItem::new(ix)
                .selected(Some(ix) == self.selected)
                .rounded(cx.theme().radius)
                .px_2()
                .py_1p5()
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_sm()
                        .child(truncate(keyword, HISTORY_LABEL_MAX_CHARS)),
                ),
        )
    }

    fn render_section_header(
        &mut self,
        _section: usize,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        let page = self.page.clone();
        let list = cx.entity();
        Some(
            h_flex()
                .justify_between()
                .items_center()
                .px_2()
                .pb_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("Search.history.label")),
                )
                .child(
                    Button::new("search-history-clear")
                        .small()
                        .ghost()
                        .icon(Icon::new(IconName::Delete))
                        .label(t!("Search.history.clear"))
                        .on_click(move |_, _window, cx| {
                            page.update(cx, |page, cx| page.clear_search_history(cx));
                            list.update(cx, |list, cx| {
                                list.delegate_mut().clear();
                                cx.notify();
                            });
                        }),
                ),
        )
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix;
        cx.notify();
    }

    fn confirm(
        &mut self,
        _secondary: bool,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        let Some(keyword) = self.selected.and_then(|ix| self.items.get(ix.row)).cloned() else {
            return;
        };
        let page = self.page.clone();
        page.update(cx, |page, cx| {
            page.run_history_search(keyword, window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::matching;

    fn history() -> Vec<String> {
        vec![
            "Three-Body".to_string(),
            "凡人修仙传".to_string(),
            "three body problem".to_string(),
        ]
    }

    #[test]
    fn empty_query_keeps_all_in_order() {
        assert_eq!(matching(&history(), ""), history());
        assert_eq!(matching(&history(), "   "), history());
    }

    #[test]
    fn filters_case_insensitively_and_keeps_order() {
        assert_eq!(
            matching(&history(), "THREE"),
            vec!["Three-Body".to_string(), "three body problem".to_string()]
        );
    }

    #[test]
    fn hides_exact_match() {
        assert_eq!(matching(&history(), "three-body"), Vec::<String>::new());
        assert_eq!(
            matching(&history(), "three body"),
            vec!["three body problem".to_string()]
        );
    }

    #[test]
    fn trims_query_before_matching() {
        assert_eq!(
            matching(&history(), "  凡人 "),
            vec!["凡人修仙传".to_string()]
        );
    }

    #[test]
    fn no_match_yields_empty() {
        assert_eq!(matching(&history(), "不存在的书"), Vec::<String>::new());
    }
}
