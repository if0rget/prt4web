use prt_core::*;
use prt_render::*;

fn tpl(items: &str) -> Template {
    serde_json::from_str(&format!(
        r#"{{"version":1,"page":{{"width":100,"height":150}},"items":[{items}]}}"#
    ))
    .unwrap()
}

#[test]
fn qr_roundtrip() {
    let value = "https://example.com/订单/42";
    let t = tpl(&format!(
        r#"{{"type":"barcode","x":10,"y":10,"width":30,"height":30,"format":"qrcode","value":"{value}"}}"#
    ));
    let png = render_png(&t, 8.0).unwrap();
    let img = image::load_from_memory(&png).unwrap().to_luma8();
    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(img.width() as usize, img.height() as usize, |x, y| {
            img.get_pixel(x as u32, y as u32).0[0]
        });
    let grids = prepared.detect_grids();
    assert_eq!(grids.len(), 1);
    let (_, content) = grids[0].decode().unwrap();
    assert_eq!(content, value);
}

#[test]
fn code128_has_bars_and_quiet_zone() {
    let m = encode(BarcodeFormat::Code128, "ABC-123").unwrap();
    assert_eq!(m.height, 1);
    assert_eq!(m.data.len(), m.width);
    assert!(m.data[..10].iter().all(|b| !b));
    assert!(m.data[m.width - 10..].iter().all(|b| !b));
    assert!(m.data[10]);
}

#[test]
fn ean13_fills_check_digit() {
    assert_eq!(
        encode(BarcodeFormat::Ean13, "690123456789").unwrap().data,
        encode(BarcodeFormat::Ean13, "6901234567892").unwrap().data
    );
}

#[test]
fn ean13_wrong_check_digit_is_error() {
    assert!(matches!(
        encode(BarcodeFormat::Ean13, "6901234567890"),
        Err(RenderError::Barcode(_))
    ));
}

#[test]
fn code128_rejects_unencodable_value() {
    assert!(matches!(encode(BarcodeFormat::Code128, "中文"), Err(RenderError::Barcode(_))));
}

#[test]
fn code128_accepts_only_printable_ascii() {
    // barcoders 把 À Ć Ɓ 当作切换字符集的标记，会悄悄编码成别的内容。
    for value in ["AÀB", "AĆB", "AƁB", "A\tB", "A\u{7f}B", "é"] {
        assert!(
            matches!(encode(BarcodeFormat::Code128, value), Err(RenderError::Barcode(_))),
            "{value:?} 应被拒绝"
        );
    }
    let all_printable: String = (0x20u8..=0x7e).map(char::from).collect();
    encode(BarcodeFormat::Code128, &all_printable).unwrap();
}

#[test]
fn qr_has_four_module_quiet_zone_and_is_square() {
    let m = encode(BarcodeFormat::Qrcode, "hello").unwrap();
    assert_eq!(m.width, m.height);
    assert_eq!(m.data.len(), m.width * m.height);
    assert!(m.data[..4 * m.width].iter().all(|b| !b));
    assert!(m.data[4 * m.width + 4]); // 定位图案左上角
}

#[test]
fn code128_renders_only_inside_its_box() {
    let t = tpl(
        r#"{"type":"barcode","x":10,"y":20,"width":60,"height":15,"format":"code128","value":"ABC-123"}"#,
    );
    let png = render_png(&t, 8.0).unwrap();
    let img = image::load_from_memory(&png).unwrap().to_rgba8();
    let (mut inside, mut outside) = (0, 0);
    for (x, y, p) in img.enumerate_pixels() {
        let (xm, ym) = (x as f32 / 8.0, y as f32 / 8.0);
        let is_dark = p.0[0] < 80 && p.0[1] < 80 && p.0[2] < 80;
        if !is_dark {
            continue;
        }
        if (10.0..70.0).contains(&xm) && (20.0..35.0).contains(&ym) {
            inside += 1;
        } else {
            outside += 1;
        }
    }
    assert!(inside > 500, "inside={inside}");
    assert_eq!(outside, 0);
    // 条形纵向铺满：框的上下沿附近也有深色
    assert!(img.enumerate_pixels().any(|(x, y, p)| y == 20 * 8 + 1 && p.0[0] < 80 && x >= 80));
    assert!(img.enumerate_pixels().any(|(x, y, p)| y == 35 * 8 - 2 && p.0[0] < 80 && x >= 80));
}
