//! 枚举本机和已连接的网络打印机，解析打印机名，按打印选项准备 DEVMODE。

use super::gdi::{self, wide};
use crate::placement::{paper_mismatch, px_to_mm, DeviceGeometry};
use crate::{PrintError, PrintOptions, Printer};
use windows::core::{Error, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DMCOLLATE_FALSE, DMCOLLATE_TRUE, DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT, DMPAPER_A4, DMPAPER_USER, DM_COLLATE,
    DM_COPIES, DM_IN_BUFFER, DM_ORIENTATION, DM_OUT_BUFFER, DM_PAPERLENGTH, DM_PAPERSIZE,
    DM_PAPERWIDTH,
};
use windows::Win32::Graphics::Printing::{
    ClosePrinter, DocumentPropertiesW, EnumPrintersW, GetDefaultPrinterW, OpenPrinterW,
    PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_HANDLE, PRINTER_INFO_4W,
};

/// `DocumentPropertiesW` 成功时的返回值。
const IDOK: i32 = 1;

/// 打印机列表在两次调用之间可能变化，缓冲区不够时最多重试的次数。
const MAX_ATTEMPTS: usize = 5;

fn spooler_err(what: &str, e: &Error) -> PrintError {
    PrintError::Spooler(format!("{what}：{}", e.message()))
}

/// 读取以 NUL 结尾的 UTF-16 字符串；空指针得到空串。
///
/// # Safety
/// `p` 为空，或指向以 NUL 结尾且有效的 UTF-16 数据。
unsafe fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: 由调用者保证。
    unsafe { p.to_string().unwrap_or_else(|_| String::from_utf16_lossy(p.as_wide())) }
}

fn default_printer() -> Result<Option<String>, PrintError> {
    let mut len: u32 = 0;
    for _ in 0..MAX_ATTEMPTS {
        // u16 缓冲区；len 为 0 时传空指针只查询所需长度（单位：字符，含结尾 NUL）。
        let mut buf = vec![0u16; len as usize];
        let ptr = if buf.is_empty() {
            None
        } else {
            Some(PWSTR(buf.as_mut_ptr()))
        };
        // SAFETY: ptr 要么为空且 len 为 0，要么指向 len 个 u16 的可写缓冲区。
        let ok = unsafe { GetDefaultPrinterW(ptr, &mut len) };
        if ok.as_bool() {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return Ok(Some(String::from_utf16_lossy(&buf[..n])));
        }
        let err = Error::from_thread();
        if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
            return Ok(None);
        }
        if err.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() {
            return Err(spooler_err("查询默认打印机失败", &err));
        }
    }
    Err(PrintError::Spooler("查询默认打印机失败：缓冲区大小一直在变".into()))
}

fn enum_names() -> Result<Vec<String>, PrintError> {
    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let mut needed: u32 = 0;
    for _ in 0..MAX_ATTEMPTS {
        // 用 u64 做底层存储，保证 PRINTER_INFO_4W（含指针）对齐。
        let mut store = vec![0u64; (needed as usize).div_ceil(8)];
        let bytes: &mut [u8] = {
            // SAFETY: 把 u64 切片按字节重新解释，长度与对齐都满足 u8。
            unsafe {
                std::slice::from_raw_parts_mut(store.as_mut_ptr().cast::<u8>(), store.len() * 8)
            }
        };
        let cap = needed;
        let mut returned: u32 = 0;
        // SAFETY: bytes 是有效可写缓冲区；needed / returned 是有效的输出指针。
        let res = unsafe {
            EnumPrintersW(
                flags,
                PCWSTR::null(),
                4,
                if cap == 0 { None } else { Some(&mut bytes[..cap as usize]) },
                &mut needed,
                &mut returned,
            )
        };
        match res {
            Ok(()) => {
                let infos = store.as_ptr().cast::<PRINTER_INFO_4W>();
                let mut names = Vec::with_capacity(returned as usize);
                for i in 0..returned as usize {
                    // SAFETY: 系统在缓冲区里写入了 returned 个 PRINTER_INFO_4W，
                    // 其字符串指针指向同一缓冲区内的 NUL 结尾 UTF-16 数据，store 仍存活。
                    let name = unsafe { pwstr_to_string((*infos.add(i)).pPrinterName) };
                    if !name.is_empty() {
                        names.push(name);
                    }
                }
                return Ok(names);
            }
            Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => continue,
            Err(e) => return Err(spooler_err("枚举打印机失败", &e)),
        }
    }
    Err(PrintError::Spooler("枚举打印机失败：缓冲区大小一直在变".into()))
}

/// 本机和已连接的网络打印机；没有默认打印机时所有项的 `is_default` 都是 false。
pub fn list() -> Result<Vec<Printer>, PrintError> {
    let default = default_printer()?;
    let names = enum_names()?;
    Ok(names
        .into_iter()
        .map(|name| {
            let is_default = default.as_deref() == Some(name.as_str());
            Printer { name, is_default }
        })
        .collect())
}

/// 把用户给的名字变成列表里的规范名字。`None` 或空白取默认打印机。
/// 之后所有打开打印机的调用都必须先过这一关。
pub fn resolve(name: Option<&str>) -> Result<String, PrintError> {
    let printers = list()?;
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        None => printers
            .into_iter()
            .find(|p| p.is_default)
            .map(|p| p.name)
            .ok_or(PrintError::NoPrinter),
        Some(n) => {
            let lower = n.to_lowercase();
            printers
                .into_iter()
                .find(|p| p.name.to_lowercase() == lower)
                .map(|p| p.name)
                .ok_or_else(|| PrintError::PrinterNotFound(n.to_string()))
        }
    }
}

/// 打开的打印机句柄，drop 时 `ClosePrinter`。
struct PrinterHandle(PRINTER_HANDLE);

impl PrinterHandle {
    fn open(name: &[u16], shown: &str) -> Result<PrinterHandle, PrintError> {
        let mut h = PRINTER_HANDLE::default();
        // SAFETY: name 以 NUL 结尾；h 是有效的输出指针；不传 PRINTER_DEFAULTS（只需读取设置的权限）。
        unsafe { OpenPrinterW(PCWSTR(name.as_ptr()), &mut h, None) }
            .map_err(|e| spooler_err(&format!("无法打开打印机“{shown}”"), &e))?;
        Ok(PrinterHandle(h))
    }
}

impl Drop for PrinterHandle {
    fn drop(&mut self) {
        // SAFETY: 句柄由 OpenPrinterW 打开，只关闭一次。
        let _ = unsafe { ClosePrinter(self.0) };
    }
}

/// 驱动校正后的打印设置。
#[derive(Debug, Clone)]
pub struct PaperChoice {
    /// 完整的 DEVMODEW（含驱动私有部分），用于创建 DC。注意：打印时如果要由我们自己重复份数，
    /// `print_job` 会再把它的份数改成 1 并交驱动重新校正，实际用的不一定是这份原样。
    pub devmode: Vec<u8>,
    /// 驱动给出的纸张就是请求的纸张（宽对宽、高对高，相差不超过 0.5 mm）。A4 用标准纸张编号 `DMPAPER_A4` 请求，
    /// 其他尺寸用 `DMPAPER_USER` 加宽高请求；这里比较的是量出来的结果，两种请求都适用。
    /// 为 false 时沿用驱动给出的纸张，不报错；打印时由 `print_job` 把差异作为提示带回任务结果。
    pub custom_size_accepted: bool,
    /// 实际纸张的宽高（mm，已按方向；从信息上下文的 `PHYSICALWIDTH/HEIGHT` 量出）。
    pub paper_mm: (f32, f32),
    /// 驱动保留了请求的份数（校正后 `dmCopies` 等于请求）。
    pub copies_by_driver: bool,
    /// 驱动保留了逐份打印（`DM_COLLATE` 且 `DMCOLLATE_TRUE`）；只在份数大于 1 时有意义。
    /// 多页多份时驱动不保留它，调用者要自己重复整份文档（并用 `single_copy_devmode` 让驱动只出一份）。
    pub collate_by_driver: bool,
}

/// 设备参数（只读查询的结果）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceInfo {
    pub geometry: DeviceGeometry,
    /// 纸张的物理宽高（设备像素，已按方向）。
    pub paper_px: (i32, i32),
}

/// 用一份 DEVMODE 查询打印机的分辨率、物理偏移和纸张像素。
/// 只建信息上下文（`CreateICW`），不能画，也不会产生任何打印任务；主要供测试和诊断用。
pub fn device_info(printer: &str, devmode: &[u8]) -> Result<DeviceInfo, PrintError> {
    let ic = gdi::PrinterDc::info(printer, devmode)?;
    Ok(DeviceInfo { geometry: ic.geometry()?, paper_px: ic.paper_px() })
}

/// 由我们自己重复整份文档时用：把份数改成 1、逐份改成 `DMCOLLATE_FALSE`，再交驱动重新校正一次，
/// 并确认校正后的份数确实是 1。驱动不肯时让任务失败，绝不冒险打出“份数 × 份数”。
pub(crate) fn single_copy_devmode(printer: &str, devmode: &[u8]) -> Result<Vec<u8>, PrintError> {
    let name = wide(printer);
    let handle = PrinterHandle::open(&name, printer)?;
    // SAFETY: 只查询 DEVMODE 所需的字节数。
    let size = unsafe { DocumentPropertiesW(None, handle.0, PCWSTR(name.as_ptr()), None, None, 0) };
    let size = usize::try_from(size).unwrap_or(0).max(devmode.len());
    let mut input = gdi::aligned(devmode)?;
    input.resize(size.div_ceil(8), 0);
    let mut output = vec![0u64; size.div_ceil(8)];
    let pin = input.as_mut_ptr().cast::<DEVMODEW>();
    let pout = output.as_mut_ptr().cast::<DEVMODEW>();
    // SAFETY: input 是对齐的、完整的 DEVMODEW 副本。
    unsafe {
        let dm = &mut *pin;
        dm.dmFields |= DM_COPIES | DM_COLLATE;
        dm.Anonymous1.Anonymous1.dmCopies = 1;
        dm.dmCollate = DMCOLLATE_FALSE;
    }
    // SAFETY: 两个缓冲区都至少 size 字节且对齐；不弹界面。
    let r = unsafe {
        DocumentPropertiesW(
            None,
            handle.0,
            PCWSTR(name.as_ptr()),
            Some(pout),
            Some(pin),
            (DM_IN_BUFFER | DM_OUT_BUFFER).0,
        )
    };
    if r != IDOK {
        return Err(PrintError::Spooler(format!("打印机“{printer}”不接受单份打印的设置")));
    }
    // SAFETY: 驱动刚写入了校正后的完整 DEVMODEW。
    let (has_copies, copies) =
        unsafe { ((*pout).dmFields.contains(DM_COPIES), (*pout).Anonymous1.Anonymous1.dmCopies) };
    // 驱动不支持份数时会清掉 DM_COPIES，此时 dmCopies 没有意义，驱动只会打一份。
    if has_copies && copies != 1 {
        return Err(PrintError::Spooler(format!(
            "打印机“{printer}”不接受把份数设为 1（驱动改成了 {copies}），为避免多打，已取消打印"
        )));
    }
    let mut out = vec![0u8; size];
    // SAFETY: output 至少 size 字节。
    unsafe { std::ptr::copy_nonoverlapping(output.as_ptr().cast::<u8>(), out.as_mut_ptr(), size) };
    Ok(out)
}

/// 份数的有效范围，与 CUPS 后端一致。
pub(crate) fn clamp_copies(copies: u32) -> u32 {
    copies.clamp(1, 999)
}

/// mm 换成 DEVMODE 的 0.1mm 单位。
fn tenth_mm(mm: f32) -> i16 {
    (mm * 10.0).round().clamp(1.0, f32::from(i16::MAX)) as i16
}

/// 是否 A4（210×297 mm，不分方向，容差 0.5 mm）。
fn is_a4(w: f32, h: f32) -> bool {
    (w.min(h) - 210.0).abs() <= 0.5 && (w.max(h) - 297.0).abs() <= 0.5
}

/// 在驱动给的默认 DEVMODE 上写入请求的纸张、方向和份数（之后还要交驱动校正）。
fn request_paper(dm: &mut DEVMODEW, w: f32, h: f32, copies: u32) {
    dm.dmFields |= DM_PAPERSIZE | DM_ORIENTATION | DM_COPIES;
    // SAFETY: 打印机的 DEVMODE 用 union 里的 Anonymous1 这一组字段；都是普通整数，任何位模式都有效。
    let p = unsafe { &mut dm.Anonymous1.Anonymous1 };
    if is_a4(w, h) {
        // 驱动不接受自定义纸张时会退回打印机的默认纸张（美国区域通常是 Letter），
        // 所以 A4 要用标准纸张编号，不能指望默认值恰好是 A4。默认 DEVMODE 里可能带着自定义宽高，
        // 偏向宽高字段的驱动会按它们选纸，所以清掉这两个标志。
        p.dmPaperSize = DMPAPER_A4 as i16;
        dm.dmFields &= !(DM_PAPERWIDTH | DM_PAPERLENGTH);
    } else {
        dm.dmFields |= DM_PAPERWIDTH | DM_PAPERLENGTH;
        p.dmPaperSize = DMPAPER_USER as i16;
        // 宽取短边、长取长边，方向另由 dmOrientation 表示。
        p.dmPaperWidth = tenth_mm(w.min(h));
        p.dmPaperLength = tenth_mm(w.max(h));
    }
    p.dmOrientation = if w > h { DMORIENT_LANDSCAPE } else { DMORIENT_PORTRAIT } as i16;
    p.dmCopies = copies as i16;
    if copies > 1 {
        dm.dmFields |= DM_COLLATE;
        dm.dmCollate = DMCOLLATE_TRUE;
    }
}

/// 取打印机默认设置，按 `opts` 设自定义纸张、方向和份数，交驱动校正（不弹任何界面）。
pub fn devmode_for(printer: &str, opts: &PrintOptions) -> Result<PaperChoice, PrintError> {
    let (w, h) = (opts.page_width_mm, opts.page_height_mm);
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return Err(PrintError::Spooler(format!("纸张尺寸无效：{w}x{h}mm")));
    }
    let copies = clamp_copies(opts.copies);
    let name = wide(printer);
    let handle = PrinterHandle::open(&name, printer)?;

    // SAFETY: 只查询 DEVMODE 所需的字节数。
    let size = unsafe { DocumentPropertiesW(None, handle.0, PCWSTR(name.as_ptr()), None, None, 0) };
    let size = usize::try_from(size).unwrap_or(0);
    if size < std::mem::size_of::<DEVMODEW>() {
        return Err(PrintError::Spooler(format!("无法读取打印机“{printer}”的默认设置")));
    }
    // u64 存储保证 DEVMODEW 的对齐。
    let mut input = vec![0u64; size.div_ceil(8)];
    let mut output = vec![0u64; size.div_ceil(8)];
    let pin = input.as_mut_ptr().cast::<DEVMODEW>();
    let pout = output.as_mut_ptr().cast::<DEVMODEW>();

    // SAFETY: pin 指向至少 size 字节、对齐的可写缓冲区。
    let r = unsafe {
        DocumentPropertiesW(None, handle.0, PCWSTR(name.as_ptr()), Some(pin), None, DM_OUT_BUFFER.0)
    };
    if r != IDOK {
        return Err(PrintError::Spooler(format!("无法读取打印机“{printer}”的默认设置")));
    }
    // SAFETY: 驱动刚写入了完整的 DEVMODEW，pin 对齐且独占。
    request_paper(unsafe { &mut *pin }, w, h, copies);
    // SAFETY: 两个缓冲区都至少 size 字节且对齐；不传 DM_IN_PROMPT，不弹界面。
    let r = unsafe {
        DocumentPropertiesW(
            None,
            handle.0,
            PCWSTR(name.as_ptr()),
            Some(pout),
            Some(pin),
            (DM_IN_BUFFER | DM_OUT_BUFFER).0,
        )
    };
    if r != IDOK {
        return Err(PrintError::Spooler(format!("打印机“{printer}”不接受这些打印设置")));
    }
    drop(handle);

    // SAFETY: 驱动刚写入了校正后的完整 DEVMODEW。
    let (copies_by_driver, collate_by_driver) = unsafe {
        let dm = &*pout;
        let p = &dm.Anonymous1.Anonymous1;
        (
            dm.dmFields.contains(DM_COPIES) && i64::from(p.dmCopies) == i64::from(copies),
            dm.dmFields.contains(DM_COLLATE) && dm.dmCollate == DMCOLLATE_TRUE,
        )
    };

    let mut devmode = vec![0u8; size];
    // SAFETY: output 至少 size 字节。
    unsafe { std::ptr::copy_nonoverlapping(output.as_ptr().cast::<u8>(), devmode.as_mut_ptr(), size) };

    // 用信息上下文量出驱动实际给的纸张，不去解释各家驱动对 dmPaperSize/Width/Length 的不同写法。
    let ic = gdi::PrinterDc::info(printer, &devmode)?;
    let g = ic.geometry()?;
    let (pw, ph) = ic.paper_px();
    let paper_mm = (px_to_mm(pw, g.dpi_x), px_to_mm(ph, g.dpi_y));
    let custom_size_accepted = paper_mismatch((w, h), paper_mm).is_none();

    Ok(PaperChoice { devmode, custom_size_accepted, paper_mm, copies_by_driver, collate_by_driver })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a4_is_recognised_in_both_orientations_within_half_a_millimetre() {
        assert!(is_a4(210.0, 297.0));
        assert!(is_a4(297.0, 210.0));
        assert!(is_a4(210.5, 297.0));
        assert!(!is_a4(211.0, 297.0));
        assert!(!is_a4(100.0, 150.0));
    }

    /// 默认 DEVMODE 里带着驱动自己的自定义宽高（例如上次的设置），A4 请求必须清掉它们，
    /// 否则偏向宽高字段的驱动仍会按它们选纸。
    #[test]
    fn a4_request_clears_inherited_custom_width_and_length() {
        let mut dm = DEVMODEW { dmFields: DM_PAPERWIDTH | DM_PAPERLENGTH, ..Default::default() };
        dm.Anonymous1.Anonymous1.dmPaperWidth = 2159;
        dm.Anonymous1.Anonymous1.dmPaperLength = 2794;
        request_paper(&mut dm, 210.0, 297.0, 1);
        assert!(!dm.dmFields.contains(DM_PAPERWIDTH), "{:?}", dm.dmFields);
        assert!(!dm.dmFields.contains(DM_PAPERLENGTH), "{:?}", dm.dmFields);
        assert!(dm.dmFields.contains(DM_PAPERSIZE | DM_ORIENTATION | DM_COPIES));
        // SAFETY: 同上。
        let p = unsafe { dm.Anonymous1.Anonymous1 };
        assert_eq!(p.dmPaperSize, DMPAPER_A4 as i16);
        assert_eq!(p.dmOrientation, DMORIENT_PORTRAIT as i16);
    }

    #[test]
    fn custom_request_sets_short_side_as_width_and_orientation() {
        let mut dm = DEVMODEW::default();
        request_paper(&mut dm, 100.0, 60.0, 2);
        assert!(dm.dmFields.contains(DM_PAPERWIDTH | DM_PAPERLENGTH | DM_COLLATE));
        // SAFETY: 写过的 union 普通整数字段。
        let p = unsafe { dm.Anonymous1.Anonymous1 };
        assert_eq!(p.dmPaperSize, DMPAPER_USER as i16);
        assert_eq!((p.dmPaperWidth, p.dmPaperLength), (600, 1000));
        assert_eq!(p.dmOrientation, DMORIENT_LANDSCAPE as i16);
        assert_eq!(p.dmCopies, 2);
        assert_eq!(dm.dmCollate, DMCOLLATE_TRUE);
    }
}
