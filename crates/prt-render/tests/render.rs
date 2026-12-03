use prt_core::*;
use prt_render::*;

fn tpl(items: &str) -> Template {
    serde_json::from_str(&format!(
        r#"{{"version":1,"page":{{"width":100,"height":150}},"items":[{items}]}}"#
    ))
    .unwrap()
}

/// 取 (x_mm, y_mm) 处的像素，返回 RGBA。scale = 8 px/mm。
fn px(png: &[u8], x_mm: f32, y_mm: f32) -> [u8; 4] {
    let img = image::load_from_memory(png).unwrap().to_rgba8();
    img.get_pixel((x_mm * 8.0) as u32, (y_mm * 8.0) as u32).0
}
fn dark(p: [u8; 4]) -> bool {
    p[0] < 80 && p[1] < 80 && p[2] < 80
}
fn white(p: [u8; 4]) -> bool {
    p[0] > 240 && p[1] > 240 && p[2] > 240
}
/// 在 y 范围 [y0,y1) mm、整个页宽内是否存在深色像素。
fn any_dark(png: &[u8], y0: f32, y1: f32) -> bool {
    let img = image::load_from_memory(png).unwrap().to_rgba8();
    let (a, b) = ((y0 * 8.0) as u32, (y1 * 8.0) as u32);
    (a..b.min(img.height())).any(|y| (0..img.width()).any(|x| !white(img.get_pixel(x, y).0)))
}

fn media_box(pdf: &[u8]) -> (f32, f32) {
    let doc = lopdf::Document::load_mem(pdf).unwrap();
    let id = *doc.get_pages().values().next().unwrap();
    let page = doc.get_dictionary(id).unwrap();
    let mb = page.get(b"MediaBox").unwrap().as_array().unwrap();
    let n = |i: usize| mb[i].as_float().unwrap();
    (n(2) - n(0), n(3) - n(1))
}

#[test]
fn pdf_page_size_matches_template() {
    let pdf = render_pdf(&tpl("")).unwrap();
    assert!(pdf.starts_with(b"%PDF"));
    let doc = lopdf::Document::load_mem(&pdf).unwrap();
    assert_eq!(doc.get_pages().len(), 1);
    let (w, h) = media_box(&pdf);
    assert!((w - 283.46).abs() < 0.1, "w={w}");
    assert!((h - 425.20).abs() < 0.1, "h={h}");
}

#[test]
fn landscape_page_is_swapped() {
    let mut t = tpl("");
    t.page.orientation = Orientation::Landscape;
    let (w, h) = media_box(&render_pdf(&t).unwrap());
    assert!((w - 425.20).abs() < 0.1, "w={w}");
    assert!((h - 283.46).abs() < 0.1, "h={h}");
}

#[test]
fn filled_rect_lands_at_exact_position() {
    let png = render_png(
        &tpl(r##"{"type":"rect","x":10,"y":10,"width":20,"height":10,"color":"#000","fill":"#000"}"##),
        8.0,
    )
    .unwrap();
    assert!(dark(px(&png, 20.0, 15.0)));
    assert!(white(px(&png, 9.0, 15.0)));
    assert!(white(px(&png, 31.0, 15.0)));
    assert!(white(px(&png, 20.0, 9.0)));
    assert!(white(px(&png, 20.0, 21.0)));
}

#[test]
fn line_is_drawn() {
    let png = render_png(
        &tpl(r##"{"type":"line","x1":10,"y1":50,"x2":90,"y2":50,"strokeWidth":1,"color":"#000"}"##),
        8.0,
    )
    .unwrap();
    assert!(dark(px(&png, 50.0, 50.0)));
    assert!(white(px(&png, 50.0, 48.0)));
}

#[test]
fn text_is_drawn_inside_its_box_only() {
    let png = render_png(
        &tpl(r#"{"type":"text","x":10,"y":10,"width":40,"height":10,"text":"中文Abc","fontSize":20}"#),
        8.0,
    )
    .unwrap();
    assert!(any_dark(&png, 10.0, 20.0));
    assert!(!any_dark(&png, 25.0, 140.0));
}

#[test]
fn long_text_wraps_and_is_clipped_to_box() {
    let text = "测".repeat(200);
    let png = render_png(
        &tpl(&format!(
            r#"{{"type":"text","x":10,"y":10,"width":20,"height":20,"text":"{text}","fontSize":12}}"#
        )),
        8.0,
    )
    .unwrap();
    assert!(any_dark(&png, 20.0, 30.0), "下半部应有文字（已换行）");
    assert!(!any_dark(&png, 31.0, 150.0), "超出框的部分应被裁掉");
}

#[test]
fn unknown_font_falls_back_and_has_cjk_glyph() {
    let tf = resolve_typeface("NoSuchFont-xyz", false, '中').expect("应回退到系统字体");
    assert_ne!(tf.unichar_to_glyph('中' as i32), 0);
}

fn black_png_2x1_data_url() -> String {
    use base64::Engine;
    let img = image::RgbaImage::from_pixel(2, 1, image::Rgba([0, 0, 0, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(buf.into_inner())
    )
}

#[test]
fn image_is_centered_and_keeps_aspect() {
    // 2:1 图放进 20x20 框 (10,10)：实际 20x10，垂直居中 → y 15..25
    let png = render_png(
        &tpl(&format!(
            r#"{{"type":"image","x":10,"y":10,"width":20,"height":20,"src":"{}"}}"#,
            black_png_2x1_data_url()
        )),
        8.0,
    )
    .unwrap();
    assert!(dark(px(&png, 20.0, 20.0)));
    assert!(white(px(&png, 20.0, 12.0)), "框顶部 y+2 处应为白色");
    assert!(white(px(&png, 20.0, 28.0)));
}

#[test]
fn broken_image_is_an_error_not_a_panic() {
    let t = tpl(r#"{"type":"image","x":0,"y":0,"width":10,"height":10,"src":"data:image/png;base64,AAAA"}"#);
    assert!(matches!(render_pdf(&t), Err(RenderError::Image(_))));
}
