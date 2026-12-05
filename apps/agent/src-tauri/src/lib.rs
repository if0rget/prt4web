//! prt4web 托盘程序：托管本地打印服务，负责向用户询问授权和提供设置页。

pub mod authorizer;
pub mod commands;
pub mod html2pdf;
pub mod paths;
pub mod tls_store;

/// 构建脚本的 TAURI_CONFIG 补丁，在这里编译只为跑它的单元测试。
#[cfg(test)]
#[path = "../build_config.rs"]
mod build_config;

use authorizer::{DialogAuthorizer, PendingAuthorizations};
use commands::{HttpsService, ServerPort};
use html2pdf::WebviewHtmlRenderer;
use prt_server::{serve_with_state, Allowlist, AppState, ServerDeps, PORTS};
use std::path::Path;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

/// 设置窗口的标签。
pub const SETTINGS_LABEL: &str = "settings";

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        // 必须最先注册：第二次启动时直接把设置窗口交给已在运行的实例。
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            open_settings(app)
        }));
    html2pdf::init(builder)
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            commands::authorization_origin,
            commands::resolve_authorization,
            commands::list_origins,
            commands::revoke_origin,
            commands::server_port,
            commands::autostart_enabled,
            commands::set_autostart,
            commands::import_certificate,
            commands::certificate_info,
            commands::remove_certificate,
            commands::tls_port,
        ])
        .setup(|app| setup(app.handle()))
        .build(tauri::generate_context!())
        .expect("启动 prt4web 失败")
        .run(|_app, event| {
            // 关闭所有窗口不退出；只有托盘菜单的“退出”（带退出码）才真正退出。
            if let RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                api.prevent_exit();
            }
        });
}

/// 解析并创建数据目录（只在启动时做一次）。
fn resolve_dirs(app: &AppHandle) -> Result<paths::Dirs, String> {
    let system = {
        let p = app.path();
        let err = |e: tauri::Error| format!("找不到系统目录：{e}");
        paths::Dirs {
            config: p.app_config_dir().map_err(err)?,
            cache: p.app_cache_dir().map_err(err)?,
            data: p.app_local_data_dir().map_err(err)?,
        }
    };
    let home = std::env::var_os(paths::HOME_ENV);
    let overridden = home.is_some();
    let dirs = paths::resolve(home.as_deref(), system)?;
    if overridden {
        paths::create_all(&dirs)?;
    }
    Ok(dirs)
}

/// 弹出错误对话框，用户确认后以非零退出码退出。
fn fail_startup(app: &AppHandle, message: String) {
    eprintln!("{message}");
    let exit_app = app.clone();
    app.dialog()
        .message(message)
        .title("prt4web")
        .kind(MessageDialogKind::Error)
        .show(move |_| exit_app.exit(1));
}

fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let dirs = match resolve_dirs(app) {
        Ok(dirs) => dirs,
        Err(e) => {
            fail_startup(app, format!("prt4web 无法确定数据目录：\n\n{e}"));
            return Ok(());
        }
    };
    let config_dir = dirs.config.clone();
    app.manage(dirs);
    let allowlist = Arc::new(Allowlist::load(config_dir.join("allowed-origins.json")));
    let pending = Arc::new(PendingAuthorizations::default());
    let deps = ServerDeps {
        backend: Arc::from(prt_print::default_backend()),
        authorizer: Arc::new(DialogAuthorizer::new(app.clone(), pending.clone())),
        html: Arc::new(WebviewHtmlRenderer::new(app.clone())),
        allowlist: allowlist.clone(),
    };
    app.manage(pending);
    app.manage(allowlist);

    // HTTP 和 HTTPS 共用一份状态：令牌、授权询问、任务和状态推送互通。
    let state = AppState::new(deps);
    match tauri::async_runtime::block_on(serve_with_state(state.clone(), &PORTS)) {
        Ok((port, _task)) => {
            eprintln!("本地服务已启动：http://127.0.0.1:{port}");
            app.manage(ServerPort(port));
        }
        Err(e) => {
            eprintln!("本地服务启动失败：{e}");
            let ports = PORTS.map(|p| p.to_string()).join("、");
            let exit_app = app.clone();
            app.dialog()
                .message(format!(
                    "端口 {ports} 都无法使用，prt4web 无法启动本地打印服务。\n\n{e}"
                ))
                .title("prt4web")
                .kind(MessageDialogKind::Error)
                .show(move |_| exit_app.exit(1));
            return Ok(());
        }
    }

    let https = Arc::new(HttpsService::new(config_dir.join("tls"), state));
    tauri::async_runtime::block_on(https.start_saved());
    app.manage(https);

    enable_autostart_on_first_run(app, &config_dir);

    // 部分 Linux 桌面（例如 WSL）没有托盘宿主，加载 appindicator 失败时相关库会 panic；
    // 托盘不可用时服务照常运行，设置窗口可以通过再次启动程序打开。
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| create_tray(app))) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => eprintln!("警告：无法创建托盘图标：{e}；再次启动程序可打开设置窗口"),
        Err(_) => eprintln!("警告：无法创建托盘图标；再次启动程序可打开设置窗口"),
    }
    Ok(())
}

/// 首次运行时开启开机自启（之后尊重用户在设置页里的选择）。
/// 调试版不开启，以免把开发用的可执行文件登记为自启动项。
fn enable_autostart_on_first_run(app: &AppHandle, config_dir: &Path) {
    if cfg!(debug_assertions) {
        return;
    }
    let marker = config_dir.join("autostart-initialized");
    if marker.exists() {
        return;
    }
    if let Err(e) = app.autolaunch().enable() {
        eprintln!("开启开机自启失败：{e}");
        return;
    }
    let written = std::fs::create_dir_all(config_dir).and_then(|_| std::fs::write(&marker, b""));
    if let Err(e) = written {
        eprintln!("记录开机自启状态失败（{}）：{e}", marker.display());
    }
}

fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let settings = MenuItem::with_id(app, "settings", "设置", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&settings, &quit])?;
    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("prt4web")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "settings" => open_settings(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                open_settings(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// 打开设置窗口；已经打开时把它带到前台。
pub fn open_settings(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(SETTINGS_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }
    let built = WebviewWindowBuilder::new(
        app,
        SETTINGS_LABEL,
        WebviewUrl::App("index.html#/settings".into()),
    )
    .title("prt4web 设置")
    .inner_size(520.0, 620.0)
    .center()
    .build();
    if let Err(e) = built {
        eprintln!("打开设置窗口失败：{e}");
    }
}
