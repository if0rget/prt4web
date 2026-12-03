//! 来源授权：询问用户、合并同一来源的并发询问、签发令牌。

use crate::allowlist::Allowlist;
use async_trait::async_trait;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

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
    /// 询问过程异常结束（例如对话框实现 panic）。
    Failed,
}

type SharedOutcome = Shared<BoxFuture<'static, AuthOutcome>>;

/// 正在进行中的询问：来源 → 共享的结果。询问结束（含 panic）时条目被移除。
#[derive(Default)]
pub struct PendingAuths {
    map: Mutex<HashMap<String, SharedOutcome>>,
}

impl PendingAuths {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, SharedOutcome>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 询问结束时（正常返回、超时或 panic 展开）把条目从表中移除。
struct RemoveOnDrop {
    pending: Arc<PendingAuths>,
    origin: String,
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        // 新条目只会在旧条目移除之后才插入，所以这里移除的一定是本次询问自己的条目。
        self.pending.lock().remove(&self.origin);
    }
}

/// 为尚未授权的来源取得用户答复；同一来源同时只询问一次，所有请求共用结果。
///
/// 询问在独立任务里进行：发起请求的一方断开不会取消询问，也不会让条目残留。
/// 用户同意时，在任务内写入允许列表，再移除条目。
pub async fn authorize(
    origin: &str,
    authorizer: Arc<dyn Authorizer>,
    allowlist: Arc<Allowlist>,
    pending: Arc<PendingAuths>,
    timeout: Duration,
) -> AuthOutcome {
    let shared = {
        let mut map = pending.lock();
        if let Some(existing) = map.get(origin) {
            existing.clone()
        } else {
            let origin_owned = origin.to_string();
            let pending_for_task = pending.clone();
            let task = tokio::spawn(async move {
                // 任务要等我们插入条目并释放锁之后才能移除它，所以不会先删后插。
                let _guard = RemoveOnDrop {
                    pending: pending_for_task,
                    origin: origin_owned.clone(),
                };
                match tokio::time::timeout(timeout, authorizer.ask(&origin_owned)).await {
                    Ok(true) => {
                        allowlist.insert(&origin_owned);
                        AuthOutcome::Approved
                    }
                    Ok(false) => AuthOutcome::Denied,
                    Err(_) => AuthOutcome::TimedOut,
                }
            });
            let shared = async move { task.await.unwrap_or(AuthOutcome::Failed) }
                .boxed()
                .shared();
            map.insert(origin.to_string(), shared.clone());
            shared
        }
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
