//! GDI 打印用的 RAII 守卫：打印机设备上下文、文档（StartDoc…EndDoc）、页面（StartPage…EndPage）。
//!
//! - [`PrinterDc`]：`CreateDCW` / `CreateICW` 得到的句柄，drop 时 `DeleteDC`。
//! - [`Document`]：`StartDocW` 成功后存在；只有 [`Document::finish`]（`EndDoc`）算完成，
//!   否则 drop 时 `AbortDoc`，队列里不留半份文档。
//! - [`Page`]：`StartPage` 成功后存在；[`Page::finish`] 调 `EndPage`。没有 finish 就 drop 时什么也不做，
//!   由随后的 `AbortDoc` 丢弃整份文档。

use crate::placement::DeviceGeometry;
use crate::PrintError;
use std::marker::PhantomData;
use std::path::Path;
use windows::core::{Error, PCWSTR};
use windows::Win32::Graphics::Gdi::{
    CreateDCW, CreateICW, DeleteDC, GetDeviceCaps, DEVMODEW, HDC, LOGPIXELSX, LOGPIXELSY,
    PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH,
};
use windows::Win32::Storage::Xps::{AbortDoc, EndDoc, EndPage, StartDocW, StartPage, DOCINFOW};

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn last_error(what: &str) -> PrintError {
    let e = Error::from_thread();
    let msg = e.message();
    if msg.is_empty() {
        PrintError::Spooler(format!("{what}（错误码 {:#x}）", e.code().0))
    } else {
        PrintError::Spooler(format!("{what}：{msg}"))
    }
}

/// 打印机的设备上下文（或只用于查询的信息上下文）。
pub struct PrinterDc {
    hdc: HDC,
}

impl PrinterDc {
    /// 按驱动校正过的 DEVMODE 为打印机建 DC。`devmode` 必须是完整的 DEVMODEW（含驱动私有部分）。
    pub fn create(printer: &str, devmode: &[u8]) -> Result<PrinterDc, PrintError> {
        Self::open(printer, devmode, false)
    }

    /// 同上但只建信息上下文（`CreateICW`）：能查设备参数，不能画，不会产生打印任务。
    pub fn info(printer: &str, devmode: &[u8]) -> Result<PrinterDc, PrintError> {
        Self::open(printer, devmode, true)
    }

    fn open(printer: &str, devmode: &[u8], info_only: bool) -> Result<PrinterDc, PrintError> {
        let dm = aligned(devmode)?;
        let name = wide(printer);
        let pdm = Some(dm.as_ptr().cast::<DEVMODEW>());
        // SAFETY: name 以 NUL 结尾；pdm 指向对齐的、完整的 DEVMODEW 副本，调用期间存活。
        let hdc = unsafe {
            if info_only {
                CreateICW(PCWSTR::null(), PCWSTR(name.as_ptr()), PCWSTR::null(), pdm)
            } else {
                CreateDCW(PCWSTR::null(), PCWSTR(name.as_ptr()), PCWSTR::null(), pdm)
            }
        };
        if hdc.is_invalid() {
            return Err(last_error(&format!("无法为打印机“{printer}”创建设备上下文")));
        }
        Ok(PrinterDc { hdc })
    }

    fn caps(&self, index: windows::Win32::Graphics::Gdi::GET_DEVICE_CAPS_INDEX) -> i32 {
        // SAFETY: hdc 在 self 存活期间有效。
        unsafe { GetDeviceCaps(Some(self.hdc), index) }
    }

    /// 分辨率与纸张物理偏移。
    pub fn geometry(&self) -> Result<DeviceGeometry, PrintError> {
        let g = DeviceGeometry {
            dpi_x: self.caps(LOGPIXELSX),
            dpi_y: self.caps(LOGPIXELSY),
            offset_x: self.caps(PHYSICALOFFSETX),
            offset_y: self.caps(PHYSICALOFFSETY),
        };
        if g.dpi_x <= 0 || g.dpi_y <= 0 {
            return Err(PrintError::Spooler("打印机驱动报告的分辨率无效".into()));
        }
        Ok(g)
    }

    /// 纸张的物理宽高（设备像素，已按方向）。
    pub fn paper_px(&self) -> (i32, i32) {
        (self.caps(PHYSICALWIDTH), self.caps(PHYSICALHEIGHT))
    }

    /// 原始 `HDC` 值，交给 PDFium 的 `render_to_dc`。
    pub fn raw(&self) -> *mut std::ffi::c_void {
        self.hdc.0
    }

    /// 开始一份文档；`output` 非空时让驱动把结果写到这个文件（`DOCINFOW.lpszOutput`），不弹保存对话框。
    pub fn start_doc(&self, name: &str, output: Option<&Path>) -> Result<Document<'_>, PrintError> {
        let doc_name = wide(name);
        let out = output.map(|p| wide(&p.to_string_lossy()));
        let info = DOCINFOW {
            cbSize: std::mem::size_of::<DOCINFOW>() as i32,
            lpszDocName: PCWSTR(doc_name.as_ptr()),
            lpszOutput: out.as_ref().map_or(PCWSTR::null(), |o| PCWSTR(o.as_ptr())),
            lpszDatatype: PCWSTR::null(),
            fwType: 0,
        };
        // SAFETY: hdc 有效；info 里的字符串以 NUL 结尾并在调用期间存活。
        let job = unsafe { StartDocW(self.hdc, &info) };
        if job <= 0 {
            return Err(last_error("无法开始打印任务（StartDoc）"));
        }
        Ok(Document { dc: self, job: job as u32, done: false })
    }
}

impl Drop for PrinterDc {
    fn drop(&mut self) {
        // SAFETY: hdc 由 CreateDCW/CreateICW 创建，只删除一次。
        unsafe {
            let _ = DeleteDC(self.hdc);
        }
    }
}

/// 把字节形式的 DEVMODE 复制到按 8 字节对齐的缓冲区里，并检查长度：缓冲区至少是一个 `DEVMODEW`
/// （我们按完整结构读写），并且装得下它自己声明的 `dmSize + dmDriverExtra`（GDI 和驱动按这个长度读）。
/// 不要求 `dmSize >= size_of::<DEVMODEW>()`：老版本结构的 `dmSize` 更小，是合法的，
/// 而我们读写的范围已由前一条保证在缓冲区内。
pub(crate) fn aligned(devmode: &[u8]) -> Result<Vec<u64>, PrintError> {
    let invalid = || PrintError::Spooler("打印设置（DEVMODE）无效".into());
    if devmode.len() < std::mem::size_of::<DEVMODEW>() {
        return Err(invalid());
    }
    let mut buf = vec![0u64; devmode.len().div_ceil(8)];
    // SAFETY: buf 至少有 devmode.len() 字节；两块内存不重叠。
    unsafe {
        std::ptr::copy_nonoverlapping(devmode.as_ptr(), buf.as_mut_ptr().cast::<u8>(), devmode.len())
    };
    // SAFETY: buf 对齐且至少一个 DEVMODEW 大小；只读两个整数字段。
    let (size, extra) = unsafe {
        let dm = &*buf.as_ptr().cast::<DEVMODEW>();
        (usize::from(dm.dmSize), usize::from(dm.dmDriverExtra))
    };
    if size + extra > devmode.len() {
        return Err(invalid());
    }
    Ok(buf)
}

/// StartDoc 成功后的文档；没有 [`finish`](Document::finish) 就 drop 时 `AbortDoc`。
pub struct Document<'dc> {
    dc: &'dc PrinterDc,
    job: u32,
    done: bool,
}

impl<'dc> Document<'dc> {
    /// `StartDocW` 返回的任务号。
    pub fn job_id(&self) -> u32 {
        self.job
    }

    pub fn start_page(&self) -> Result<Page<'_>, PrintError> {
        // SAFETY: hdc 有效，文档已开始。
        if unsafe { StartPage(self.dc.hdc) } <= 0 {
            return Err(last_error("无法开始新的一页（StartPage）"));
        }
        Ok(Page { dc: self.dc, _doc: PhantomData })
    }

    /// `EndDoc`：文档完成，交给打印队列。失败时由 drop 里的 `AbortDoc` 收尾。
    pub fn finish(mut self) -> Result<u32, PrintError> {
        // SAFETY: hdc 有效，文档已开始且未结束。
        if unsafe { EndDoc(self.dc.hdc) } <= 0 {
            return Err(last_error("无法完成打印任务（EndDoc）"));
        }
        self.done = true;
        Ok(self.job)
    }
}

impl Drop for Document<'_> {
    fn drop(&mut self) {
        if !self.done {
            // SAFETY: hdc 有效；丢弃尚未完成的文档，队列里不留半份。
            unsafe {
                AbortDoc(self.dc.hdc);
            }
        }
    }
}

/// StartPage 成功后的页面。
pub struct Page<'doc> {
    dc: &'doc PrinterDc,
    _doc: PhantomData<&'doc ()>,
}

impl Page<'_> {
    pub fn finish(self) -> Result<(), PrintError> {
        // SAFETY: hdc 有效，页面已开始。
        if unsafe { EndPage(self.dc.hdc) } <= 0 {
            return Err(last_error("无法结束这一页（EndPage）"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DM: usize = std::mem::size_of::<DEVMODEW>();

    /// 一份全零的 DEVMODE 字节，长度 `len`，头部写入 `dmSize` / `dmDriverExtra`。
    fn devmode_bytes(len: usize, dm_size: u16, driver_extra: u16) -> Vec<u8> {
        let dm = DEVMODEW { dmSize: dm_size, dmDriverExtra: driver_extra, ..Default::default() };
        let mut bytes = vec![0u8; len.max(DM)];
        // SAFETY: bytes 至少 DM 字节；DEVMODEW 是普通数据。
        unsafe { std::ptr::copy_nonoverlapping((&dm as *const DEVMODEW).cast::<u8>(), bytes.as_mut_ptr(), DM) };
        bytes.truncate(len);
        bytes
    }

    #[test]
    fn accepts_devmode_whose_declared_size_fits() {
        assert!(aligned(&devmode_bytes(DM, DM as u16, 0)).is_ok());
        assert!(aligned(&devmode_bytes(DM + 64, DM as u16, 64)).is_ok());
    }

    #[test]
    fn rejects_buffer_shorter_than_devmodew() {
        assert!(aligned(&devmode_bytes(DM - 1, DM as u16, 0)).is_err());
    }

    /// dmSize + dmDriverExtra 超出缓冲区：交给 GDI 或驱动会越界读，必须拒绝。
    #[test]
    fn rejects_devmode_whose_driver_extra_overruns_the_buffer() {
        assert!(aligned(&devmode_bytes(DM, DM as u16, 16)).is_err());
        assert!(aligned(&devmode_bytes(DM + 8, DM as u16, 16)).is_err());
        assert!(aligned(&devmode_bytes(DM, DM as u16 + 1, 0)).is_err());
    }
}
