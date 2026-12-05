//! Windows 出纸后端：通过 winspool / GDI 打印，PDFium 把 PDF 页面直接画到打印机的设备上下文。
//!
//! 流程（顺序是约定的一部分）：
//! 1. 解析打印机名（未知打印机在这里就失败，之后不碰任何 GDI）。
//! 2. 加载 PDFium，读出页数和每页尺寸（PDF 不可用时不产生打印任务）。
//! 3. 按打印选项准备 DEVMODE（自定义纸张、方向、份数），交驱动校正。
//! 4. 创建 DC，`StartDocW`，逐页 `StartPage` → `FPDF_RenderPage` → `EndPage`，最后 `EndDoc`。
//!    任何一步失败都 `AbortDoc`（见 [`gdi::Document`]），队列里不留半份文档。
//!
//! 页面按 1:1 物理尺寸从纸张物理左上角画起，任何情况下都不缩放（见 [`crate::placement`]）。
//!
//! PDFium 锁只在画每一页时持有（每页重新打开一次文档）：`StartPage` / `EndPage` / `EndDoc`
//! 可能因为后台打印服务或驱动变慢而阻塞，持锁跨越整份文档会让其他 PDFium 用户（如预览）一起等。
//! 代价是每页多一次从内存解析文档（只读交叉引用表，很快）。
//!
//! 需要用户选择输出文件的打印机（如 `Microsoft Print to PDF`）在 [`PrintBackend::print_pdf`]
//! 里会弹出系统的保存对话框，这是系统行为，不拦截。

pub mod gdi;
pub mod pdfium;
pub mod spooler;

use crate::placement::{page_rect, DeviceRect};
use crate::{PrintBackend, PrintError, PrintOptions, Printer};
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
    pub fn print_pdf_to_file(
        &self,
        pdf: &[u8],
        opts: &PrintOptions,
        output: &Path,
    ) -> Result<String, PrintError> {
        if !output.is_absolute() {
            return Err(PrintError::Io(format!("输出文件必须是绝对路径：{}", output.display())));
        }
        print_job(pdf, opts, Some(output), &|_, _| Ok(()))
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
        print_job(pdf, opts, None, &|_, _| Ok(()))
    }
}

/// 每页开始前的钩子：参数是任务号和已经画完的页数。只有测试用它注入失败。
type BeforePage<'a> = &'a dyn Fn(u32, usize) -> Result<(), PrintError>;

fn print_job(
    pdf: &[u8],
    opts: &PrintOptions,
    output: Option<&Path>,
    before_page: BeforePage<'_>,
) -> Result<String, PrintError> {
    let printer = spooler::resolve(opts.printer.as_deref())?;

    let lib = pdfium::shared()?;
    let sizes = lib.page_sizes_pt(pdf)?;

    let choice = spooler::devmode_for(&printer, opts)?;
    let repeats = if choice.copies_by_driver { 1 } else { spooler::clamp_copies(opts.copies) };

    let dc = gdi::PrinterDc::create(&printer, &choice.devmode)?;
    let geometry = dc.geometry()?;
    let rects: Vec<DeviceRect> = sizes.iter().map(|&s| page_rect(s, geometry)).collect();

    let doc = dc.start_doc(DOC_NAME, output)?;
    let mut drawn = 0;
    for _ in 0..repeats {
        for (index, rect) in rects.iter().enumerate() {
            before_page(doc.job_id(), drawn)?;
            let page = doc.start_page()?;
            render_page(lib, pdf, index, &dc, rect)?;
            page.finish()?;
            drawn += 1;
        }
    }
    Ok(doc.finish()?.to_string())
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
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_INVALID_PARAMETER;
    use windows::Win32::Graphics::Printing::{ClosePrinter, GetJobW, OpenPrinterW, PRINTER_HANDLE};

    const PRINTER: &str = "Microsoft Print to PDF";

    fn setup() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium/win-x64");
        let dir = dir.canonicalize().expect("找不到 vendor/pdfium/win-x64：请先运行 pnpm fetch:pdfium");
        std::env::set_var("PRT4WEB_PDFIUM_DIR", dir);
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

    /// 两页 100x150mm 的 PDF，每页一个黑色方块。
    fn two_page_pdf() -> Vec<u8> {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let kids: Vec<Object> = (0..2)
            .map(|_| {
                let content =
                    doc.add_object(Stream::new(dictionary! {}, b"0 g 28 340 57 57 re f".to_vec()));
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
        let printer = spooler::resolve(Some(PRINTER)).unwrap();
        assert_eq!(printer, PRINTER, "只允许打到 {PRINTER}");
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
        let seen = Cell::new(None);
        let result = print_job(&pdf, &opts, Some(&out), &|job, drawn| {
            seen.set(Some(job));
            if drawn == 1 {
                // 失败前任务确实在队列里。
                assert!(job_exists(job), "任务 {job} 应在队列里");
                Err(PrintError::Spooler("测试注入的失败".into()))
            } else {
                Ok(())
            }
        });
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
}
