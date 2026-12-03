//! 单位换算：长度一律毫米（mm），字号一律磅（pt）。

/// 每毫米对应的磅数（1 英寸 = 25.4mm = 72pt）。
pub const PT_PER_MM: f32 = 72.0 / 25.4;

pub fn mm_to_pt(mm: f32) -> f32 {
    mm * PT_PER_MM
}
