//! 前端窗口调用的命令。
//!
//! 除了 capabilities 只把命令授予对应窗口外，这里再按调用方窗口的标签校验一次：
//! 授权窗口只能读取和答复自己那一次询问，其余命令只有设置窗口能调用。

use crate::authorizer::{window_label, PendingAuthorizations};
use crate::SETTINGS_LABEL;
use prt_server::Allowlist;
use std::sync::Arc;
use tauri::{State, WebviewWindow};
use tauri_plugin_autostart::ManagerExt;

/// 本地服务实际监听的端口。
pub struct ServerPort(pub u16);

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
