//! 图片解码：目前只支持 data URL（base64）。

use crate::RenderError;
use base64::Engine;
use skia_safe::{Data, Image};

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
    Image::from_encoded(Data::new_copy(&bytes))
        .ok_or_else(|| RenderError::Image("无法解码图片（支持 PNG、JPEG）".into()))
}
