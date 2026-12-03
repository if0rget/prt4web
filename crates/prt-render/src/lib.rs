//! 模板渲染：同一份绘制代码既出 PDF（打印）也出 PNG（预览/测试），保证所见即所得。

mod barcode;
mod draw;
mod image;
mod text;

use prt_core::{Template, PT_PER_MM};
use skia_safe::{pdf, surfaces, Color, EncodedImageFormat};

pub use barcode::{encode, Modules};
pub use image::MAX_IMAGE_PIXELS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    Font(String),
    Image(String),
    Barcode(String),
    Backend(String),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderError::Font(m) => write!(f, "字体错误：{m}"),
            RenderError::Image(m) => write!(f, "图片错误：{m}"),
            RenderError::Barcode(m) => write!(f, "条码错误：{m}"),
            RenderError::Backend(m) => write!(f, "渲染后端错误：{m}"),
        }
    }
}

impl std::error::Error for RenderError {}

/// 把模板渲染成单页 PDF。页面尺寸以 pt 计，内容以 mm 绘制（canvas 缩放 PT_PER_MM）。
/// PDF 不填白色背景。
pub fn render_pdf(t: &Template) -> Result<Vec<u8>, RenderError> {
    let (w_mm, h_mm) = t.page.size_mm();
    let mut buf: Vec<u8> = Vec::new();
    {
        let doc = pdf::new_document(&mut buf, None);
        let mut page = doc.begin_page((w_mm * PT_PER_MM, h_mm * PT_PER_MM), None);
        let canvas = page.canvas();
        canvas.scale((PT_PER_MM, PT_PER_MM));
        draw::draw_template(canvas, t)?;
        page.end_page().close();
    }
    if buf.is_empty() {
        return Err(RenderError::Backend("PDF 输出为空".into()));
    }
    fix_media_box(&buf, w_mm * PT_PER_MM, h_mm * PT_PER_MM)
}

/// Skia 把 PDF 页面尺寸四舍五入到整数 pt（283.46 变成 283），纸张尺寸会差最多 0.5pt。
/// 内容以取整后的页高为基准翻转坐标，所以 MediaBox 保持顶边在取整高度处不动，
/// 只把宽度和下边界改成精确值，内容位置不变。
fn fix_media_box(pdf: &[u8], w_pt: f32, h_pt: f32) -> Result<Vec<u8>, RenderError> {
    use lopdf::{Document, Object};
    let backend = |e: lopdf::Error| RenderError::Backend(format!("修正 MediaBox 失败：{e}"));
    let mut doc = Document::load_mem(pdf).map_err(backend)?;
    let top = h_pt.round();
    let media_box = vec![
        Object::Real(0.0),
        Object::Real(top - h_pt),
        Object::Real(w_pt),
        Object::Real(top),
    ];
    for id in doc.get_pages().into_values() {
        let page = doc.get_dictionary_mut(id).map_err(backend)?;
        page.set("MediaBox", Object::Array(media_box.clone()));
    }
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|e| RenderError::Backend(format!("保存 PDF 失败：{e}")))?;
    Ok(out)
}

/// 光栅化成 PNG 编码的字节（白底），给测试和将来的缩略图用。
pub fn render_png(t: &Template, px_per_mm: f32) -> Result<Vec<u8>, RenderError> {
    let (w_mm, h_mm) = t.page.size_mm();
    let size = ((w_mm * px_per_mm).ceil() as i32, (h_mm * px_per_mm).ceil() as i32);
    let mut surface = surfaces::raster_n32_premul(size)
        .ok_or_else(|| RenderError::Backend(format!("无法创建 {}x{} 的画布", size.0, size.1)))?;
    let canvas = surface.canvas();
    canvas.clear(Color::WHITE);
    canvas.scale((px_per_mm, px_per_mm));
    draw::draw_template(canvas, t)?;
    let data = surface
        .image_snapshot()
        .encode(None, EncodedImageFormat::PNG, None)
        .ok_or_else(|| RenderError::Backend("PNG 编码失败".into()))?;
    Ok(data.as_bytes().to_vec())
}
