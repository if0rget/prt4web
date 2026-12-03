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

fn text_png(text: &str, family: &str) -> Vec<u8> {
    let item = serde_json::json!({
        "type": "text", "x": 10, "y": 10, "width": 80, "height": 20,
        "text": text, "fontFamily": family, "fontSize": 24
    });
    render_png(&tpl(&item.to_string()), 8.0).unwrap()
}

fn pixels(png: &[u8]) -> Vec<u8> {
    image::load_from_memory(png).unwrap().to_rgba8().into_raw()
}

#[test]
fn unknown_font_falls_back_to_real_cjk_glyphs() {
    // 字体名不存在：渲染路径必须按字符回退到含中文字形的系统字体，画出真实字形。
    let cjk = text_png("中文", "NoSuchFont-xyz");
    assert!(any_dark(&cjk, 10.0, 30.0), "应画出文字");
    // 没有字形时画出的是缺字符号（.notdef）：两个不同汉字会画成一样的图形。
    let notdef = text_png("\u{FFFF}\u{FFFF}", "NoSuchFont-xyz");
    assert_ne!(pixels(&cjk), pixels(&notdef), "画出的是缺字符号而不是汉字");
    let swapped = text_png("文中", "NoSuchFont-xyz");
    assert_ne!(pixels(&cjk), pixels(&swapped), "两个汉字的字形相同，说明没有真实字形");
}

fn cjk_items(n: usize) -> Template {
    let item = r#"{"type":"text","x":5,"y":5,"width":60,"height":8,"text":"收货人张三"}"#;
    tpl(&vec![item; n].join(","))
}

#[test]
fn many_text_items_share_one_embedded_font() {
    // 每个文字项各自创建字体管理器时，PDF 会为每一项嵌入一份字体子集，体积随项数线性增长。
    let one = render_pdf(&cjk_items(1)).unwrap().len();
    let many = render_pdf(&cjk_items(200)).unwrap().len();
    assert!(many < one * 3, "1 项 {one} 字节，200 项 {many} 字节");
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

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// 只有文件头的 PNG：声明 width×height 的灰度图，数据段只有几个字节。
fn png_header_only(width: u32, height: u32) -> String {
    use base64::Engine;
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend(data);
        out.extend(&body);
        out.extend(crc32(&body).to_be_bytes());
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(width.to_be_bytes());
    ihdr.extend(height.to_be_bytes());
    ihdr.extend([8, 0, 0, 0, 0]); // 8 位灰度，不隔行
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
    chunk(&mut png, b"IEND", &[]);
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    )
}

#[test]
fn huge_image_is_rejected_before_decoding() {
    // 10000x10000 解码后要 400 MB，按文件头里的尺寸直接拒绝。
    let t = tpl(&format!(
        r#"{{"type":"image","x":0,"y":0,"width":10,"height":10,"src":"{}"}}"#,
        png_header_only(10_000, 10_000)
    ));
    match render_pdf(&t).map(|pdf| pdf.len()) {
        Err(RenderError::Image(m)) => assert!(m.contains("像素"), "{m}"),
        other => panic!("应拒绝超大图片：{other:?}"),
    }
}

#[test]
fn image_pixel_limit_is_fifty_megapixels() {
    assert_eq!(MAX_IMAGE_PIXELS, 50_000_000);
    let under = tpl(&format!(
        r#"{{"type":"image","x":0,"y":0,"width":10,"height":10,"src":"{}"}}"#,
        png_header_only(50_000, 1_000)
    ));
    let over = tpl(&format!(
        r#"{{"type":"image","x":0,"y":0,"width":10,"height":10,"src":"{}"}}"#,
        png_header_only(50_001, 1_000)
    ));
    // 刚好 5000 万像素不因尺寸被拒（数据段是空的，解码失败与否都不是尺寸错误）。
    if let Err(RenderError::Image(m)) = render_pdf(&under) {
        assert!(!m.contains("像素"), "{m}");
    }
    let over = render_pdf(&over).map(|pdf| pdf.len());
    assert!(matches!(&over, Err(RenderError::Image(m)) if m.contains("像素")), "{over:?}");
}

#[test]
fn rect_with_zero_stroke_width_has_no_outline() {
    // Skia 把线宽 0 画成一像素的细线；线宽 0 应当不描边。
    let png = render_png(
        &tpl(r##"{"type":"rect","x":10,"y":10,"width":20,"height":10,"strokeWidth":0,"color":"#ff0000","fill":"#0000ff"}"##),
        8.0,
    )
    .unwrap();
    let img = image::load_from_memory(&png).unwrap().to_rgba8();
    let reddish = |p: [u8; 4]| p[0] > 100 && p[0] > p[2];
    for x in (9 * 8)..(31 * 8) {
        for y in [10 * 8 - 1, 10 * 8, 20 * 8 - 1, 20 * 8] {
            let p = img.get_pixel(x, y).0;
            assert!(!reddish(p), "({x},{y}) 处有描边颜色 {p:?}");
        }
    }
    for y in (9 * 8)..(21 * 8) {
        for x in [10 * 8 - 1, 10 * 8, 30 * 8 - 1, 30 * 8] {
            let p = img.get_pixel(x, y).0;
            assert!(!reddish(p), "({x},{y}) 处有描边颜色 {p:?}");
        }
    }
}

type Mat = [f32; 6];
/// PDF 行向量约定：先应用 m，再应用 ctm。
fn mat_mul(m: Mat, ctm: Mat) -> Mat {
    [
        m[0] * ctm[0] + m[1] * ctm[2],
        m[0] * ctm[1] + m[1] * ctm[3],
        m[2] * ctm[0] + m[3] * ctm[2],
        m[2] * ctm[1] + m[3] * ctm[3],
        m[4] * ctm[0] + m[5] * ctm[2] + ctm[4],
        m[4] * ctm[1] + m[5] * ctm[3] + ctm[5],
    ]
}

/// 解析 PDF 内容流，返回第一个 `re` 矩形的左上角和右下角，
/// 以页面（最终 MediaBox）左上角为原点、向下为正、单位 pt。
fn first_rect_in_page_pt(pdf: &[u8]) -> ((f32, f32), (f32, f32)) {
    let doc = lopdf::Document::load_mem(pdf).unwrap();
    let id = *doc.get_pages().values().next().unwrap();
    let mb = doc.get_dictionary(id).unwrap().get(b"MediaBox").unwrap().as_array().unwrap().clone();
    let n = |i: usize| mb[i].as_float().unwrap();
    let (llx, ury) = (n(0), n(3));
    let content = lopdf::content::Content::decode(&doc.get_page_content(id)).unwrap();
    let mut ctm: Mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for op in &content.operations {
        let f = |i: usize| op.operands[i].as_float().unwrap();
        match op.operator.as_str() {
            "cm" => ctm = mat_mul([f(0), f(1), f(2), f(3), f(4), f(5)], ctm),
            "re" => {
                let (x, y, w, h) = (f(0), f(1), f(2), f(3));
                let t = |px: f32, py: f32| {
                    let (ux, uy) = (ctm[0] * px + ctm[2] * py + ctm[4], ctm[1] * px + ctm[3] * py + ctm[5]);
                    (ux - llx, ury - uy)
                };
                let (a, b) = (t(x, y), t(x + w, y + h));
                return ((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1)));
            }
            _ => {}
        }
    }
    panic!("内容流里没有矩形");
}

fn assert_rect_position(y_mm: f32) {
    let t = tpl(&format!(
        r##"{{"type":"rect","x":10,"y":{y_mm},"width":20,"height":10,"color":"#000","fill":"#000"}}"##
    ));
    let (tl, br) = first_rect_in_page_pt(&render_pdf(&t).unwrap());
    let pt = |mm: f32| mm * 72.0 / 25.4;
    for (got, want, what) in [
        (tl.0, pt(10.0), "左"),
        (tl.1, pt(y_mm), "上"),
        (br.0, pt(30.0), "右"),
        (br.1, pt(y_mm + 10.0), "下"),
    ] {
        assert!((got - want).abs() < 0.1, "y={y_mm}mm 矩形{what}边 {got}pt，期望 {want}pt");
    }
}

#[test]
fn pdf_rect_at_page_top_lands_at_exact_position() {
    assert_rect_position(0.0);
}

#[test]
fn pdf_rect_further_down_lands_at_exact_position() {
    assert_rect_position(100.0);
}
