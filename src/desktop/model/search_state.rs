//! 搜索页运行时状态：结果列表、详情/目录预取缓存、封面缓存与各后台通道。

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use lru::LruCache;
use reqwest::Client;
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use super::cover::{CoverEntry, cover_entry_from_bytes};
use super::toc::{TocCache, TocEvent, TocState};
use crate::core::{DrainOutcome, try_drain_all};
use crate::models::{BookDetail, SearchResult};

/// 封面结果缓存最大条目数。64 条 ≈ 5-10MB, 让长会话的内存有界
/// （旧实现是无上限 `HashMap`, 会累积所有查看过的封面）。
const COVER_CACHE_CAPACITY: NonZeroUsize = match NonZeroUsize::new(64) {
    Some(n) => n,
    None => unreachable!(),
};

/// 搜索页状态（含后台通道）。
pub struct SearchState {
    /// 输入框里当前的关键词。
    pub keyword: String,
    /// `None` = 聚合搜索；`Some(rule_id)` = 仅当前书源。
    pub source_id: Option<i32>,

    /// 上一次真正提交的关键词，用于判断是否重复搜索。
    pub last_keyword: Option<String>,
    /// 当前展示的搜索结果列表。元素共享 `Arc`，过滤/分页/渲染只搬引用。
    pub results: Vec<Arc<SearchResult>>,
    /// 结果集版本号，UI 列表缓存用它作 key 的一部分。
    pub results_version: u64,
    /// 各源搜索状态 (true = 跑完), 让 UI 显示哪个源还在等。
    /// 用 `Arc` 快照：渲染时整体 clone 只是 refcount bump，drain 时 `make_mut` 写回。
    pub source_status: Arc<Vec<(i32, String, SourceStatus)>>,
    /// 本次搜索的源权重分（取自书源自动降权历史）；结果完成时按它稳定排序。
    pub source_rank: HashMap<i32, i32>,
    /// 本轮已经回传、但还没写进 `SourcesConfig` 的源成败。
    /// `events::drain` 每轮取走并应用到持久化状态，搜索结束时统一落盘一次。
    pub pending_source_outcomes: Vec<(i32, bool)>,
    /// 是否有搜索正在进行。
    pub running: bool,
    /// 最近一次搜索的整体错误。
    pub last_error: Option<String>,

    /// 后台搜索通过此通道汇报"单源完成"。
    pub rx: Option<mpsc::UnboundedReceiver<SourceSearchEvent>>,
    /// 本次搜索预计返回的源数量。
    pub expected: usize,
    /// 已收到结果的源数量。
    pub received: usize,

    /// 结果列表中当前选中的行下标。
    pub selected: Option<usize>,
    /// 每个 (源 ID, 书 URL) 的详情加载状态。
    pub detail_cache: HashMap<(i32, String), DetailState>,
    /// 详情预取的后台通道。
    pub detail_rx: Option<mpsc::UnboundedReceiver<DetailEvent>>,

    /// 搜索结束后是否自动执行结果过滤。
    pub filter_after_done: bool,

    /// 每个 (源 ID, 书 URL) 的目录预取状态 + 预取后台通道。
    pub toc: TocCache,
    /// 下载章节范围的下界（含）。
    pub chapter_range_start: u32,
    /// 下载章节范围的上界（含）。
    pub chapter_range_end: u32,

    /// 封面下载任务的发送端。
    pub cover_tx: Option<mpsc::UnboundedSender<CoverEvent>>,
    /// 封面下载完成的接收端。
    pub cover_rx: Option<mpsc::UnboundedReceiver<CoverEvent>>,
    /// 封面结果缓存; 上限 `COVER_CACHE_CAPACITY`, 切 active rule 时整表 `clear()`。
    pub cover_cache: LruCache<(i32, String), CoverEntry>,
    /// 正在下载中的封面 URL; 防止重复 spawn。
    pub cover_in_flight: HashSet<(i32, String)>,
    /// `drain_detail` 期间收集的待 prefetch 封面 URL, 之后由 `AppModel` 统一派发。
    pub pending_cover_prefetch: Vec<(i32, String)>,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            keyword: String::new(),
            source_id: None,
            last_keyword: None,
            results: Vec::new(),
            results_version: 0,
            source_status: Arc::new(Vec::new()),
            source_rank: HashMap::new(),
            pending_source_outcomes: Vec::new(),
            running: false,
            last_error: None,
            rx: None,
            expected: 0,
            received: 0,
            selected: None,
            detail_cache: HashMap::new(),
            detail_rx: None,
            filter_after_done: false,
            toc: TocCache::default(),
            chapter_range_start: 0,
            chapter_range_end: 0,
            cover_tx: None,
            cover_rx: None,
            cover_cache: LruCache::new(COVER_CACHE_CAPACITY),
            cover_in_flight: HashSet::new(),
            pending_cover_prefetch: Vec::new(),
        }
    }
}

/// 详情面板加载状态。
#[derive(Debug, Clone)]
pub enum DetailState {
    /// 详情尚未返回。
    Pending,
    /// 已拿到书籍详情。
    Loaded(Box<BookDetail>),
    /// 详情抓取失败，附错误文本。
    Failed(String),
}

impl DetailState {
    /// 仅当 Loaded 状态可取书；Pending/Failed 返回 None。
    #[must_use]
    pub fn book(&self) -> Option<&BookDetail> {
        match self {
            Self::Loaded(b) => Some(b),
            _ => None,
        }
    }
}

/// 详情后台 → UI 通道事件。
#[derive(Debug)]
pub struct DetailEvent {
    /// 完成预取的书源 ID。
    pub source_id: i32,
    /// 该书的详情页 URL，作为缓存 key 的另一半。
    pub url: String,
    /// 预取结果状态。
    pub state: DetailState,
}

/// 封面下载完成事件。后台 HTTP 下载 → UI 构造 `CoverEntry`。
#[derive(Debug)]
pub struct CoverEvent {
    /// 封面所属书源 ID。
    pub source_id: i32,
    /// 封面图片的 URL。
    pub url: String,
    /// 下载成功：Some(bytes)；失败：None。
    pub bytes: Option<Vec<u8>>,
}

/// 单个书源在本次聚合搜索中的进度状态。
#[derive(Debug, Clone)]
pub enum SourceStatus {
    /// 请求已派发，结果未回。
    Pending,
    /// 成功，附该源返回的结果条数。
    Ok(usize),
    /// 错误简短文案
    Err(String),
}

/// 后台聚合搜索向 UI 推送的事件（每源 1 条）。
#[derive(Debug)]
pub struct SourceSearchEvent {
    /// 完成搜索的书源 ID。
    pub source_id: i32,
    /// 书源显示名，用于状态条与错误归属。
    pub source_name: String,
    /// 单源搜索结果。`AppError` 承载 [`crate::parser::SearchError`] / 任务异常退出;
    /// 调用方用 `e.message()` 拿 i18n 渲染文本。
    pub result: crate::error::AppResult<Vec<SearchResult>>,
}

impl SearchState {
    /// rule 集合整体变化时（切活跃书源文件 / 导入触发 active 重载）调用。
    /// `source_id: i32` 是数值弱匹配 —— 同一 id 在新文件里可能指向完全不同的源,
    /// 留着旧 results 会让用户点到错源下载, 所以整体退到 `Default`; `keyword` 必须保留。
    pub fn clear_results_and_caches(&mut self) {
        let keyword = std::mem::take(&mut self.keyword);
        *self = Self::default();
        self.keyword = keyword;
    }

    /// 排空通道；返回是否有事件（触发 repaint）。
    pub fn drain(&mut self) -> bool {
        let mut any = false;
        let _ = try_drain_all(&mut self.rx, |ev: SourceSearchEvent| {
            any = true;
            self.received += 1;
            let success = ev.result.is_ok();
            self.pending_source_outcomes.push((ev.source_id, success));
            let status = match ev.result {
                Ok(list) => {
                    let n = list.len();
                    self.results.extend(list.into_iter().map(Arc::new));
                    SourceStatus::Ok(n)
                }
                Err(e) => {
                    let line = e.message();
                    let truncated: String = line.chars().take(60).collect();
                    SourceStatus::Err(truncated)
                }
            };
            let source_status = Arc::make_mut(&mut self.source_status);
            if let Some(slot) = source_status
                .iter_mut()
                .find(|(id, _, _)| *id == ev.source_id)
            {
                slot.2 = status;
            } else {
                source_status.push((ev.source_id, ev.source_name, status));
            }
        });
        if self.received >= self.expected && self.expected > 0 {
            self.running = false;
            self.rx = None;
            // 先按源权重排一次，再走相关性过滤：`filter_sort` 同分时按原顺序
            // 兜底，这一步让低权重源在同等相关度下自然靠后。
            self.sort_results_by_source_rank();
            if self.filter_after_done
                && let Some(kw) = self.last_keyword.as_deref()
            {
                let new_results = crate::parser::filter_sort(&self.results, kw);
                self.selected = None;
                self.results = new_results;
            }
        }

        let detail_changed = self.drain_detail();
        let cover_changed = self.drain_cover();
        let toc_changed = self.drain_toc();
        any |= detail_changed || cover_changed || toc_changed;

        // 搜索结果 / 详情 / 封面 / TOC 有事件时 bump 一档，让含 `results_version`
        // 的缓存 key 失效（一次 bump 即够，无需按变化次数计数）。
        if any {
            self.results_version = self.results_version.wrapping_add(1);
        }
        any
    }

    /// 按本次搜索的源权重稳定降序排列结果；同源内部保持到达顺序。
    fn sort_results_by_source_rank(&mut self) {
        if self.results.is_empty() {
            return;
        }
        self.results.sort_by_key(|result| {
            std::cmp::Reverse(
                self.source_rank
                    .get(&result.source_id)
                    .copied()
                    .unwrap_or(0),
            )
        });
    }

    /// 排空详情后台通道。
    fn drain_detail(&mut self) -> bool {
        let mut any = false;
        let _ = try_drain_all(&mut self.detail_rx, |ev: DetailEvent| {
            any = true;
            // 详情带回 cover_url 时先入队, 由 `AppModel` 统一下载（见 `events::drain`）。
            if let DetailState::Loaded(book) = &ev.state
                && let Some(cover_url) = book
                    .cover_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                self.pending_cover_prefetch
                    .push((ev.source_id, cover_url.to_string()));
            }
            self.detail_cache.insert((ev.source_id, ev.url), ev.state);
        });
        any
    }

    /// 排空封面下载完成事件通道。
    fn drain_cover(&mut self) -> bool {
        let mut any = false;
        let outcome = try_drain_all(&mut self.cover_rx, |ev: CoverEvent| {
            any = true;
            self.cover_in_flight.remove(&(ev.source_id, ev.url.clone()));
            let entry = cover_entry_from_bytes(ev.source_id, &ev.url, ev.bytes);
            self.cover_cache.put((ev.source_id, ev.url), entry);
        });
        // sender 已 drop: 清掉 `cover_tx`, 免得之后 `spawn_cover_download` 误用旧 tx。
        if matches!(outcome, DrainOutcome::Disconnected) {
            self.cover_tx = None;
        }
        any
    }

    /// 排空 TOC 预取后台通道。
    fn drain_toc(&mut self) -> bool {
        let mut any = false;
        let _ = try_drain_all(&mut self.toc.rx, |ev: TocEvent| {
            any = true;
            // 首次加载完成时初始化章节范围。
            if let TocState::Loaded(_, chapters) = &ev.state
                && (self.chapter_range_start == 0 || self.chapter_range_end == 0)
            {
                self.chapter_range_start = 1;
                self.chapter_range_end = chapters.len() as u32;
            }
            self.toc.entries.insert((ev.source_id, ev.url), ev.state);
        });
        any
    }

    /// 派一个封面下载任务。已有缓存 / 正在下载 / url 为空时直接返回（幂等）。
    pub fn spawn_cover_download(
        &mut self,
        source_id: i32,
        url: &str,
        client: &Client,
        runtime: &Runtime,
    ) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        let key = (source_id, url.to_string());
        // 用 `peek` 而非 `contains`: 这里只判断"是否要发请求", 不需要 promote 顺序。
        if self.cover_cache.peek(&key).is_some() || self.cover_in_flight.contains(&key) {
            return;
        }
        self.cover_in_flight.insert(key);

        let tx = if let Some(t) = self.cover_tx.as_ref() {
            t.clone()
        } else {
            let (t, r) = mpsc::unbounded_channel();
            self.cover_tx = Some(t.clone());
            self.cover_rx = Some(r);
            t
        };

        let url_owned = url.to_string();
        let source_id_send = source_id;
        // `client` 借自 caller 不能跨 `.await` move; `Client::clone` 是廉价
        // Arc clone (共享连接池), 正是"跨任务复用"要的语义。
        let client = client.clone();
        runtime.spawn(async move {
            let key_send = (source_id_send, url_owned.clone());
            let referer = crate::http::origin_or_self(&url_owned);
            let ua = crate::http::user_agent::random_user_agent();
            let result: Option<Vec<u8>> = match client
                .get(&url_owned)
                .timeout(Duration::from_secs(15))
                .header(reqwest::header::USER_AGENT, ua)
                .header(reqwest::header::REFERER, referer)
                .header(reqwest::header::ACCEPT, "image/*,*/*;q=0.8")
                .send()
                .await
            {
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        match crate::http::read_body_limited(r, crate::http::MAX_IMAGE_BYTES).await
                        {
                            Ok(b) if !b.is_empty() => Some(b),
                            Ok(_) => {
                                tracing::warn!("封面下载失败（已忽略）: 空 body for {}", url_owned);
                                None
                            }
                            Err(e) => {
                                tracing::warn!("封面下载失败（已忽略）: {e} for {}", url_owned);
                                None
                            }
                        }
                    } else {
                        tracing::warn!("封面下载失败（已忽略）: HTTP {} for {}", status, url_owned);
                        None
                    }
                }
                Err(e) => {
                    tracing::warn!("封面请求失败（已忽略）: {e} for {}", url_owned);
                    None
                }
            };

            let _ = tx.send(CoverEvent {
                source_id: key_send.0,
                url: key_send.1,
                bytes: result,
            });
        });
    }
}

#[cfg(test)]
mod search_state_tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn cover_cache_initially_empty() {
        let s = SearchState::default();
        assert!(s.cover_cache.is_empty());
        assert!(s.cover_in_flight.is_empty());
        assert!(s.cover_rx.is_none());
        assert!(s.cover_tx.is_none());
        assert!(
            s.pending_cover_prefetch.is_empty(),
            "初始状态不应有待预取的封面请求"
        );
    }

    fn make_test_client() -> Client {
        crate::http::client::build_async_client(
            &AppConfig::default(),
            &crate::http::client::ClientOptions::default(),
        )
        .unwrap()
    }

    #[test]
    fn spawn_cover_download_is_idempotent() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = make_test_client();
        let mut s = SearchState::default();
        let url = "https://example.com/cover.png";

        s.spawn_cover_download(1, url, &client, &rt);
        let in_flight_after_first = s.cover_in_flight.len();
        assert_eq!(in_flight_after_first, 1);

        s.spawn_cover_download(1, url, &client, &rt);
        assert_eq!(s.cover_in_flight.len(), 1, "重复调用不应重复入队");

        s.spawn_cover_download(1, "  https://example.com/cover.png  ", &client, &rt);
        assert_eq!(
            s.cover_in_flight.len(),
            1,
            "带空格的同一 URL 也不应重复入队"
        );
    }

    #[test]
    fn spawn_cover_download_skips_empty_url() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = make_test_client();
        let mut s = SearchState::default();

        s.spawn_cover_download(1, "", &client, &rt);
        s.spawn_cover_download(1, "   ", &client, &rt);
        assert!(s.cover_in_flight.is_empty());
    }

    /// 回归测试: 跑完 spawn 后 drop `multi_thread` runtime 不应触发
    /// "Cannot drop a runtime in a context where blocking is not allowed"。
    #[test]
    fn cover_runtime_drop_does_not_panic() {
        use std::sync::Arc;
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("so-novel-rt-test")
                .build()
                .unwrap(),
        );
        let client = make_test_client();
        let mut s = SearchState::default();

        s.spawn_cover_download(1, "https://example.com/cover.png", &client, &rt);
        std::thread::sleep(Duration::from_millis(500));
        drop(rt);
    }

    /// 回归测试：切活跃书源文件后旧 results / 缓存全部清空, 但用户输入的
    /// `keyword` 保留 —— `source_id` 是数值弱匹配, 旧 id 可能指向完全不同的
    /// rule, 留旧结果会让用户点到错源下载。
    #[test]
    fn clear_results_and_caches_resets_rule_bound_state() {
        let mut s = SearchState {
            keyword: "校花".to_string(),
            ..Default::default()
        };
        s.source_id = Some(3);
        s.last_keyword = Some("校花".to_string());
        s.results.push(Arc::new(SearchResult {
            source_id: 3,
            source_name: "梦书中文".to_string(),
            url: "http://www.mcxs.la/148_148487/".to_string(),
            book_name: "校花别追了".to_string(),
            ..Default::default()
        }));
        s.detail_cache.insert(
            (3, "http://www.mcxs.la/148_148487/".to_string()),
            DetailState::Loaded(Box::default()),
        );
        s.toc.entries.insert(
            (3, "http://www.mcxs.la/148_148487/".to_string()),
            TocState::Loaded(Box::default(), vec![]),
        );
        s.cover_cache.put(
            (3, "http://example.com/c.jpg".to_string()),
            CoverEntry::Failed("test".to_string()),
        );

        s.clear_results_and_caches();
        // 二次 clear 在 default 状态上不应 panic。
        s.clear_results_and_caches();

        assert_eq!(s.keyword, "校花");
        assert!(s.source_id.is_none(), "source_id 应重置为 None");
        assert!(s.results.is_empty(), "results 应清空");
        assert!(s.detail_cache.is_empty(), "detail_cache 应清空");
        assert!(s.toc.entries.is_empty(), "toc 缓存应清空");
        assert!(s.cover_cache.is_empty(), "cover_cache 应清空");
    }
}
