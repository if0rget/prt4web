//! PDFium 的最小绑定：按绝对路径加载 `pdfium.dll`，只绑定打印需要的几个 C 函数。
//!
//! 为什么不用 `pdfium-render`：需要 `FPDF_RenderPage`（把页面直接画到 GDI 设备上下文），
//! 而且要保证只按绝对路径加载；评估时 crates.io 不可达，无法确认它满足这两条，
//! 所以直接用 `libloading`（ISC 许可）手写绑定。
//!
//! # 加锁约定（PDFium 不是线程安全的，锁也不可重入）
//!
//! - 公开的 [`Library`] 方法（如 [`Library::page_sizes_pt`]）自己取 [`lock`]，调用者不要在持锁时调用它们，否则死锁。
//! - 需要连续画整份文档时（Task 4），调用者先 `let guard = pdfium::lock();` 取一次，
//!   再用 [`Library::open_document`] 等"无锁"函数：它们要求传入 `&LockGuard` 作为已持锁的证明，
//!   返回的 [`Document`] / [`Page`] 借用着这把锁，所以不可能在锁释放后继续使用。
//! - 锁中毒（别的线程在持锁时 panic）时恢复守卫继续用，不让之后的打印永久失败。
//!
//! `Library::load` 和第一次 `shared()` 内部也会取锁（调用 `FPDF_InitLibrary`），
//! 所以必须先 `shared()` 再 `lock()`，不要在持锁时首次调用它们。
//!
//! 加载方式：`LoadLibraryExW` 加 `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`，
//! 依赖只在 dll 所在目录和 System32 里找，不看当前目录和 PATH。
//! 每次成功加载都在锁内调一次 `FPDF_InitLibrary`（对同一模块重复调用是幂等的）；`shared()` 只加载一次，库加载后永不卸载。

use crate::PrintError;
use libloading::os::windows::{
    Library as RawLibrary, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// `FPDF_RenderPage` 的标志位（见 fpdfview.h）。
pub const FPDF_ANNOT: c_int = 0x01;
pub const FPDF_PRINTING: c_int = 0x800;

type Handle = *mut c_void;

/// 全进程的 PDFium 锁守卫，同时是"已持锁"的证明。
///
/// 字段私有，只能由 [`lock`] 产生；`!Send` 且 `!Sync`，所以 `&LockGuard` 也不能带到别的线程。
///
/// 不能在模块外构造：
///
/// ```compile_fail,E0451
/// use prt_print::windows::pdfium::LockGuard;
/// static M: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// // 字段类型都对得上（'static 的守卫），唯一的错误是字段私有。
/// let _g = LockGuard { _guard: M.lock().unwrap(), _not_send: std::marker::PhantomData };
/// ```
///
/// 引用不能跨线程共享：
///
/// ```compile_fail,E0277
/// fn assert_send<T: Send>(_: T) {}
/// let g = prt_print::windows::pdfium::lock();
/// assert_send(&g);
/// ```
pub struct LockGuard {
    _guard: MutexGuard<'static, ()>,
    _not_send: PhantomData<*const ()>,
}

static PDFIUM_LOCK: Mutex<()> = Mutex::new(());

/// 取全进程的 PDFium 锁（不可重入；中毒时恢复守卫）。
pub fn lock() -> LockGuard {
    LockGuard {
        _guard: PDFIUM_LOCK.lock().unwrap_or_else(|e| e.into_inner()),
        _not_send: PhantomData,
    }
}

/// PDFium 在 Windows 上的导出函数用 `FPDF_CALLCONV`（32 位是 `__stdcall`），所以写成 `extern "system"`：
/// 在 x64 上它与 `extern "C"` 相同，在其他 Windows 目标上也不会悄悄用错调用约定。
struct Fns {
    init_library: unsafe extern "system" fn(),
    load_mem_document: unsafe extern "system" fn(*const c_void, c_int, *const c_char) -> Handle,
    get_page_count: unsafe extern "system" fn(Handle) -> c_int,
    load_page: unsafe extern "system" fn(Handle, c_int) -> Handle,
    get_page_width: unsafe extern "system" fn(Handle) -> f32,
    get_page_height: unsafe extern "system" fn(Handle) -> f32,
    render_page: unsafe extern "system" fn(Handle, Handle, c_int, c_int, c_int, c_int, c_int, c_int),
    close_page: unsafe extern "system" fn(Handle),
    close_document: unsafe extern "system" fn(Handle),
    get_last_error: unsafe extern "system" fn() -> c_ulong,
}

pub struct Library {
    // 永不卸载：fn 指针在进程生命周期内一直有效。
    _lib: ManuallyDrop<RawLibrary>,
    f: Fns,
}

// SAFETY: 只含 fn 指针和不会卸载的模块句柄；所有调用都在 PDFium 全局锁内进行。
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

fn spooler(msg: String) -> PrintError {
    PrintError::Spooler(msg)
}

impl Library {
    /// 只加载 `dir/pdfium.dll`（绝对路径）；dll 缺失、损坏或版本不对都返回中文错误。
    pub fn load(dir: &Path) -> Result<Library, PrintError> {
        if !dir.is_absolute() {
            return Err(spooler(format!(
                "pdfium.dll 所在目录必须是绝对路径，收到：{}",
                dir.display()
            )));
        }
        let path = dir.join("pdfium.dll");
        let shown = dir.display();
        if !path.is_file() {
            return Err(spooler(format!(
                "找不到 pdfium.dll（目录：{shown}）。请重新安装，或在开发环境运行 pnpm fetch:pdfium"
            )));
        }
        // SAFETY: 加载一个由我们自己随包分发的 dll；其初始化代码是受信任的。
        let raw = unsafe {
            RawLibrary::load_with_flags(
                &path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .map_err(|e| spooler(format!("无法加载 pdfium.dll（目录：{shown}）：{e}。文件可能已损坏")))?;

        macro_rules! sym {
            ($name:literal) => {{
                // SAFETY: 签名按 fpdfview.h 手写；符号缺失时返回错误（raw 随之 drop，卸载该模块）。
                let s = unsafe { raw.get(concat!($name, "\0").as_bytes()) }.map_err(|_| {
                    spooler(format!(
                        "pdfium.dll 缺少函数 {}（目录：{shown}）：版本不对，请重新运行 pnpm fetch:pdfium 或重新安装",
                        $name
                    ))
                })?;
                // 取出裸函数指针；库永不卸载，所以指针一直有效。
                let s: libloading::os::windows::Symbol<_> = s;
                *s
            }};
        }
        let f = Fns {
            init_library: sym!("FPDF_InitLibrary"),
            load_mem_document: sym!("FPDF_LoadMemDocument"),
            get_page_count: sym!("FPDF_GetPageCount"),
            load_page: sym!("FPDF_LoadPage"),
            get_page_width: sym!("FPDF_GetPageWidthF"),
            get_page_height: sym!("FPDF_GetPageHeightF"),
            render_page: sym!("FPDF_RenderPage"),
            close_page: sym!("FPDF_ClosePage"),
            close_document: sym!("FPDF_CloseDocument"),
            get_last_error: sym!("FPDF_GetLastError"),
        };
        {
            let _g = lock();
            // SAFETY: 持锁；FPDF_InitLibrary 对同一模块重复调用是幂等的，
            // 对另一个路径加载的模块副本则必须各自初始化一次。
            unsafe { (f.init_library)() }
        }
        Ok(Library { _lib: ManuallyDrop::new(raw), f })
    }

    /// 无锁：从内存打开文档。`_guard` 是已持有 [`lock`] 的证明；`pdf` 必须活得比文档久。
    pub fn open_document<'a>(
        &'a self,
        _guard: &'a LockGuard,
        pdf: &'a [u8],
    ) -> Result<Document<'a>, PrintError> {
        let len = c_int::try_from(pdf.len()).map_err(|_| PrintError::Io("PDF 文件太大".into()))?;
        if len == 0 {
            return Err(PrintError::Io("PDF 内容为空".into()));
        }
        // SAFETY: 持锁；pdf 的生命周期由返回的 Document<'a> 绑定。
        let h = unsafe { (self.f.load_mem_document)(pdf.as_ptr().cast(), len, std::ptr::null()) };
        if h.is_null() {
            // SAFETY: 持锁。
            let code = unsafe { (self.f.get_last_error)() };
            let why = match code {
                2 => "无法读取文件",
                3 => "文件格式不对或已损坏",
                4 => "文档有密码保护，无法打印",
                5 => "文档的安全设置不支持打印",
                _ => "无法解析",
            };
            return Err(PrintError::Io(format!("不是可用的 PDF：{why}（PDFium 错误码 {code}）")));
        }
        Ok(Document { lib: self, handle: h, _data: PhantomData, _guard: PhantomData })
    }

    /// 取锁后返回每页的宽高（pt）。持锁时不要调用（锁不可重入）。
    pub fn page_sizes_pt(&self, pdf: &[u8]) -> Result<Vec<(f32, f32)>, PrintError> {
        let guard = lock();
        let doc = self.open_document(&guard, pdf)?;
        (0..doc.page_count()?)
            .map(|i| doc.load_page(i)?.size_pt())
            .collect()
    }
}

/// 已打开的文档；drop 时关闭。必须在持锁期间使用和释放。
pub struct Document<'a> {
    lib: &'a Library,
    handle: Handle,
    _data: PhantomData<&'a [u8]>,
    _guard: PhantomData<&'a LockGuard>,
}

impl<'a> Document<'a> {
    pub fn page_count(&self) -> Result<usize, PrintError> {
        // SAFETY: 句柄有效，且持锁（生命周期保证）。
        let n = unsafe { (self.lib.f.get_page_count)(self.handle) };
        usize::try_from(n)
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| PrintError::Io("PDF 没有页面".into()))
    }

    pub fn load_page(&self, index: usize) -> Result<Page<'_>, PrintError> {
        let i = c_int::try_from(index).map_err(|_| PrintError::Io("PDF 页码超出范围".into()))?;
        // SAFETY: 同上。
        let h = unsafe { (self.lib.f.load_page)(self.handle, i) };
        if h.is_null() {
            return Err(PrintError::Io(format!("PDF 第 {} 页无法加载", index + 1)));
        }
        Ok(Page { lib: self.lib, handle: h, _doc: PhantomData })
    }
}

impl Drop for Document<'_> {
    fn drop(&mut self) {
        // SAFETY: 句柄有效且只关闭一次；持锁由生命周期保证。
        unsafe { (self.lib.f.close_document)(self.handle) }
    }
}

/// 已加载的页面；drop 时关闭（先于所属文档）。
pub struct Page<'d> {
    lib: &'d Library,
    handle: Handle,
    _doc: PhantomData<&'d ()>,
}

impl Page<'_> {
    /// 页面宽高（pt）。
    pub fn size_pt(&self) -> Result<(f32, f32), PrintError> {
        // SAFETY: 句柄有效，持锁。
        let (w, h) = unsafe {
            ((self.lib.f.get_page_width)(self.handle), (self.lib.f.get_page_height)(self.handle))
        };
        if w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite() {
            Ok((w, h))
        } else {
            Err(PrintError::Io("PDF 页面尺寸无效".into()))
        }
    }

    /// 把页面画到设备上下文 `hdc`（`HDC` 的原始值）的指定矩形（设备单位）。
    /// `rotate`：0 不旋转，1/2/3 为顺时针 90/180/270 度；`flags` 通常含 [`FPDF_PRINTING`]。
    ///
    /// # Safety
    /// `hdc` 必须是有效的设备上下文，并在调用期间保持有效。
    #[allow(
        clippy::too_many_arguments,
        reason = "与 FPDF_RenderPage 的参数一一对应，包成结构体反而难以对照 fpdfview.h"
    )]
    pub unsafe fn render_to_dc(
        &self,
        hdc: *mut c_void,
        start_x: i32,
        start_y: i32,
        size_x: i32,
        size_y: i32,
        rotate: i32,
        flags: i32,
    ) {
        // SAFETY: 由调用者保证 hdc 有效；页面句柄有效，持锁。
        unsafe {
            (self.lib.f.render_page)(
                hdc, self.handle, start_x, start_y, size_x, size_y, rotate, flags,
            )
        }
    }
}

impl Drop for Page<'_> {
    fn drop(&mut self) {
        // SAFETY: 句柄有效且只关闭一次。
        unsafe { (self.lib.f.close_page)(self.handle) }
    }
}

/// PDFium 所在目录：可执行文件所在目录；调试构建和测试里可用 `PRT4WEB_PDFIUM_DIR` 覆盖。
fn default_dir() -> Result<PathBuf, PrintError> {
    #[cfg(any(debug_assertions, test))]
    if let Some(d) = std::env::var_os("PRT4WEB_PDFIUM_DIR") {
        return Ok(PathBuf::from(d));
    }
    let exe = std::env::current_exe()
        .map_err(|e| spooler(format!("无法确定程序所在目录，找不到 pdfium.dll：{e}")))?;
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| spooler("无法确定程序所在目录，找不到 pdfium.dll".into()))
}

/// 进程内只加载一次的共享实例（成功或失败的结果都缓存）。
/// 失败也被缓存，所以错误信息里写明恢复 dll 之后要重启 Agent。
pub fn shared() -> Result<&'static Library, PrintError> {
    static SHARED: OnceLock<Result<Library, PrintError>> = OnceLock::new();
    SHARED
        .get_or_init(|| default_dir().and_then(|d| Library::load(&d)).map_err(with_restart_hint))
        .as_ref()
        .map_err(Clone::clone)
}

/// 给缓存的加载失败加上“需要重启”的提示。
fn with_restart_hint(e: PrintError) -> PrintError {
    const HINT: &str = "（加载结果在本次运行期间不会重试：恢复 pdfium.dll 后请重启 Agent）";
    match e {
        PrintError::Spooler(m) => PrintError::Spooler(format!("{m}{HINT}")),
        PrintError::Io(m) => PrintError::Io(format!("{m}{HINT}")),
        other => other,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn cached_load_failure_says_to_restart() {
        let e = with_restart_hint(PrintError::Spooler("找不到 pdfium.dll".into()));
        let PrintError::Spooler(m) = e else { panic!("类型变了：{e:?}") };
        assert!(m.starts_with("找不到 pdfium.dll"), "{m}");
        assert!(m.contains("重启 Agent"), "{m}");
    }

    fn vendor_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium/win-x64")
    }

    fn lib() -> &'static Library {
        static L: OnceLock<Library> = OnceLock::new();
        L.get_or_init(|| {
            let dir = vendor_dir();
            assert!(
                dir.join("pdfium.dll").is_file(),
                "找不到 {}/pdfium.dll：请先运行 pnpm fetch:pdfium（或 node scripts/fetch-pdfium.mjs）",
                dir.display()
            );
            Library::load(&dir).expect("加载 pdfium.dll 失败")
        })
    }

    fn pdf_100x150() -> Vec<u8> {
        let t: prt_core::Template = serde_json::from_str(
            r##"{"version":1,"page":{"width":100,"height":150},"items":[
                {"type":"rect","x":2,"y":2,"width":96,"height":146,"strokeWidth":0.5}]}"##,
        )
        .unwrap();
        prt_render::render_pdf(&t).expect("渲染模板失败")
    }

    #[test]
    fn reports_page_sizes() {
        let sizes = lib().page_sizes_pt(&pdf_100x150()).unwrap();
        assert_eq!(sizes.len(), 1);
        assert!((sizes[0].0 - 283.46).abs() < 0.1, "宽 {}", sizes[0].0);
        assert!((sizes[0].1 - 425.20).abs() < 0.1, "高 {}", sizes[0].1);
    }

    #[test]
    fn rejects_garbage() {
        match lib().page_sizes_pt(b"not a pdf") {
            Err(PrintError::Io(m)) => assert!(m.contains("PDF"), "{m}"),
            other => panic!("期望 Io 错误，得到 {other:?}"),
        }
    }

    #[test]
    fn relative_dir_is_rejected() {
        match Library::load(Path::new("vendor/pdfium/win-x64")) {
            Err(PrintError::Spooler(m)) => assert!(m.contains("绝对路径"), "{m}"),
            other => panic!("期望 Spooler 错误，得到 {:?}", other.err()),
        }
    }

    #[test]
    fn missing_dll_is_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        match Library::load(dir.path()) {
            Err(PrintError::Spooler(m)) => {
                assert!(m.contains("pdfium.dll"), "{m}");
                assert!(m.contains(&dir.path().display().to_string()), "{m}");
            }
            other => panic!("期望 Spooler 错误，得到 {:?}", other.err()),
        }
    }

    #[test]
    fn non_dll_file_is_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pdfium.dll"), "hello").unwrap();
        match Library::load(dir.path()) {
            Err(PrintError::Spooler(m)) => assert!(m.contains("pdfium.dll"), "{m}"),
            other => panic!("期望 Spooler 错误，得到 {:?}", other.err()),
        }
    }

    #[test]
    fn concurrent_calls_are_serialized() {
        let pdf = Arc::new(pdf_100x150());
        let l = lib();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let pdf = pdf.clone();
                std::thread::spawn(move || {
                    for _ in 0..50 {
                        assert_eq!(l.page_sizes_pt(&pdf).unwrap().len(), 1);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn poisoned_lock_is_recovered() {
        let _ = std::thread::spawn(|| {
            let _g = lock();
            panic!("故意中毒");
        })
        .join();
        assert_eq!(lib().page_sizes_pt(&pdf_100x150()).unwrap().len(), 1);
    }
}
