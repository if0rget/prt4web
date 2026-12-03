//! 模板与打印内容的数据结构。长度单位为 mm，字号单位为 pt。

use serde::{Deserialize, Serialize};

fn default_font_size() -> f32 {
    10.0
}
fn default_color() -> String {
    "#000000".to_string()
}
fn default_stroke_width() -> f32 {
    0.2
}
fn default_margin_mm() -> f32 {
    10.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    pub version: u32,
    pub page: Page,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub orientation: Orientation,
}

impl Page {
    /// 页面尺寸（mm）；横向时宽高互换。
    pub fn size_mm(&self) -> (f32, f32) {
        match self.orientation {
            Orientation::Portrait => (self.width, self.height),
            Orientation::Landscape => (self.height, self.width),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Orientation {
    #[default]
    Portrait,
    Landscape,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum BarcodeFormat {
    Qrcode,
    Code128,
    Ean13,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Item {
    #[serde(rename_all = "camelCase")]
    Text {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        text: String,
        #[serde(default)]
        font_family: String,
        #[serde(default = "default_font_size")]
        font_size: f32,
        #[serde(default)]
        bold: bool,
        #[serde(default)]
        align: Align,
        #[serde(default = "default_color")]
        color: String,
    },
    /// 等比缩放，居中放进框内。
    #[serde(rename_all = "camelCase")]
    Image {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        src: String,
    },
    #[serde(rename_all = "camelCase")]
    Barcode {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        format: BarcodeFormat,
        value: String,
    },
    #[serde(rename_all = "camelCase")]
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        #[serde(default = "default_stroke_width")]
        stroke_width: f32,
        #[serde(default = "default_color")]
        color: String,
    },
    #[serde(rename_all = "camelCase")]
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        #[serde(default = "default_stroke_width")]
        stroke_width: f32,
        #[serde(default = "default_color")]
        color: String,
        #[serde(default)]
        fill: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Content {
    Template { template: Template },
    Html { html: String, page: HtmlPage },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HtmlPage {
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub orientation: Orientation,
    #[serde(default = "default_margin_mm")]
    pub margin_mm: f32,
}
