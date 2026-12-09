//! `AppModel` 搜索相关方法
//!
//! 全部 thin delegator, 实际逻辑在 `crate::desktop::model::ops::search`.

use super::{AppModel, ops};

impl AppModel {
    /// 派聚合搜索任务。返回是否成功派发。
    ///
    /// # Examples
    ///
    /// ```ignore
    /// if model.spawn_search() {
    ///     // 搜索已启动, 等事件流回填
    /// }
    /// ```
    pub fn spawn_search(&mut self) -> bool {
        let started = ops::spawn_search(
            &self.rules,
            &self.sources_config.quality,
            &self.config,
            &self.http,
            self.runtime,
            &self.wakeup,
            &mut self.search,
        );
        if started {
            let keyword = self.search.keyword.clone();
            self.search_history.record(&keyword);
            self.save_search_history();
        }
        started
    }

    /// 清空搜索历史并立即落盘。
    pub fn clear_search_history(&mut self) {
        self.search_history.clear();
        self.save_search_history();
    }

    /// 选中某条搜索结果; 如果之前没拉过详情就 spawn 一次。
    pub fn select_search_result(&mut self, idx: usize) {
        ops::select_search_result(
            &self.rules,
            &self.config,
            &self.http,
            self.runtime,
            &self.wakeup,
            &mut self.search,
            idx,
        );
    }
}
