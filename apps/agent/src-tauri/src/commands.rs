//! 前端窗口调用的命令。
//!
//! 除了 capabilities 只把命令授予对应窗口外，这里再按调用方窗口的标签校验一次：
//! 授权窗口只能读取和答复自己那一次询问，其余命令只有设置窗口能调用。

use crate::authorizer::{window_label, PendingAuthorizations};
use crate::{tls_store, SETTINGS_LABEL};
use prt_server::{serve_tls, Allowlist, AppState, CertInfo, TlsHandle, TlsIdentity, TLS_PORTS};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{State, WebviewWindow};
use tauri_plugin_autostart::ManagerExt;
use tokio::sync::Mutex;

/// 本地服务实际监听的端口。
pub struct ServerPort(pub u16);

/// HTTPS 监听的生命周期：启动时有证书就启动，导入后（重新）启动，移除后停止。
/// 与 HTTP 监听共用同一个 [`AppState`]。HTTPS 启动失败只记日志，不影响 HTTP。
///
/// 所有操作都持有同一把锁，导入、移除和查询不会交错。
pub struct HttpsService {
    dir: PathBuf,
    state: AppState,
    listener: Mutex<Option<TlsHandle>>,
}

impl HttpsService {
    /// `dir` 是存放证书的目录（`<配置目录>/tls`）。
    pub fn new(dir: PathBuf, state: AppState) -> Self {
        Self {
            dir,
            state,
            listener: Mutex::new(None),
        }
    }

    /// 程序启动时调用：已保存的证书可用就启动 HTTPS 监听。
    pub async fn start_saved(&self) {
        let mut listener = self.listener.lock().await;
        match tls_store::load(&self.dir) {
            Ok(Some((id, info))) => {
                if info.expired {
                    eprintln!("警告：已导入的 HTTPS 证书已于 {} 过期", info.not_after);
                }
                self.restart(&mut listener, id).await;
            }
            Ok(None) => {}
            Err(e) => eprintln!("已保存的 HTTPS 证书不可用，未启动 HTTPS 服务：{e}"),
        }
    }

    /// 导入证书并（重新）启动 HTTPS 监听。导入失败时原有的证书和监听保持不变。
    /// 证书已保存但监听启动失败（例如端口都被占用）时仍返回 Ok，此时 [`Self::port`] 为 None。
    pub async fn import(&self, cert_path: &Path, key_path: &Path) -> Result<CertInfo, String> {
        let mut listener = self.listener.lock().await;
        let info = tls_store::import(&self.dir, cert_path, key_path)?;
        match tls_store::load(&self.dir)? {
            Some((id, _)) => self.restart(&mut listener, id).await,
            None => return Err("保存证书失败：证书文件不见了".to_string()),
        }
        Ok(info)
    }

    /// 已导入证书的摘要；没有证书或证书损坏时为 None。
    pub async fn info(&self) -> Option<CertInfo> {
        let _listener = self.listener.lock().await;
        match tls_store::load(&self.dir) {
            Ok(found) => found.map(|(_, info)| info),
            Err(e) => {
                eprintln!("已保存的 HTTPS 证书不可用：{e}");
                None
            }
        }
    }

    /// 停止 HTTPS 监听并删除证书和私钥。
    pub async fn remove(&self) -> Result<(), String> {
        let mut listener = self.listener.lock().await;
        if let Some(handle) = listener.take() {
            handle.shutdown().await;
            eprintln!("HTTPS 服务已停止");
        }
        tls_store::remove(&self.dir).map_err(|e| format!("删除证书失败：{e}"))
    }

    /// HTTPS 监听实际使用的端口；未在监听时为 None。
    pub async fn port(&self) -> Option<u16> {
        self.listener.lock().await.as_ref().map(TlsHandle::port)
    }

    async fn restart(&self, slot: &mut Option<TlsHandle>, id: TlsIdentity) {
        if let Some(old) = slot.take() {
            old.shutdown().await;
        }
        match serve_tls(self.state.clone(), id, &TLS_PORTS).await {
            Ok(handle) => {
                eprintln!("HTTPS 服务已启动：端口 {}", handle.port());
                *slot = Some(handle);
            }
            Err(e) => eprintln!("HTTPS 服务启动失败（HTTP 服务不受影响）：{e}"),
        }
    }
}

const FORBIDDEN: &str = "无权调用";

fn require_authorize_window(window: &WebviewWindow, id: &str) -> Result<(), String> {
    if window.label() == window_label(id) {
        Ok(())
    } else {
        Err(FORBIDDEN.to_string())
    }
}

fn require_settings_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == SETTINGS_LABEL {
        Ok(())
    } else {
        Err(FORBIDDEN.to_string())
    }
}

/// 授权询问的来源；询问已结束时为 None。
#[tauri::command]
pub fn authorization_origin(
    window: WebviewWindow,
    pending: State<'_, Arc<PendingAuthorizations>>,
    id: String,
) -> Result<Option<String>, String> {
    require_authorize_window(&window, &id)?;
    Ok(pending.origin_of(&id))
}

/// 答复授权询问。窗口随询问结束由授权方关闭。
///
/// 窗口出现不足 [`crate::authorizer::MIN_ALLOW_AGE`] 时“允许”会被拒绝，询问继续等待。
#[tauri::command]
pub fn resolve_authorization(
    window: WebviewWindow,
    pending: State<'_, Arc<PendingAuthorizations>>,
    id: String,
    allow: bool,
) -> Result<(), String> {
    require_authorize_window(&window, &id)?;
    if pending.resolve(&id, allow) {
        Ok(())
    } else if allow && pending.origin_of(&id).is_some() {
        Err("请稍候再点“允许”".to_string())
    } else {
        Err("该授权请求已失效".to_string())
    }
}

#[tauri::command]
pub fn list_origins(
    window: WebviewWindow,
    allowlist: State<'_, Arc<Allowlist>>,
) -> Result<Vec<String>, String> {
    require_settings_window(&window)?;
    Ok(allowlist.list())
}

#[tauri::command]
pub fn revoke_origin(
    window: WebviewWindow,
    allowlist: State<'_, Arc<Allowlist>>,
    origin: String,
) -> Result<(), String> {
    require_settings_window(&window)?;
    allowlist.remove(&origin);
    Ok(())
}

#[tauri::command]
pub fn server_port(window: WebviewWindow, port: State<'_, ServerPort>) -> Result<u16, String> {
    require_settings_window(&window)?;
    Ok(port.0)
}

#[tauri::command]
pub fn autostart_enabled(window: WebviewWindow) -> Result<bool, String> {
    require_settings_window(&window)?;
    window.autolaunch().is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn set_autostart(window: WebviewWindow, enabled: bool) -> Result<(), String> {
    require_settings_window(&window)?;
    let autolaunch = window.autolaunch();
    let result = if enabled {
        autolaunch.enable()
    } else {
        autolaunch.disable()
    };
    result.map_err(|e| e.to_string())
}

/// 导入 HTTPS 证书。两个路径由用户在文件对话框里选择。
#[tauri::command]
pub async fn import_certificate(
    window: WebviewWindow,
    https: State<'_, Arc<HttpsService>>,
    cert_path: String,
    key_path: String,
) -> Result<CertInfo, String> {
    require_settings_window(&window)?;
    https
        .import(Path::new(&cert_path), Path::new(&key_path))
        .await
}

#[tauri::command]
pub async fn certificate_info(
    window: WebviewWindow,
    https: State<'_, Arc<HttpsService>>,
) -> Result<Option<CertInfo>, String> {
    require_settings_window(&window)?;
    Ok(https.info().await)
}

#[tauri::command]
pub async fn remove_certificate(
    window: WebviewWindow,
    https: State<'_, Arc<HttpsService>>,
) -> Result<(), String> {
    require_settings_window(&window)?;
    https.remove().await
}

#[tauri::command]
pub async fn tls_port(
    window: WebviewWindow,
    https: State<'_, Arc<HttpsService>>,
) -> Result<Option<u16>, String> {
    require_settings_window(&window)?;
    Ok(https.port().await)
}
