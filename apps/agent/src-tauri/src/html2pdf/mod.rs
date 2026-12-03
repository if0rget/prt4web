//! 用内置浏览器把 HTML 渲染成 PDF。各平台的实现放在 `#[cfg]` 之后的子模块里；
//! 目前所有平台都还是占位实现。

use async_trait::async_trait;
use prt_core::HtmlPage;
use tauri::AppHandle;

mod unsupported;
use unsupported as platform;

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
