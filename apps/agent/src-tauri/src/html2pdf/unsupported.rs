//! 尚未实现 HTML 渲染的平台。

use prt_core::HtmlPage;
use tauri::{AppHandle, Builder, Wry};

pub fn init(builder: Builder<Wry>) -> Builder<Wry> {
    builder
}

pub async fn html_to_pdf(
    _app: &AppHandle,
    _html: &str,
    _page: &HtmlPage,
) -> Result<Vec<u8>, String> {
    Err("当前平台暂不支持 HTML 打印".to_string())
}
