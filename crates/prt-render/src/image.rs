//! 图片解码：目前只支持 data URL（base64）。

use crate::RenderError;
use base64::Engine;
use skia_safe::{Data, Image};

/// 图片的像素数上限（宽 × 高）。解码后每像素 4 字节，5000 万像素约 200 MB。
pub const MAX_IMAGE_PIXELS: u64 = 50_000_000;

pub fn decode_data_url(src: &str) -> Result<Image, RenderError> {
    let rest = src
        .strip_prefix("data:")
        .ok_or_else(|| RenderError::Image("图片只支持 data URL".into()))?;
    let (meta, b64) = rest
        .split_once(',')
        .ok_or_else(|| RenderError::Image("data URL 格式不正确".into()))?;
    if !meta.ends_with(";base64") {
        return Err(RenderError::Image("data URL 必须是 base64 编码".into()));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| RenderError::Image(format!("base64 解码失败：{e}")))?;
    // 这里只读取文件头得到尺寸，像素在绘制时才解码，所以先按尺寸拒绝超大图片。
    let image = Image::from_encoded(Data::new_copy(&bytes))
        .ok_or_else(|| RenderError::Image("无法解码图片（支持 PNG、JPEG）".into()))?;
    let pixels = u64::try_from(image.width()).unwrap_or(0) * u64::try_from(image.height()).unwrap_or(0);
    if pixels > MAX_IMAGE_PIXELS {
        return Err(RenderError::Image(format!(
            "图片太大：{}x{} 像素，不能超过 {} 万像素",
            image.width(),
            image.height(),
            MAX_IMAGE_PIXELS / 10_000
        )));
    }
    Ok(image)
}
