//! 绘制模板。画布单位是 mm；调用方负责设置缩放。

use crate::{image, text, RenderError};
use prt_core::{parse_color, Item, Template};
use skia_safe::{
    textlayout::FontCollection,
    Canvas, Color, FilterMode, MipmapMode, Paint, PaintStyle, Rect, SamplingOptions,
};

fn color(s: &str) -> Color {
    let [r, g, b, a] = parse_color(s).unwrap_or([0, 0, 0, 255]);
    Color::from_argb(a, r, g, b)
}

fn paint(c: Color, style: PaintStyle, stroke_width: f32) -> Paint {
    let mut p = Paint::default();
    p.set_anti_alias(true);
    p.set_color(c);
    p.set_style(style);
    p.set_stroke_width(stroke_width);
    p
}

pub fn draw_template(canvas: &Canvas, t: &Template) -> Result<(), RenderError> {
    let fonts = text::font_collection();
    for item in &t.items {
        draw_item(canvas, &fonts, item)?;
    }
    Ok(())
}

fn draw_item(canvas: &Canvas, fonts: &FontCollection, item: &Item) -> Result<(), RenderError> {
    match item {
        Item::Text { x, y, width, height, text, font_family, font_size, bold, align, color: c } => {
            text::draw_text(
                canvas,
                fonts,
                &text::TextBox {
                    x: *x,
                    y: *y,
                    width: *width,
                    height: *height,
                    text,
                    font_family,
                    font_size_pt: *font_size,
                    bold: *bold,
                    align: *align,
                    color: color(c),
                },
            )?;
        }
        Item::Image { x, y, width, height, src } => {
            let img = image::decode_data_url(src)?;
            let (iw, ih) = (img.width() as f32, img.height() as f32);
            let scale = (width / iw).min(height / ih);
            let (w, h) = (iw * scale, ih * scale);
            let dst = Rect::from_xywh(x + (width - w) / 2.0, y + (height - h) / 2.0, w, h);
            let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::None);
            canvas.draw_image_rect_with_sampling_options(
                &img,
                None,
                dst,
                sampling,
                &Paint::default(),
            );
        }
        Item::Barcode { x, y, width, height, format, value } => {
            crate::barcode::draw(canvas, *format, value, (*x, *y, *width, *height))?;
        }
        Item::Line { x1, y1, x2, y2, stroke_width, color: c } => {
            canvas.draw_line(
                (*x1, *y1),
                (*x2, *y2),
                &paint(color(c), PaintStyle::Stroke, *stroke_width),
            );
        }
        Item::Rect { x, y, width, height, stroke_width, color: c, fill } => {
            let r = Rect::from_xywh(*x, *y, *width, *height);
            if let Some(f) = fill {
                canvas.draw_rect(r, &paint(color(f), PaintStyle::Fill, 0.0));
            }
            // 线宽 0 在 Skia 里是一像素的细线，这里表示不描边。
            if *stroke_width > 0.0 {
                canvas.draw_rect(r, &paint(color(c), PaintStyle::Stroke, *stroke_width));
            }
        }
    }
    Ok(())
}
