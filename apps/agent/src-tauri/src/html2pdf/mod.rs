//! 用内置浏览器把 HTML 渲染成 PDF。各平台的实现放在 `#[cfg]` 之后的子模块里；
//! Linux 用 WebKitGTK，Windows 用 WebView2，其他平台是占位实现。

use async_trait::async_trait;
use prt_core::HtmlPage;
use tauri::{AppHandle, Builder, Wry};

#[cfg(any(target_os = "linux", windows))]
mod common;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use self::windows as platform;

#[cfg(not(any(target_os = "linux", windows)))]
mod unsupported;
#[cfg(not(any(target_os = "linux", windows)))]
use unsupported as platform;

/// 在 Tauri 构建器上登记渲染需要的协议和状态（没有实现的平台什么也不做）。
pub fn init(builder: Builder<Wry>) -> Builder<Wry> {
    platform::init(builder)
}

/// 基于内置浏览器的 HTML 渲染器。
pub struct WebviewHtmlRenderer {
    app: AppHandle,
}

impl WebviewHtmlRenderer {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

#[async_trait]
impl prt_server::HtmlRenderer for WebviewHtmlRenderer {
    async fn html_to_pdf(&self, html: &str, page: &HtmlPage) -> Result<Vec<u8>, String> {
        platform::html_to_pdf(&self.app, html, page).await
    }
}
