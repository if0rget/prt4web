//! 授权询问：为每次询问开一个授权窗口，等待用户点击“允许”或“拒绝”。
//!
//! 等待时限由本地服务负责（超时后直接丢弃 `ask` 的 future），所以这里的询问必须可以被随时丢弃：
//! 丢弃时由 [`CleanupOnDrop`] 移除进行中的条目并关闭授权窗口。

use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tokio::sync::oneshot;

/// 授权窗口标签的前缀，完整标签是 `authorize-<id>`。
pub const WINDOW_PREFIX: &str = "authorize-";

/// 某次授权询问对应的窗口标签。
pub fn window_label(id: &str) -> String {
    format!("{WINDOW_PREFIX}{id}")
}

/// 授权窗口出现后，至少过这么久才接受“允许”。
///
/// 弹窗时机由网页控制：网页可以诱导用户连续点击，再恰好在点击位置弹出授权窗口，
/// 让一次本来要点在浏览器里的点击落在“允许”上。“拒绝”不受此限制。
pub const MIN_ALLOW_AGE: Duration = Duration::from_millis(1000);

struct Entry {
    origin: String,
    answer: oneshot::Sender<bool>,
    /// 开始计算“允许”最短等待时间的时刻（授权窗口建好的时刻）。
    shown_at: Instant,
}

/// 进行中的授权询问：id → (来源, 答复通道, 窗口出现时刻)。与窗口无关，可单独测试。
pub struct PendingAuthorizations {
    entries: Mutex<HashMap<String, Entry>>,
    min_allow_age: Duration,
}

impl Default for PendingAuthorizations {
    fn default() -> Self {
        Self::with_min_allow_age(MIN_ALLOW_AGE)
    }
}

impl PendingAuthorizations {
    /// 指定窗口出现后多久才接受“允许”（默认 [`MIN_ALLOW_AGE`]）。
    pub fn with_min_allow_age(min_allow_age: Duration) -> Self {
        Self {
            entries: Mutex::default(),
            min_allow_age,
        }
    }

    /// 登记一次询问，返回随机 id（32 字节的小写十六进制）和等待答复的接收端。
    pub fn create(&self, origin: &str) -> (String, oneshot::Receiver<bool>) {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("系统随机数源不可用");
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let (tx, rx) = oneshot::channel();
        self.lock().insert(
            id.clone(),
            Entry {
                origin: origin.to_string(),
                answer: tx,
                shown_at: Instant::now(),
            },
        );
        (id, rx)
    }

    /// 授权窗口建好后调用：“允许”的最短等待时间从此刻重新计算。
    pub fn mark_window_created(&self, id: &str) {
        if let Some(entry) = self.lock().get_mut(id) {
            entry.shown_at = Instant::now();
        }
    }

    /// 询问的来源；询问已答复或已撤销时为 None。
    pub fn origin_of(&self, id: &str) -> Option<String> {
        self.lock().get(id).map(|entry| entry.origin.clone())
    }

    /// 送出答复并移除条目。id 不存在（从未登记、已答复或已撤销）时返回 false；
    /// 窗口出现还不到最短等待时间就“允许”时也返回 false，条目保留、继续等待答复。
    pub fn resolve(&self, id: &str, allow: bool) -> bool {
        let mut entries = self.lock();
        let Some(entry) = entries.get(id) else {
            return false;
        };
        if allow && entry.shown_at.elapsed() < self.min_allow_age {
            return false;
        }
        let entry = entries.remove(id).expect("条目刚刚查到");
        // 接收端已丢弃说明询问已经结束，答复无人需要，忽略即可。
        let _ = entry.answer.send(allow);
        true
    }

    /// 不答复直接撤销。接收端会得到错误，调用方按拒绝处理。
    pub fn remove(&self, id: &str) {
        self.lock().remove(id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 询问结束（得到答复，或询问的 future 被丢弃）时移除条目并执行收尾动作（关闭窗口）。
pub struct CleanupOnDrop<F: FnOnce()> {
    pending: Arc<PendingAuthorizations>,
    id: String,
    on_drop: Option<F>,
}

impl<F: FnOnce()> CleanupOnDrop<F> {
    pub fn new(pending: Arc<PendingAuthorizations>, id: String, on_drop: F) -> Self {
        Self {
            pending,
            id,
            on_drop: Some(on_drop),
        }
    }
}

impl<F: FnOnce()> Drop for CleanupOnDrop<F> {
    fn drop(&mut self) {
        self.pending.remove(&self.id);
        if let Some(on_drop) = self.on_drop.take() {
            on_drop();
        }
    }
}

/// 用授权窗口询问用户。
pub struct DialogAuthorizer {
    app: AppHandle,
    pending: Arc<PendingAuthorizations>,
}

impl DialogAuthorizer {
    pub fn new(app: AppHandle, pending: Arc<PendingAuthorizations>) -> Self {
        Self { app, pending }
    }
}

#[async_trait]
impl prt_server::Authorizer for DialogAuthorizer {
    async fn ask(&self, origin: &str) -> bool {
        let (id, answer) = self.pending.create(origin);
        let label = window_label(&id);
        let app = self.app.clone();
        let close_label = label.clone();
        let _cleanup = CleanupOnDrop::new(self.pending.clone(), id.clone(), move || {
            if let Some(window) = app.get_webview_window(&close_label) {
                eprintln!("关闭授权窗口 {close_label}");
                if let Err(e) = window.close() {
                    eprintln!("关闭授权窗口失败：{e}");
                }
            }
        });

        let window = WebviewWindowBuilder::new(
            &self.app,
            &label,
            WebviewUrl::App(format!("index.html#/authorize?id={id}").into()),
        )
        .title("prt4web 授权")
        .inner_size(420.0, 260.0)
        .resizable(false)
        .always_on_top(true)
        .center()
        .focused(true)
        .build();
        let window = match window {
            Ok(window) => window,
            Err(e) => {
                eprintln!("打开授权窗口失败：{e}");
                return false;
            }
        };
        self.pending.mark_window_created(&id);
        eprintln!("已打开授权窗口 {label}，来源 {origin}");

        // 用户直接关掉窗口等同拒绝。条目已答复或已撤销时这里什么也不做。
        let pending = self.pending.clone();
        window.on_window_event(move |event| {
            if let WindowEvent::Destroyed = event {
                pending.resolve(&id, false);
            }
        });

        answer.await.unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn resolve_delivers_answer() {
        let pending = PendingAuthorizations::with_min_allow_age(Duration::ZERO);
        let (id, rx) = pending.create("http://localhost:5500");
        assert_eq!(
            pending.origin_of(&id).as_deref(),
            Some("http://localhost:5500")
        );
        assert!(pending.resolve(&id, true));
        assert_eq!(rx.await, Ok(true));
        assert_eq!(pending.origin_of(&id), None);
    }

    #[tokio::test]
    async fn resolve_unknown_id_is_false() {
        let pending = PendingAuthorizations::default();
        assert!(!pending.resolve("no-such-id", true));
        let (id, _rx) = pending.create("http://a.example");
        assert!(pending.resolve(&id, false));
        // 同一个 id 只能答复一次。
        assert!(!pending.resolve(&id, true));
    }

    #[tokio::test]
    async fn ids_are_unique_and_unguessable() {
        let pending = PendingAuthorizations::default();
        let (a, _ra) = pending.create("http://a.example");
        let (b, _rb) = pending.create("http://a.example");
        assert_ne!(a, b);
        assert!(a.len() >= 32 && b.len() >= 32);
        // id 会拼进窗口标签，只能含标签允许的字符。
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[tokio::test]
    async fn dropped_sender_reads_as_deny() {
        let pending = PendingAuthorizations::default();
        let (id, rx) = pending.create("http://a.example");
        pending.remove(&id);
        assert_eq!(pending.origin_of(&id), None);
        let answer = rx.await;
        assert!(answer.is_err());
        assert!(!answer.unwrap_or(false));
    }

    #[tokio::test]
    async fn abandoned_ask_removes_entry_and_runs_cleanup() {
        let pending = Arc::new(PendingAuthorizations::default());
        let (id, rx) = pending.create("http://a.example");
        let cleaned = Arc::new(AtomicBool::new(false));
        let flag = cleaned.clone();
        // 模拟服务端超时：询问的 future（持有 guard 和 receiver）被直接丢弃。
        let ask = {
            let guard = CleanupOnDrop::new(pending.clone(), id.clone(), move || {
                flag.store(true, Ordering::SeqCst)
            });
            async move {
                let _guard = guard;
                rx.await.unwrap_or(false)
            }
        };
        let timed_out = tokio::time::timeout(std::time::Duration::from_millis(10), ask).await;
        assert!(timed_out.is_err());
        assert_eq!(pending.origin_of(&id), None);
        assert!(cleaned.load(Ordering::SeqCst));
        // 窗口晚到的答复不会生效。
        assert!(!pending.resolve(&id, true));
    }

    #[tokio::test]
    async fn allow_before_min_age_is_refused_and_stays_pending() {
        let pending = PendingAuthorizations::with_min_allow_age(Duration::from_secs(60));
        let (id, mut rx) = pending.create("http://a.example");
        assert!(!pending.resolve(&id, true));
        assert_eq!(pending.origin_of(&id).as_deref(), Some("http://a.example"));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn allow_after_min_age_succeeds() {
        let pending = PendingAuthorizations::with_min_allow_age(Duration::from_millis(20));
        let (id, rx) = pending.create("http://a.example");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(pending.resolve(&id, true));
        assert_eq!(rx.await, Ok(true));
    }

    #[tokio::test]
    async fn deny_before_min_age_succeeds() {
        let pending = PendingAuthorizations::with_min_allow_age(Duration::from_secs(60));
        let (id, rx) = pending.create("http://a.example");
        assert!(pending.resolve(&id, false));
        assert_eq!(rx.await, Ok(false));
        assert_eq!(pending.origin_of(&id), None);
    }

    #[tokio::test]
    async fn window_created_restarts_min_age() {
        // 计时用真实时钟。紧接着 mark_window_created 的那次“允许”必须落在最短等待时间之内，
        // 所以这个时间要远大于两次相邻调用之间可能的停顿（CI 机器繁忙时可达几十上百毫秒）。
        let min_age = Duration::from_secs(2);
        let pending = PendingAuthorizations::with_min_allow_age(min_age);
        let (id, _rx) = pending.create("http://a.example");
        // 从登记时刻算已经超过最短等待时间。
        tokio::time::sleep(min_age + Duration::from_millis(100)).await;
        // 窗口建好的时刻才开始计时。
        pending.mark_window_created(&id);
        assert!(!pending.resolve(&id, true));
        tokio::time::sleep(min_age + Duration::from_millis(100)).await;
        assert!(pending.resolve(&id, true));
    }

    #[test]
    fn default_min_allow_age_is_one_second() {
        assert_eq!(MIN_ALLOW_AGE, Duration::from_millis(1000));
    }
}
