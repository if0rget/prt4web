//! 字体解析与文本排版（SkParagraph，启用系统字体回退）。

use crate::RenderError;
use prt_core::{Align, PT_PER_MM};
use skia_safe::{
    textlayout::{FontCollection, ParagraphBuilder, ParagraphStyle, TextAlign, TextStyle},
    Canvas, Color, FontMgr, FontStyle, Point, Rect, Typeface,
};

fn style(bold: bool) -> FontStyle {
    if bold {
        FontStyle::bold()
    } else {
        FontStyle::normal()
    }
}

/// 按字体名找字体；找不到，或该字体没有字符 ch 的字形，就让系统字体管理器按字符回退。
pub fn resolve_typeface(family: &str, bold: bool, ch: char) -> Option<Typeface> {
    let mgr = FontMgr::new();
    let st = style(bold);
    if !family.is_empty() {
        if let Some(tf) = mgr.match_family_style(family, st) {
            if tf.unichar_to_glyph(ch as i32) != 0 {
                return Some(tf);
            }
        }
    }
    mgr.match_family_style_character(family, st, &["zh", "en"], ch as i32)
}

fn font_collection() -> FontCollection {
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
pub fn draw_text(canvas: &Canvas, b: &TextBox) -> Result<(), RenderError> {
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
    let mut builder = ParagraphBuilder::new(&ps, font_collection());
    builder.add_text(b.text);
    let mut paragraph = builder.build();
    paragraph.layout(b.width);

    canvas.save();
    canvas.clip_rect(Rect::from_xywh(b.x, b.y, b.width, b.height), None, true);
    paragraph.paint(canvas, Point::new(b.x, b.y));
    canvas.restore();
    Ok(())
}
