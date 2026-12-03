//! 文本排版（SkParagraph，启用系统字体回退）。

use crate::RenderError;
use prt_core::{Align, PT_PER_MM};
use skia_safe::{
    textlayout::{FontCollection, ParagraphBuilder, ParagraphStyle, TextAlign, TextStyle},
    Canvas, Color, FontMgr, FontStyle, Point, Rect,
};

fn style(bold: bool) -> FontStyle {
    if bold {
        FontStyle::bold()
    } else {
        FontStyle::normal()
    }
}

/// 一次渲染共用的字体集合（启用系统字体按字符回退）。
///
/// 每个字体管理器给出各自的字体对象，PDF 后端会把它们当成不同字体分别嵌入，
/// 所以一次渲染只能创建一个，供所有文字项共用。
pub fn font_collection() -> FontCollection {
    let mut fc = FontCollection::new();
    fc.set_default_font_manager(FontMgr::new(), None);
    fc.enable_font_fallback();
    fc
}

pub struct TextBox<'a> {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub text: &'a str,
    pub font_family: &'a str,
    /// 字号，pt。
    pub font_size_pt: f32,
    pub bold: bool,
    pub align: Align,
    pub color: Color,
}

/// 画布单位是 mm。文本在 width 内自动换行，超出 height 的部分裁掉。
pub fn draw_text(canvas: &Canvas, fonts: &FontCollection, b: &TextBox) -> Result<(), RenderError> {
    let mut ts = TextStyle::new();
    ts.set_color(b.color);
    ts.set_font_size(b.font_size_pt / PT_PER_MM);
    ts.set_font_style(style(b.bold));
    if !b.font_family.is_empty() {
        ts.set_font_families(&[b.font_family]);
    }
    let mut ps = ParagraphStyle::new();
    ps.set_text_style(&ts);
    ps.set_text_align(match b.align {
        Align::Left => TextAlign::Left,
        Align::Center => TextAlign::Center,
        Align::Right => TextAlign::Right,
    });
    let mut builder = ParagraphBuilder::new(&ps, fonts.clone());
    builder.add_text(b.text);
    let mut paragraph = builder.build();
    paragraph.layout(b.width);

    canvas.save();
    canvas.clip_rect(Rect::from_xywh(b.x, b.y, b.width, b.height), None, true);
    paragraph.paint(canvas, Point::new(b.x, b.y));
    canvas.restore();
    Ok(())
}
