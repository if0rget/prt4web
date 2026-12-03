//! 来源授权：询问用户、合并同一来源的并发询问、签发令牌。

use crate::allowlist::Allowlist;
use async_trait::async_trait;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::AbortHandle;

/// 问用户是否信任某个网站来源（桌面端实现为一个对话框）。
#[async_trait]
pub trait Authorizer: Send + Sync {
    /// 问用户是否信任这个来源。true 表示允许。
    async fn ask(&self, origin: &str) -> bool;
}

/// 一次授权询问的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthOutcome {
    Approved,
    Denied,
    TimedOut,
    /// 排队询问的来源太多，暂不受理。
    Busy,
    /// 询问过程异常结束（例如对话框实现 panic）。
    Failed,
}

type SharedOutcome = Shared<BoxFuture<'static, AuthOutcome>>;

/// 除正在询问的来源外，最多排队等待的来源数。
pub const MAX_QUEUED_ORIGINS: usize = 5;
/// 拒绝冷却表最多记录的来源数。
const MAX_COOLDOWN_ENTRIES: usize = 256;

/// 授权询问的调度：同一时刻全局只弹一个询问，其他来源排队（有上限），
/// 同一来源的并发请求共用一次询问，用户拒绝后的来源在冷却期内不再询问。
pub struct PendingAuths {
    inner: Mutex<Inner>,
    /// 全局只有一个许可：拿到许可才真正调用 `ask`。
    prompt: Semaphore,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    /// 被拒绝的来源 → 冷却结束时刻。
    cooldown: HashMap<String, Instant>,
    next_id: u64,
}

struct Entry {
    id: u64,
    shared: SharedOutcome,
    /// 还在等结果的请求数。
    waiters: usize,
    /// 已经拿到许可、正在询问用户。
    asking: bool,
    abort: AbortHandle,
}

impl Default for PendingAuths {
    fn default() -> Self {
        Self {
            inner: Mutex::default(),
            prompt: Semaphore::new(1),
        }
    }
}

impl PendingAuths {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Inner {
    fn in_cooldown(&mut self, origin: &str, now: Instant) -> bool {
        match self.cooldown.get(origin) {
            Some(until) if *until > now => true,
            Some(_) => {
                self.cooldown.remove(origin);
                false
            }
            None => false,
        }
    }

    fn start_cooldown(&mut self, origin: &str, cooldown: Duration) {
        if cooldown.is_zero() {
            return;
        }
        let now = Instant::now();
        self.cooldown.retain(|_, until| *until > now);
        if self.cooldown.len() >= MAX_COOLDOWN_ENTRIES {
            // 表满时丢掉最早到期的一条。
            if let Some(oldest) = self
                .cooldown
                .iter()
                .min_by_key(|(_, until)| **until)
                .map(|(o, _)| o.clone())
            {
                self.cooldown.remove(&oldest);
            }
        }
        self.cooldown.insert(origin.to_string(), now + cooldown);
    }

    fn remove_entry(&mut self, origin: &str, id: u64) {
        if self.entries.get(origin).is_some_and(|e| e.id == id) {
            self.entries.remove(origin);
        }
    }
}

/// 询问任务结束时（正常返回、超时或 panic 展开）把自己的条目从表中移除。
struct RemoveOnDrop {
    pending: Arc<PendingAuths>,
    origin: String,
    id: u64,
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        self.pending.lock().remove_entry(&self.origin, self.id);
    }
}

/// 一个等结果的请求。请求被丢弃（客户端断开）时减少计数；
/// 若询问还在排队且已无人等待，就撤销排队，不再弹出询问。
struct WaiterGuard {
    pending: Arc<PendingAuths>,
    origin: String,
    id: u64,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut inner = self.pending.lock();
        let Some(entry) = inner
            .entries
            .get_mut(&self.origin)
            .filter(|e| e.id == self.id)
        else {
            return;
        };
        entry.waiters -= 1;
        if entry.waiters == 0 && !entry.asking {
            let abort = entry.abort.clone();
            inner.entries.remove(&self.origin);
            // 先释放锁再撤销任务：任务被撤销时它的 RemoveOnDrop 也要拿这把锁。
            drop(inner);
            abort.abort();
        }
    }
}

/// 询问参数。
pub struct AuthorizeParams {
    pub authorizer: Arc<dyn Authorizer>,
    pub allowlist: Arc<Allowlist>,
    pub pending: Arc<PendingAuths>,
    /// 用户答复的时限，从真正调用 `ask` 时开始计算，排队时间不算。
    pub timeout: Duration,
    /// 用户拒绝后，该来源不再询问的时长。
    pub deny_cooldown: Duration,
}

/// 为尚未授权的来源取得用户答复。
///
/// - 冷却期内被拒绝过的来源直接返回 `Denied`；
/// - 同一来源同时只询问一次，所有请求共用结果；
/// - 全局同一时刻只有一个询问，其余来源排队，排队来源超过 [`MAX_QUEUED_ORIGINS`] 时返回 `Busy`；
/// - 询问一旦开始，发起方断开不会取消它；还在排队时所有等待者都断开，则撤销排队。
pub async fn authorize(origin: &str, params: AuthorizeParams) -> AuthOutcome {
    let AuthorizeParams {
        authorizer,
        allowlist,
        pending,
        timeout,
        deny_cooldown,
    } = params;
    let (shared, _waiter) = {
        let mut inner = pending.lock();
        if inner.in_cooldown(origin, Instant::now()) {
            return AuthOutcome::Denied;
        }
        let (shared, id) = if let Some(entry) = inner.entries.get_mut(origin) {
            entry.waiters += 1;
            (entry.shared.clone(), entry.id)
        } else {
            // 条目 = 正在询问的 1 个 + 排队的来源。
            if inner.entries.len() > MAX_QUEUED_ORIGINS {
                return AuthOutcome::Busy;
            }
            let id = inner.next_id;
            inner.next_id += 1;
            let origin_owned = origin.to_string();
            let pending_for_task = pending.clone();
            // 任务要等我们插入条目并释放锁之后才能访问条目，所以不会先删后插。
            let task = tokio::spawn(async move {
                let _guard = RemoveOnDrop {
                    pending: pending_for_task.clone(),
                    origin: origin_owned.clone(),
                    id,
                };
                let Ok(_permit) = pending_for_task.prompt.acquire().await else {
                    return AuthOutcome::Failed;
                };
                {
                    let mut inner = pending_for_task.lock();
                    match inner.entries.get_mut(&origin_owned).filter(|e| e.id == id) {
                        Some(entry) => entry.asking = true,
                        // 排队期间已被撤销。
                        None => return AuthOutcome::Failed,
                    }
                }
                let outcome =
                    match tokio::time::timeout(timeout, authorizer.ask(&origin_owned)).await {
                        Ok(true) => {
                            allowlist.insert(&origin_owned);
                            AuthOutcome::Approved
                        }
                        Ok(false) => AuthOutcome::Denied,
                        Err(_) => AuthOutcome::TimedOut,
                    };
                if outcome == AuthOutcome::Denied {
                    pending_for_task
                        .lock()
                        .start_cooldown(&origin_owned, deny_cooldown);
                }
                outcome
            });
            let abort = task.abort_handle();
            let shared = async move { task.await.unwrap_or(AuthOutcome::Failed) }
                .boxed()
                .shared();
            inner.entries.insert(
                origin.to_string(),
                Entry {
                    id,
                    shared: shared.clone(),
                    waiters: 1,
                    asking: false,
                    abort,
                },
            );
            (shared, id)
        };
        (
            shared,
            WaiterGuard {
                pending: pending.clone(),
                origin: origin.to_string(),
                id,
            },
        )
    };
    shared.await
}

/// 内存中的令牌表：令牌 → 所属来源。按哈希表键查找，不逐字节比较令牌。
#[derive(Default)]
pub struct TokenStore {
    tokens: RwLock<HashMap<String, String>>,
}

impl TokenStore {
    /// 签发新令牌：32 个随机字节的小写十六进制。
    pub fn issue(&self, origin: &str) -> String {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("系统随机数源不可用");
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.tokens
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), origin.to_string());
        token
    }

    /// 令牌所属的来源。
    pub fn origin_of(&self, token: &str) -> Option<String> {
        self.tokens
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(token)
            .cloned()
    }
}
