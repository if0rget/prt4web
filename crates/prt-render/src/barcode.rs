//! 条码与二维码：编码成模块矩阵，再按模块画成矢量矩形。

use crate::RenderError;
use prt_core::BarcodeFormat;
use skia_safe::{Canvas, Color, Paint, PaintStyle, Rect};

const QR_QUIET: usize = 4;
const LINEAR_QUIET: usize = 10;

/// 模块矩阵：true 是深色。一维码只有一行。
pub struct Modules {
    pub width: usize,
    pub height: usize,
    pub data: Vec<bool>,
}

fn err(m: impl std::fmt::Display) -> RenderError {
    RenderError::Barcode(m.to_string())
}

pub fn encode(format: BarcodeFormat, value: &str) -> Result<Modules, RenderError> {
    match format {
        BarcodeFormat::Qrcode => encode_qr(value),
        BarcodeFormat::Code128 => {
            // barcoders 把 À Ć Ɓ 当作切换字符集的标记，其他非 ASCII 字符也编不进字符集 B，
            // 只接受可打印 ASCII，避免条码悄悄变成别的内容。
            if !prt_core::is_code128_value(value) {
                return Err(err(format!(
                    "Code128 只能编码可打印的 ASCII 字符（空格到 ~），“{value}”不符合"
                )));
            }
            // Ɓ 是 barcoders 里“字符集 B”的起始标记，支持 ASCII 可打印字符。
            let bars = barcoders::sym::code128::Code128::new(format!("Ɓ{value}"))
                .map_err(|e| err(format!("Code128 无法编码“{value}”：{e}")))?
                .encode();
            Ok(linear(&bars))
        }
        BarcodeFormat::Ean13 => {
            let bars = barcoders::sym::ean13::EAN13::new(value)
                .map_err(|e| err(format!("EAN-13 无法编码“{value}”：{e}")))?
                .encode();
            Ok(linear(&bars))
        }
    }
}

fn linear(bars: &[u8]) -> Modules {
    let width = bars.len() + 2 * LINEAR_QUIET;
    let mut data = vec![false; width];
    for (i, b) in bars.iter().enumerate() {
        data[LINEAR_QUIET + i] = *b != 0;
    }
    Modules { width, height: 1, data }
}

fn encode_qr(value: &str) -> Result<Modules, RenderError> {
    use qrcode::{Color as QrColor, EcLevel, QrCode};
    let code = QrCode::with_error_correction_level(value.as_bytes(), EcLevel::M)
        .map_err(|e| err(format!("二维码无法编码：{e}")))?;
    let n = code.width();
    let size = n + 2 * QR_QUIET;
    let mut data = vec![false; size * size];
    for y in 0..n {
        for x in 0..n {
            data[(y + QR_QUIET) * size + x + QR_QUIET] = code[(x, y)] == QrColor::Dark;
        }
    }
    Ok(Modules { width: size, height: size, data })
}

/// 把矩阵放进 (x, y, w, h) 框内：二维码等比放大并居中，一维码横纵铺满。
pub fn draw(
    canvas: &Canvas,
    format: BarcodeFormat,
    value: &str,
    (x, y, w, h): (f32, f32, f32, f32),
) -> Result<(), RenderError> {
    let m = encode(format, value)?;
    let (sx, sy) = match format {
        BarcodeFormat::Qrcode => {
            let s = (w / m.width as f32).min(h / m.height as f32);
            (s, s)
        }
        _ => (w / m.width as f32, h / m.height as f32),
    };
    let (ox, oy) = (x + (w - sx * m.width as f32) / 2.0, y + (h - sy * m.height as f32) / 2.0);
    let mut paint = Paint::default();
    paint.set_anti_alias(false);
    paint.set_style(PaintStyle::Fill);
    paint.set_color(Color::BLACK);
    for row in 0..m.height {
        // 同一行相邻的深色模块合并成一个矩形，避免模块之间出现缝隙。
        let mut col = 0;
        while col < m.width {
            if !m.data[row * m.width + col] {
                col += 1;
                continue;
            }
            let start = col;
            while col < m.width && m.data[row * m.width + col] {
                col += 1;
            }
            canvas.draw_rect(
                Rect::from_xywh(
                    ox + start as f32 * sx,
                    oy + row as f32 * sy,
                    (col - start) as f32 * sx,
                    sy,
                ),
                &paint,
            );
        }
    }
    Ok(())
}
