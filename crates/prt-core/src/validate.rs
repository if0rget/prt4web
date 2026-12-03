//! 打印内容校验：返回遇到的第一个错误。

use crate::template::{BarcodeFormat, Content, HtmlPage, Item, Orientation, Page, Template};

const MAX_PAGE_MM: f32 = 5000.0;
const MAX_ITEMS: usize = 2000;
const MAX_FONT_SIZE: f32 = 500.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ValidationError {
    /// 形如 "template.items[2].width"
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

impl std::error::Error for ValidationError {}

fn err(path: impl Into<String>, message: impl Into<String>) -> ValidationError {
    ValidationError {
        path: path.into(),
        message: message.into(),
    }
}

type Res = Result<(), ValidationError>;

pub fn validate(content: &Content) -> Res {
    match content {
        Content::Template { template } => validate_template(template),
        Content::Html { html, page } => validate_html(html, page),
    }
}

/// 接受 "#rgb"、"#rrggbb"、"#rrggbbaa"，返回 RGBA。
pub fn parse_color(s: &str) -> Option<[u8; 4]> {
    let hex = s.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = |i: usize, n: usize| u8::from_str_radix(&hex[i..i + n], 16).ok();
    match hex.len() {
        3 => Some([v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17, 255]),
        6 => Some([v(0, 2)?, v(2, 2)?, v(4, 2)?, 255]),
        8 => Some([v(0, 2)?, v(2, 2)?, v(4, 2)?, v(6, 2)?]),
        _ => None,
    }
}

fn page_size(path: &str, width: f32, height: f32) -> Res {
    for (name, v) in [("width", width), ("height", height)] {
        if !v.is_finite() || v <= 0.0 || v > MAX_PAGE_MM {
            return Err(err(
                format!("{path}.{name}"),
                format!("页面{}必须是大于 0 且不超过 {MAX_PAGE_MM} 的数（mm）", if name == "width" { "宽度" } else { "高度" }),
            ));
        }
    }
    Ok(())
}

fn validate_page(path: &str, page: &Page) -> Res {
    page_size(path, page.width, page.height)
}

fn validate_template(t: &Template) -> Res {
    if t.version != 1 {
        return Err(err("template.version", "version 必须是 1"));
    }
    validate_page("template.page", &t.page)?;
    if t.items.len() > MAX_ITEMS {
        return Err(err(
            "template.items",
            format!("打印项不能超过 {MAX_ITEMS} 个"),
        ));
    }
    for (i, item) in t.items.iter().enumerate() {
        validate_item(&format!("template.items[{i}]"), item)?;
    }
    Ok(())
}

fn finite(path: &str, field: &str, v: f32) -> Res {
    if v.is_finite() {
        Ok(())
    } else {
        Err(err(format!("{path}.{field}"), format!("{field} 必须是有限数")))
    }
}

fn non_negative(path: &str, field: &str, v: f32) -> Res {
    if v.is_finite() && v >= 0.0 {
        Ok(())
    } else {
        Err(err(
            format!("{path}.{field}"),
            format!("{field} 必须是不小于 0 的有限数"),
        ))
    }
}

fn color(path: &str, field: &str, v: &str) -> Res {
    if parse_color(v).is_some() {
        Ok(())
    } else {
        Err(err(
            format!("{path}.{field}"),
            format!("{field} 必须是 #rgb、#rrggbb 或 #rrggbbaa 格式的颜色"),
        ))
    }
}

fn rect_box(path: &str, x: f32, y: f32, w: f32, h: f32) -> Res {
    finite(path, "x", x)?;
    finite(path, "y", y)?;
    non_negative(path, "width", w)?;
    non_negative(path, "height", h)
}

fn validate_item(path: &str, item: &Item) -> Res {
    match item {
        Item::Text { x, y, width, height, font_size, color: c, .. } => {
            rect_box(path, *x, *y, *width, *height)?;
            if !(font_size.is_finite() && *font_size > 0.0 && *font_size <= MAX_FONT_SIZE) {
                return Err(err(
                    format!("{path}.fontSize"),
                    format!("fontSize 必须大于 0 且不超过 {MAX_FONT_SIZE}（pt）"),
                ));
            }
            color(path, "color", c)
        }
        Item::Image { x, y, width, height, src } => {
            rect_box(path, *x, *y, *width, *height)?;
            if src.starts_with("data:image/png;base64,") || src.starts_with("data:image/jpeg;base64,") {
                Ok(())
            } else {
                Err(err(
                    format!("{path}.src"),
                    "src 必须以 data:image/png;base64, 或 data:image/jpeg;base64, 开头",
                ))
            }
        }
        Item::Barcode { x, y, width, height, format, value } => {
            rect_box(path, *x, *y, *width, *height)?;
            if value.is_empty() {
                return Err(err(format!("{path}.value"), "条码内容不能为空"));
            }
            if *format == BarcodeFormat::Ean13
                && !(matches!(value.len(), 12 | 13) && value.bytes().all(|b| b.is_ascii_digit()))
            {
                return Err(err(
                    format!("{path}.value"),
                    "ean13 的内容必须是 12 或 13 位数字",
                ));
            }
            Ok(())
        }
        Item::Line { x1, y1, x2, y2, stroke_width, color: c } => {
            finite(path, "x1", *x1)?;
            finite(path, "y1", *y1)?;
            finite(path, "x2", *x2)?;
            finite(path, "y2", *y2)?;
            non_negative(path, "strokeWidth", *stroke_width)?;
            color(path, "color", c)
        }
        Item::Rect { x, y, width, height, stroke_width, color: c, fill } => {
            rect_box(path, *x, *y, *width, *height)?;
            non_negative(path, "strokeWidth", *stroke_width)?;
            color(path, "color", c)?;
            match fill {
                Some(f) => color(path, "fill", f),
                None => Ok(()),
            }
        }
    }
}

fn validate_html(html: &str, page: &HtmlPage) -> Res {
    if html.is_empty() {
        return Err(err("html", "html 不能为空"));
    }
    page_size("page", page.width, page.height)?;
    let m = page.margin_mm;
    let (w, h) = match page.orientation {
        Orientation::Portrait => (page.width, page.height),
        Orientation::Landscape => (page.height, page.width),
    };
    if !(m.is_finite() && m >= 0.0 && 2.0 * m < w && 2.0 * m < h) {
        return Err(err(
            "page.marginMm",
            "marginMm 必须不小于 0，且两倍边距小于页面宽和高",
        ));
    }
    Ok(())
}
