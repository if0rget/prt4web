//! 把 PDF 页面按 1:1 物理尺寸放到打印机设备坐标里（纯计算，与平台无关）。
//!
//! 打印机设备坐标的原点是**可打印区域**的左上角，纸张物理左上角在 `(-PHYSICALOFFSETX, -PHYSICALOFFSETY)`。
//! 我们让 PDF 页左上角落在纸张物理左上角，永不缩放：页面在设备上的像素数只由 pt 和 DPI 决定。

/// 设备参数，全部取自 `GetDeviceCaps`（单位：设备像素或像素/英寸）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceGeometry {
    /// `LOGPIXELSX`
    pub dpi_x: i32,
    /// `LOGPIXELSY`
    pub dpi_y: i32,
    /// `PHYSICALOFFSETX`：纸张左边到可打印区域左边的像素数。
    pub offset_x: i32,
    /// `PHYSICALOFFSETY`：纸张上边到可打印区域上边的像素数。
    pub offset_y: i32,
}

/// 页面在设备坐标里的矩形（像素），直接交给 `FPDF_RenderPage`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// pt 换算成设备像素：`pt / 72 * dpi`，四舍五入到整数像素（误差不超过半个像素）。
pub fn pt_to_px(pt: f32, dpi: i32) -> i32 {
    (f64::from(pt) * f64::from(dpi) / 72.0).round() as i32
}

/// 页面（宽高单位 pt）在设备上的矩形：起点是纸张物理左上角，尺寸按 1:1 换算，不缩放。
pub fn page_rect(page_pt: (f32, f32), g: DeviceGeometry) -> DeviceRect {
    DeviceRect {
        x: -g.offset_x,
        y: -g.offset_y,
        width: pt_to_px(page_pt.0, g.dpi_x),
        height: pt_to_px(page_pt.1, g.dpi_y),
    }
}

/// 设备像素换算成 mm。
pub fn px_to_mm(px: i32, dpi: i32) -> f32 {
    (f64::from(px) * 25.4 / f64::from(dpi)) as f32
}

/// 判断纸张是否与请求相同时的容差（mm，每条边）。
pub const PAPER_TOLERANCE_MM: f32 = 0.5;

/// 打印机实际用的纸张与请求不同（任一边相差超过 [`PAPER_TOLERANCE_MM`]，宽对宽、高对高，
/// 所以方向不同也算不同）时，给出给用户看的提示；相同时为 `None`。两组宽高都已按方向排列（mm）。
pub fn paper_mismatch(requested_mm: (f32, f32), used_mm: (f32, f32)) -> Option<String> {
    let (rw, rh) = requested_mm;
    let (uw, uh) = used_mm;
    if (rw - uw).abs() <= PAPER_TOLERANCE_MM && (rh - uh).abs() <= PAPER_TOLERANCE_MM {
        return None;
    }
    Some(format!(
        "请求的纸张是 {rw:.1}×{rh:.1} mm，打印机实际用的是 {uw:.1}×{uh:.1} mm；内容按 1:1 打印，没有缩放"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_paper_within_tolerance_is_not_reported() {
        assert_eq!(paper_mismatch((100.0, 150.0), (100.0, 150.0)), None);
        assert_eq!(paper_mismatch((210.0, 297.0), (210.02, 297.01)), None);
        assert_eq!(paper_mismatch((210.0, 297.0), (209.5, 297.5)), None);
    }

    #[test]
    fn different_paper_is_reported_with_both_sizes() {
        let m = paper_mismatch((100.0, 150.0), (209.97, 297.01)).expect("应报告纸张不同");
        assert_eq!(m, "请求的纸张是 100.0×150.0 mm，打印机实际用的是 210.0×297.0 mm；内容按 1:1 打印，没有缩放");
        assert!(paper_mismatch((210.0, 297.0), (210.0, 297.6)).is_some());
    }

    #[test]
    fn rotated_paper_is_reported() {
        assert!(paper_mismatch((100.0, 150.0), (150.0, 100.0)).is_some());
        assert!(paper_mismatch((297.0, 210.0), (210.0, 297.0)).is_some());
    }

    const PT_PER_MM: f32 = 72.0 / 25.4;

    #[test]
    fn a4_at_600_dpi_without_offset() {
        let g = DeviceGeometry { dpi_x: 600, dpi_y: 600, offset_x: 0, offset_y: 0 };
        let r = page_rect((210.0 * PT_PER_MM, 297.0 * PT_PER_MM), g);
        // 210 mm = 4960.6 px，297 mm = 7015.7 px
        assert_eq!(r, DeviceRect { x: 0, y: 0, width: 4961, height: 7016 });
    }

    #[test]
    fn offset_moves_origin_to_physical_corner() {
        let g = DeviceGeometry { dpi_x: 300, dpi_y: 300, offset_x: 50, offset_y: 75 };
        let r = page_rect((100.0 * PT_PER_MM, 150.0 * PT_PER_MM), g);
        assert_eq!((r.x, r.y), (-50, -75));
        // 尺寸与偏移无关：不因为可打印区域变小而缩放。
        assert_eq!((r.width, r.height), (1181, 1772));
    }

    #[test]
    fn non_square_dpi_uses_each_axis() {
        let g = DeviceGeometry { dpi_x: 600, dpi_y: 300, offset_x: 12, offset_y: 7 };
        let r = page_rect((72.0, 72.0), g); // 1 英寸见方
        assert_eq!(r, DeviceRect { x: -12, y: -7, width: 600, height: 300 });
    }

    #[test]
    fn thermal_203_dpi_label() {
        let g = DeviceGeometry { dpi_x: 203, dpi_y: 203, offset_x: 0, offset_y: 0 };
        let r = page_rect((100.0 * PT_PER_MM, 150.0 * PT_PER_MM), g);
        // 100 mm = 799.2 px，150 mm = 1198.8 px
        assert_eq!((r.width, r.height), (799, 1199));
    }

    #[test]
    fn rounding_error_is_at_most_half_a_pixel() {
        for dpi in [203, 300, 600] {
            for tenth_mm in (1..=3000).step_by(7) {
                let mm = tenth_mm as f32 / 10.0;
                let px = pt_to_px(mm * PT_PER_MM, dpi);
                let err_mm = (px_to_mm(px, dpi) - mm).abs();
                let half_px_mm = 25.4 / dpi as f32 / 2.0;
                assert!(err_mm <= half_px_mm + 1e-3, "dpi {dpi} mm {mm} 误差 {err_mm}");
            }
        }
    }

    #[test]
    fn px_to_mm_round_trip() {
        assert!((px_to_mm(600, 600) - 25.4).abs() < 1e-4);
        assert!((px_to_mm(203, 203) - 25.4).abs() < 1e-4);
    }
}
