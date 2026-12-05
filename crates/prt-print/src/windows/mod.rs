//! Windows 出纸后端：通过 winspool / GDI 打印，PDFium 把 PDF 页面直接画到打印机的设备上下文。
//!
//! 流程（顺序是约定的一部分）：
//! 1. 解析打印机名（未知打印机在这里就失败，之后不碰任何 GDI）。
//! 2. 加载 PDFium，读出页数和每页尺寸（PDF 不可用时不产生打印任务）。
//! 3. 按打印选项准备 DEVMODE（自定义纸张、方向、份数），交驱动校正。如果份数要由我们自己重复
//!    （见下文“份数”），再把 DEVMODE 的份数改成 1、逐份关掉，交驱动重新校正并确认份数确实是 1。
//! 4. 创建 DC，`StartDocW`，逐页 `StartPage` → `FPDF_RenderPage` → `EndPage`，最后 `EndDoc`。
//!    任何一步失败都 `AbortDoc`（见 `gdi::Document`），队列里不留半份文档。
//!
//! 撤销：[`PrintBackend::submit`] 的 [`CancelFlag`] 在开始文档前、每页（含重复的每一份）开始前和 `EndDoc` 前检查，
//! 已撤销就返回 [`PrintError::Cancelled`]，未完成的文档被 `AbortDoc` 丢弃。任务表在打印超时时设置它。
//! 卡在某个系统调用（如 `EndDoc`、驱动、保存对话框）里时要等调用返回才会走到下一个检查点；`EndDoc` 已经成功的文档不能收回。
//!
//! 纸张：创建 DC 后读出设备实际用的纸张（`PHYSICALWIDTH/HEIGHT`），与请求相差超过 0.5 mm 时
//! 在 [`Submitted::warning`] 里带回“请求的、实际用的、内容按 1:1 打印”，任务表把它放进任务结果。
//!
//! 页面按 1:1 物理尺寸从纸张物理左上角画起，任何情况下都不缩放（见 [`crate::placement`]）。
//!
//! PDFium 锁只在画每一页时持有（每页重新打开一次文档）：`StartPage` / `EndPage` / `EndDoc`
//! 可能因为后台打印服务或驱动变慢而阻塞，持锁跨越整份文档会让其他 PDFium 用户（如预览）一起等。
//! 代价是每页（我们自己重复份数时还要乘以份数）都重新从内存打开文档：重新解析交叉引用表、页面树和该页的资源。
//! 更好的做法（待做）：让 PDFium 文档句柄不绑定在锁守卫的生命周期上，整份任务只打开一次，每页只取一次锁。
//!
//! 份数：驱动保留了 `dmCopies`（多页时还要保留逐份 `DMCOLLATE_TRUE`）就交给驱动，否则由我们把整份文档
//! 重复画 `copies` 遍，保证多页多份的顺序是 1,2,1,2，而不是 1,1,2,2（见 [`repeat_ourselves`]）。
//!
//! 需要用户选择输出文件的打印机（如 `Microsoft Print to PDF`）在 [`PrintBackend::print_pdf`]
//! 里会弹出系统的保存对话框，这是系统行为，不拦截。

pub(crate) mod gdi;
pub mod pdfium;
pub mod spooler;

use crate::placement::{page_rect, paper_mismatch, px_to_mm, DeviceRect};
use crate::{CancelFlag, PrintBackend, PrintError, PrintOptions, Printer, Submitted};
use std::path::Path;

/// 打印队列里显示的文档名。
const DOC_NAME: &str = "prt4web";

pub struct WindowsBackend;

impl WindowsBackend {
    pub fn new() -> Self {
        WindowsBackend
    }

    /// 同 [`PrintBackend::print_pdf`]，但让驱动把结果写到 `output`（`DOCINFOW.lpszOutput`，必须是绝对路径），
    /// 供测试让 `Microsoft Print to PDF` 不弹对话框直接写文件。文件由后台打印服务在返回之后异步写出。
    /// 返回值同 [`PrintBackend::submit`]（含纸张提示）。
    pub fn print_pdf_to_file(
        &self,
        pdf: &[u8],
        opts: &PrintOptions,
        output: &Path,
    ) -> Result<Submitted, PrintError> {
        if !output.is_absolute() {
            return Err(PrintError::Io(format!("输出文件必须是绝对路径：{}", output.display())));
        }
        print_job(pdf, opts, Some(output), &CancelFlag::new(), &NoHooks)
    }
}

impl Default for WindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl PrintBackend for WindowsBackend {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError> {
        spooler::list()
    }

    fn print_pdf(&self, pdf: &[u8], opts: &PrintOptions) -> Result<String, PrintError> {
        print_job(pdf, opts, None, &CancelFlag::new(), &NoHooks).map(|s| s.job_id)
    }

    fn submit(&self, pdf: &[u8], opts: &PrintOptions, cancel: &CancelFlag) -> Result<Submitted, PrintError> {
        print_job(pdf, opts, None, cancel, &NoHooks)
    }
}

/// 打印过程中的注入点。生产代码只用 [`NoHooks`]（全部是默认实现，什么也不改）；
/// 只有本模块的测试实现它，用来注入失败或强制由我们重复份数。
trait JobHooks {
    /// 每页开始前调用：参数是任务号和已经画完的页数。
    fn before_page(&self, _job: u32, _drawn: usize) -> Result<(), PrintError> {
        Ok(())
    }
    /// 整份文档要画几遍；参数是正常算出的遍数。
    fn repeats(&self, computed: u32) -> u32 {
        computed
    }
}

struct NoHooks;
impl JobHooks for NoHooks {}

/// 是否由我们重复画整份文档（而不是交给驱动的 `dmCopies`）。
/// 驱动没保留份数，或者多页时没保留逐份打印，都算驱动做不到：多页多份必须是 1,2,1,2。
fn repeat_ourselves(copies: u32, pages: usize, driver_kept_copies: bool, driver_kept_collate: bool) -> bool {
    copies > 1 && (!driver_kept_copies || (pages > 1 && !driver_kept_collate))
}

fn print_job(
    pdf: &[u8],
    opts: &PrintOptions,
    output: Option<&Path>,
    cancel: &CancelFlag,
    hooks: &impl JobHooks,
) -> Result<Submitted, PrintError> {
    let printer = spooler::resolve(opts.printer.as_deref())?;

    let lib = pdfium::shared()?;
    let sizes = lib.page_sizes_pt(pdf)?;

    let choice = spooler::devmode_for(&printer, opts)?;
    let copies = spooler::clamp_copies(opts.copies);
    let mut devmode = choice.devmode;
    let repeats = if repeat_ourselves(copies, sizes.len(), choice.copies_by_driver, choice.collate_by_driver) {
        // 驱动只出一份，由我们重复。
        devmode = spooler::single_copy_devmode(&printer, &devmode)?;
        copies
    } else {
        1
    };
    let repeats = hooks.repeats(repeats);

    let dc = gdi::PrinterDc::create(&printer, &devmode)?;
    let geometry = dc.geometry()?;
    let rects: Vec<DeviceRect> = sizes.iter().map(|&s| page_rect(s, geometry)).collect();
    // 设备实际用的纸张（按方向），与请求不同时作为提示带回任务结果；内容仍按 1:1 打印。
    let (pw, ph) = dc.paper_px();
    let used_mm = (px_to_mm(pw, geometry.dpi_x), px_to_mm(ph, geometry.dpi_y));
    let warning = paper_mismatch((opts.page_width_mm, opts.page_height_mm), used_mm);

    check(cancel)?;
    let doc = dc.start_doc(DOC_NAME, output)?;
    let mut drawn = 0;
    for _ in 0..repeats {
        for (index, rect) in rects.iter().enumerate() {
            hooks.before_page(doc.job_id(), drawn)?;
            // 撤销时返回错误，`doc` 被丢弃时 `AbortDoc`，队列里不留半份文档。
            check(cancel)?;
            let page = doc.start_page()?;
            render_page(lib, pdf, index, &dc, rect)?;
            page.finish()?;
            drawn += 1;
        }
    }
    check(cancel)?;
    let job_id = doc.finish()?.to_string();
    Ok(Submitted { job_id, warning })
}

/// 撤销检查点：开始文档前、每页（含我们自己重复的每一份）开始前、结束文档前。
fn check(cancel: &CancelFlag) -> Result<(), PrintError> {
    if cancel.is_cancelled() {
        Err(PrintError::Cancelled)
    } else {
        Ok(())
    }
}

/// 只在画这一页时持 PDFium 锁。
fn render_page(
    lib: &pdfium::Library,
    pdf: &[u8],
    index: usize,
    dc: &gdi::PrinterDc,
    r: &DeviceRect,
) -> Result<(), PrintError> {
    let guard = pdfium::lock();
    let doc = lib.open_document(&guard, pdf)?;
    let page = doc.load_page(index)?;
    // SAFETY: dc 在整个调用期间有效（借用保证），且处于 StartPage 之后。
    unsafe {
        page.render_to_dc(
            dc.raw(),
            r.x,
            r.y,
            r.width,
            r.height,
            0,
            pdfium::FPDF_PRINTING | pdfium::FPDF_ANNOT,
        )
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::Once;
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_INVALID_PARAMETER;
    use windows::Win32::Graphics::Printing::{ClosePrinter, GetJobW, OpenPrinterW, PRINTER_HANDLE};

    const PRINTER: &str = "Microsoft Print to PDF";

    /// 只设置一次 dll 目录（在任何测试第一次调用 `pdfium::shared()` 之前）。
    fn setup() {
        static ENV: Once = Once::new();
        ENV.call_once(|| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium/win-x64");
            let dir = dir.canonicalize().expect("找不到 vendor/pdfium/win-x64：请先运行 pnpm fetch:pdfium");
            std::env::set_var("PRT4WEB_PDFIUM_DIR", dir);
        });
    }

    /// 只有真打印的测试取这把锁：一个打印队列、一台虚拟打印机，串行执行。
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 安全闸：只允许 `Microsoft Print to PDF`。
    fn pdf_printer() -> String {
        let printer = spooler::resolve(Some(PRINTER)).unwrap();
        assert_eq!(printer, PRINTER, "只允许打到 {PRINTER}");
        printer
    }

    #[test]
    fn single_copy_never_repeats() {
        for (kc, kl) in [(false, false), (true, false), (false, true), (true, true)] {
            assert!(!repeat_ourselves(1, 1, kc, kl));
            assert!(!repeat_ourselves(1, 5, kc, kl));
        }
    }

    #[test]
    fn driver_without_copies_means_we_repeat() {
        assert!(repeat_ourselves(2, 1, false, true));
        assert!(repeat_ourselves(3, 4, false, true));
    }

    #[test]
    fn single_page_ignores_collation() {
        assert!(!repeat_ourselves(2, 1, true, false));
    }

    #[test]
    fn multi_page_needs_driver_collation() {
        // 驱动保留份数但丢了逐份：会打成 1,1,2,2，所以我们自己重复。
        assert!(repeat_ourselves(2, 2, true, false));
        assert!(!repeat_ourselves(2, 2, true, true));
    }

    /// 队列里是否还有这个任务号（`GetJobW` 对不存在的任务报 ERROR_INVALID_PARAMETER）。
    fn job_exists(job: u32) -> bool {
        let name = gdi::wide(PRINTER);
        let mut h = PRINTER_HANDLE::default();
        // SAFETY: name 以 NUL 结尾，h 是有效输出指针。
        unsafe { OpenPrinterW(PCWSTR(name.as_ptr()), &mut h, None) }.unwrap();
        let mut needed = 0u32;
        // SAFETY: 只查询所需大小。
        let ok = unsafe { GetJobW(h, job, 1, None, &mut needed) };
        let err = windows::core::Error::from_thread();
        // SAFETY: h 有效，只关闭一次。
        let _ = unsafe { ClosePrinter(h) };
        ok.as_bool() || err.code() != ERROR_INVALID_PARAMETER.to_hresult()
    }

    /// 两页 100x150mm 的 PDF：第 1 页一个黑色方块，第 2 页两个，用来区分页序。
    fn two_page_pdf() -> Vec<u8> {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let pages: [&[u8]; 2] = [b"0 g 28 340 57 57 re f", b"0 g 28 340 57 57 re f 28 200 57 57 re f"];
        let kids: Vec<Object> = pages
            .iter()
            .map(|ops| {
                let content = doc.add_object(Stream::new(dictionary! {}, ops.to_vec()));
                let media: Vec<Object> = vec![0.into(), 0.into(), 283.into(), 425.into()];
                doc.add_object(dictionary! {
                    "Type" => "Page", "Parent" => pages_id, "MediaBox" => media, "Contents" => content
                })
                .into()
            })
            .collect();
        doc.objects
            .insert(pages_id, dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }.into());
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let mut buf = Vec::new();
        doc.save_to(&mut buf).unwrap();
        buf
    }

    /// StartDoc 之后的失败：AbortDoc，队列里没有这个任务，也没有输出文件。
    #[test]
    #[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
    fn failure_after_start_doc_aborts_the_job() {
        setup();
        let _s = serial();
        let printer = pdf_printer();
        // 两页：第一页画完后，在第二页开始前失败。
        let pdf = two_page_pdf();
        let opts = PrintOptions {
            printer: Some(printer),
            copies: 1,
            page_width_mm: 100.0,
            page_height_mm: 150.0,
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.pdf");
        struct FailOnSecondPage {
            seen: Cell<Option<u32>>,
        }
        impl JobHooks for FailOnSecondPage {
            fn before_page(&self, job: u32, drawn: usize) -> Result<(), PrintError> {
                self.seen.set(Some(job));
                if drawn == 1 {
                    // 失败前任务确实在队列里。
                    assert!(job_exists(job), "任务 {job} 应在队列里");
                    Err(PrintError::Spooler("测试注入的失败".into()))
                } else {
                    Ok(())
                }
            }
        }
        let hooks = FailOnSecondPage { seen: Cell::new(None) };
        let result = print_job(&pdf, &opts, Some(&out), &CancelFlag::new(), &hooks);
        let seen = hooks.seen;
        let job = seen.get().expect("没有开始任务");
        println!("任务 {job}：{result:?}");
        assert_eq!(result, Err(PrintError::Spooler("测试注入的失败".into())));
        let start = Instant::now();
        while job_exists(job) && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(200));
        }
        println!("任务从队列消失用时 {:?}", start.elapsed());
        assert!(!job_exists(job), "AbortDoc 之后任务 {job} 仍在队列里");
        std::thread::sleep(Duration::from_secs(3));
        assert!(!out.exists(), "AbortDoc 之后不应有输出文件");
    }

    /// `wait` 之内 `out` 是否成为能解析的 PDF（是则返回页数）；用来断言撤销后没有完整的输出。
    fn complete_outputs_after(out: &Path, wait: Duration) -> Option<usize> {
        let start = Instant::now();
        while start.elapsed() < wait {
            if let Ok(bytes) = std::fs::read(out) {
                if let Ok(doc) = lopdf::Document::load_mem(&bytes) {
                    return Some(doc.get_pages().len());
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        None
    }

    /// 打印中途撤销（任务表的超时就是这样撤销的）：第 1 页画完后设置撤销标志，
    /// 第 2 页开始前停下，返回 `Cancelled`，`AbortDoc` 丢弃整份文档，队列里没有它，也没有完整的输出文件。
    #[test]
    #[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
    fn cancel_between_pages_aborts_the_job() {
        setup();
        let _s = serial();
        let opts = PrintOptions {
            printer: Some(pdf_printer()),
            copies: 1,
            page_width_mm: 100.0,
            page_height_mm: 150.0,
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.pdf");
        struct CancelAfterFirstPage {
            cancel: CancelFlag,
            job: Cell<Option<u32>>,
        }
        impl JobHooks for CancelAfterFirstPage {
            fn before_page(&self, job: u32, drawn: usize) -> Result<(), PrintError> {
                self.job.set(Some(job));
                if drawn == 1 {
                    self.cancel.cancel();
                }
                Ok(())
            }
        }
        let cancel = CancelFlag::new();
        let hooks = CancelAfterFirstPage { cancel: cancel.clone(), job: Cell::new(None) };
        let result = print_job(&two_page_pdf(), &opts, Some(&out), &cancel, &hooks);
        let job = hooks.job.get().expect("没有开始任务");
        println!("任务 {job}：{result:?}");
        assert_eq!(result, Err(PrintError::Cancelled));
        let start = Instant::now();
        while job_exists(job) && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(!job_exists(job), "撤销之后任务 {job} 仍在队列里");
        let pages = complete_outputs_after(&out, Duration::from_secs(3));
        println!("输出文件：存在={}，可解析的页数={pages:?}", out.exists());
        assert_eq!(pages, None, "撤销之后不应有完整的输出文件");
    }

    /// 开始前就已撤销：不开始任务（钩子一次也没被调用），直接返回 `Cancelled`，没有输出文件。
    #[test]
    #[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
    fn cancelled_before_start_never_starts_a_job() {
        setup();
        let _s = serial();
        let opts = PrintOptions {
            printer: Some(pdf_printer()),
            copies: 1,
            page_width_mm: 100.0,
            page_height_mm: 150.0,
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.pdf");
        struct NoPageExpected(Cell<bool>);
        impl JobHooks for NoPageExpected {
            fn before_page(&self, _job: u32, _drawn: usize) -> Result<(), PrintError> {
                self.0.set(true);
                Ok(())
            }
        }
        let hooks = NoPageExpected(Cell::new(false));
        let cancel = CancelFlag::new();
        cancel.cancel();
        let result = print_job(&two_page_pdf(), &opts, Some(&out), &cancel, &hooks);
        println!("{result:?}");
        assert_eq!(result, Err(PrintError::Cancelled));
        assert!(!hooks.0.get(), "已撤销的任务不应开始画页");
        std::thread::sleep(Duration::from_secs(2));
        assert!(!out.exists(), "已撤销的任务不应有输出文件");
    }

    /// 等后台打印服务写完输出（最多 30 秒）。
    fn wait_for_output(path: &Path) -> Vec<u8> {
        let start = Instant::now();
        let mut last = None;
        while start.elapsed() < Duration::from_secs(30) {
            if let Ok(bytes) = std::fs::read(path) {
                if !bytes.is_empty() && last == Some(bytes.len()) && lopdf::Document::load_mem(&bytes).is_ok() {
                    return bytes;
                }
                last = Some(bytes.len());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("30 秒内没有得到输出文件 {}", path.display());
    }

    /// 用钩子强制重复遍数（份数为 1，不经过 DEVMODE 的份数改写）：把两页文档画两遍，输出 4 页，顺序 1,2,1,2。
    /// 不经钩子的真实路径（`Microsoft Print to PDF` 上多页多份就会走到）见集成测试
    /// `multi_page_copies_are_collated_by_us`。
    #[test]
    #[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
    fn repeated_copies_are_collated() {
        setup();
        let _s = serial();
        struct TwoRepeats;
        impl JobHooks for TwoRepeats {
            fn repeats(&self, computed: u32) -> u32 {
                assert_eq!(computed, 1, "份数为 1 时不应自己重复");
                2
            }
        }
        let opts = PrintOptions {
            printer: Some(pdf_printer()),
            copies: 1,
            page_width_mm: 100.0,
            page_height_mm: 150.0,
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.pdf");
        let job = print_job(&two_page_pdf(), &opts, Some(&out), &CancelFlag::new(), &TwoRepeats).unwrap().job_id;
        println!("任务号：{job}");
        let bytes = wait_for_output(&out);
        let doc = lopdf::Document::load_mem(&bytes).unwrap();
        // 每页的子路径数（m / re）：第 1 页一个方块，第 2 页两个（两个方块可能合成同一次填充，所以不数 f）。
        let fills: Vec<usize> = doc
            .page_iter()
            .map(|id| {
                doc.get_and_decode_page_content(id)
                    .unwrap()
                    .operations
                    .iter()
                    .filter(|op| matches!(op.operator.as_str(), "m" | "re"))
                    .count()
            })
            .collect();
        println!("每页子路径数：{fills:?}");
        assert_eq!(fills.len(), 4, "应输出 4 页");
        assert_eq!(fills[0], fills[2]);
        assert_eq!(fills[1], fills[3]);
        assert!(fills[0] < fills[1], "页序应为 1,2,1,2：{fills:?}");
    }
}
