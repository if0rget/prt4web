//! 读取 PDF 的页数和第一页的纸张尺寸（mm）。

use lopdf::{Document, Object};

const MM_PER_PT: f32 = 25.4 / 72.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfInfo {
    pub pages: usize,
    /// 第一页 MediaBox 的宽，mm。
    pub width_mm: f32,
    /// 第一页 MediaBox 的高，mm。
    pub height_mm: f32,
}

impl std::fmt::Display for PdfInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "pages={} size_mm={:.1}x{:.1}",
            self.pages, self.width_mm, self.height_mm
        )
    }
}

fn inspect(doc: &Document) -> Result<PdfInfo, String> {
    let pages = doc.get_pages();
    let first = *pages.values().next().ok_or("PDF 没有页面")?;
    let page = doc.get_dictionary(first).map_err(|e| e.to_string())?;
    let mb = page
        .get(b"MediaBox")
        .and_then(Object::as_array)
        .map_err(|_| "第一页没有 MediaBox".to_string())?;
    let n = |i: usize| {
        mb.get(i)
            .and_then(|o| o.as_float().ok())
            .ok_or_else(|| "MediaBox 格式不正确".to_string())
    };
    Ok(PdfInfo {
        pages: pages.len(),
        width_mm: (n(2)? - n(0)?) * MM_PER_PT,
        height_mm: (n(3)? - n(1)?) * MM_PER_PT,
    })
}

pub fn inspect_file(path: &str) -> Result<PdfInfo, String> {
    let doc = Document::load(path).map_err(|e| format!("无法读取 {path}：{e}"))?;
    inspect(&doc)
}

pub fn inspect_bytes(bytes: &[u8]) -> Result<PdfInfo, String> {
    let doc = Document::load_mem(bytes).map_err(|e| format!("无法解析 PDF：{e}"))?;
    inspect(&doc)
}
