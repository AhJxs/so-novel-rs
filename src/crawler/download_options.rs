//! 下载控制选项
//!
//! `DownloadOptions` 是 `download_*` 函数的入参壳, 包含:
//! - `progress`: 进度事件发送端 (mpsc, 一次构造后可 clone)
//! - `cancel`: 取消令牌 (内部 `Arc<AtomicBool>`)
//! - `notify`: 可选 wakeup 回调, 每次 `progress.send()` 后立即触发, 让 GPUI `drain_loop` 不等 100ms poll 周期

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::{Notify, mpsc};

use super::progress::Progress;

/// 控制下载行为的选项 (与 `AppConfig` 的字段在 UI 层做映射)。
///
/// # Examples
///
/// ```ignore
/// let opts = DownloadOptions {
///     progress: tx,
///     cancel: CancelToken::new(),
///     notify: Some(Arc::new(|| wakeup.notify())),
/// };
/// ```
pub struct DownloadOptions {
    /// 进度事件发送端。Clone 后可以多次持有 (mpsc 内部 `Arc`)。
    pub progress: mpsc::UnboundedSender<Progress>,
    /// 取消令牌。在 UI 侧 clone 一份, set 后下一次检查点会停止。
    pub cancel: CancelToken,
    /// 可选 wakeup 回调: 每次 `progress.send()` 后调用, 让 GPUI `drain_loop` 立即 pick up 事件。
    pub notify: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// 取消令牌: 在 UI 侧 clone 一份, set 后下一次检查点会停止。
/// 内部同时持有 `AtomicBool` (同步检查) 和 `tokio::sync::Notify` (异步唤醒), `cancel()` 后 <1ms 响应。
///
/// # Examples
///
/// ```
/// use so_novel_rs::crawler::download_options::CancelToken;
/// let ct = CancelToken::new();
/// let ct2 = ct.clone();
/// assert!(!ct.is_cancelled());
/// ct2.cancel();
/// assert!(ct.is_cancelled());
/// ```
#[derive(Clone)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// 创建未触发的令牌。
    #[must_use]
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }

    /// 触发取消: 设置 flag + 唤醒所有等待者, 响应 <1ms。
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// 同步检查是否已触发。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// 异步等待取消信号。比 50ms poll 循环快得多 (<1ms 响应)。
    pub async fn wait_cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        // 先注册 waiter 再复查 flag：`notify_waiters` 不保存 permit，
        // 若在 is_cancelled() 与 notified().await 之间触发 cancel，朴素写法会永久睡下去。
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wait_cancelled_returns_after_cancel() {
        let token = CancelToken::new();
        let waiter = {
            let token = token.clone();
            tokio::spawn(async move { token.wait_cancelled().await })
        };
        tokio::task::yield_now().await;
        token.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("waiter should wake up promptly")
            .expect("waiter task should not panic");
    }
}
