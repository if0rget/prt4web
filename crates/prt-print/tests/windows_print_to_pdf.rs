//! 真实 Windows 打印链路：PDFium 把 PDF 画到 `Microsoft Print to PDF` 的设备上下文，输出到临时目录。
//!
//! **安全**：本机可能接着真打印机。这里的每个测试都只用 `Microsoft Print to PDF`，并且一定给出输出文件
//! （`print_pdf_to_file`），不会弹保存对话框，也不会打到默认打印机。打印前用 [`pdf_printer`] 断言解析出的
//! 名字确实是它；唯一调用 `print_pdf` 的测试是“未知打印机被拒绝”，它在创建任何 DC 之前就失败。
//!
//! 运行：`scripts/win.sh cargo test -p prt-print --test windows_print_to_pdf -- --ignored --nocapture`
//! 本机只有一个打印队列和一个虚拟打印机，测试之间用文件内的互斥锁串行，不依赖 `--test-threads=1`。
//! 需要 `vendor/pdfium/win-x64/pdfium.dll`（`pnpm fetch:pdfium`）。
#![cfg(windows)]

use prt_print::windows::{pdfium, spooler};
use prt_print::{PrintBackend, PrintError, PrintOptions, WindowsBackend};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::Graphics::Printing::{
    ClosePrinter, OpenPrinterW, SetJobW, JOB_CONTROL_DELETE, PRINTER_HANDLE,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS};

const PRINTER: &str = "Microsoft Print to PDF";
const WAIT: Duration = Duration::from_secs(30);
const MM_PER_PT: f32 = 25.4 / 72.0;
/// 检查输出时的栅格化分辨率：10 像素/mm（254 dpi），位置精度 0.1 mm。
const PX_PER_MM: f32 = 10.0;

/// 串行化所有测试，并在第一次调用 `pdfium::shared()` 之前设好 dll 目录（`shared()` 会缓存第一次的结果）。
fn setup() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    static ENV: Once = Once::new();
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    ENV.call_once(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium/win-x64");
        let dir = dir.canonicalize().unwrap_or_else(|_| {
            panic!("找不到 {}：请先运行 pnpm fetch:pdfium", dir.display())
        });
        assert!(dir.join("pdfium.dll").is_file(), "{} 里没有 pdfium.dll", dir.display());
        // canonicalize 在 Windows 上给出 \\?\ 前缀的绝对路径，LoadLibraryExW 接受。
        std::env::set_var("PRT4WEB_PDFIUM_DIR", &dir);
    });
    guard
}

/// 安全闸：解析出的打印机必须正是 `Microsoft Print to PDF`，否则立刻失败，绝不打印。
fn pdf_printer() -> String {
    let name = spooler::resolve(Some(PRINTER)).expect("本机没有 Microsoft Print to PDF");
    assert_eq!(name, PRINTER, "解析出的打印机不是 {PRINTER}，拒绝打印");
    name
}

fn opts(width_mm: f32, height_mm: f32, copies: u32) -> PrintOptions {
    PrintOptions { printer: Some(pdf_printer()), copies, page_width_mm: width_mm, page_height_mm: height_mm }
}

fn template(json: &str) -> Vec<u8> {
    let t: prt_core::Template = serde_json::from_str(json).expect("模板 JSON 不对");
    prt_render::render_pdf(&t).expect("渲染模板失败")
}

struct Printed {
    _dir: tempfile::TempDir,
    bytes: Vec<u8>,
    /// 后端给出的提示（纸张与请求不同时有）。
    warning: Option<String>,
}

/// 打印到临时目录里的文件，并等到输出写完。
fn print(pdf: &[u8], opts: &PrintOptions) -> Printed {
    assert_eq!(opts.printer.as_deref(), Some(PRINTER), "测试只允许打到 {PRINTER}");
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.pdf");
    let submitted = WindowsBackend::new().print_pdf_to_file(pdf, opts, &out).expect("打印失败");
    println!("任务号：{}；提示：{:?}", submitted.job_id, submitted.warning);
    let bytes = wait_for_output(&out, &submitted.job_id);
    Printed { _dir: dir, bytes, warning: submitted.warning }
}

/// 后台打印服务在 `EndDoc` 之后才异步写文件：最多等 30 秒，直到文件非空、大小稳定且能解析成 PDF。
/// 超时时只取消我们自己的任务。
fn wait_for_output(path: &Path, job: &str) -> Vec<u8> {
    let start = Instant::now();
    let mut last_len = None;
    while start.elapsed() < WAIT {
        if let Ok(bytes) = std::fs::read(path) {
            if !bytes.is_empty() && last_len == Some(bytes.len()) && lopdf::Document::load_mem(&bytes).is_ok() {
                println!("输出就绪：{} 字节，用时 {:?}", bytes.len(), start.elapsed());
                return bytes;
            }
            last_len = Some(bytes.len());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    cancel_job(job);
    panic!("{} 秒内没有得到输出文件 {}（已取消任务 {job}）", WAIT.as_secs(), path.display());
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn cancel_job(job: &str) {
    let Ok(id) = job.parse::<u32>() else { return };
    let name = wide(PRINTER);
    let mut h = PRINTER_HANDLE::default();
    // SAFETY: name 以 NUL 结尾；h 是有效的输出指针。
    if unsafe { OpenPrinterW(PCWSTR(name.as_ptr()), &mut h, None) }.is_ok() {
        // SAFETY: h 有效；只删除我们自己的任务号。
        let ok = unsafe { SetJobW(h, id, 0, None, JOB_CONTROL_DELETE) };
        println!("取消任务 {id}：{}", ok.as_bool());
        // SAFETY: h 有效且只关闭一次。
        let _ = unsafe { ClosePrinter(h) };
    }
}

/// 每页的宽高（mm，来自 MediaBox / CropBox 之后 PDFium 给出的页面尺寸）。
fn page_sizes_mm(pdf: &[u8]) -> Vec<(f32, f32)> {
    pdfium::shared()
        .unwrap()
        .page_sizes_pt(pdf)
        .unwrap()
        .into_iter()
        .map(|(w, h)| (w * MM_PER_PT, h * MM_PER_PT))
        .collect()
}

/// 黑色像素的包围盒（mm）：(左, 上, 宽, 高)。
type Bbox = (f32, f32, f32, f32);

/// 用 PDFium 把输出的第 `index` 页画到内存位图里，找出黑色区域的包围盒。
fn black_bbox_mm(pdf: &[u8], index: usize) -> Option<Bbox> {
    let lib = pdfium::shared().unwrap();
    let guard = pdfium::lock();
    let doc = lib.open_document(&guard, pdf).unwrap();
    let page = doc.load_page(index).unwrap();
    let (w_pt, h_pt) = page.size_pt().unwrap();
    let w = (w_pt * MM_PER_PT * PX_PER_MM).round() as i32;
    let h = (h_pt * MM_PER_PT * PX_PER_MM).round() as i32;

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // 自上而下
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    // SAFETY: 标准的内存 DC + DIB 用法；所有句柄在本函数结束前释放。
    unsafe {
        let dc = CreateCompatibleDC(None);
        assert!(!dc.is_invalid());
        let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        let len = (w * h * 4) as usize;
        std::ptr::write_bytes(bits.cast::<u8>(), 0xFF, len); // 白底
        page.render_to_dc(dc.0, 0, 0, w, h, 0, 0);
        let _ = GdiFlush();
        let px = std::slice::from_raw_parts(bits.cast::<u8>(), len);
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, -1, -1);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                if px[i] < 128 && px[i + 1] < 128 && px[i + 2] < 128 {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
            }
        }
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(dc);
        (x1 >= 0).then(|| {
            (
                x0 as f32 / PX_PER_MM,
                y0 as f32 / PX_PER_MM,
                (x1 - x0 + 1) as f32 / PX_PER_MM,
                (y1 - y0 + 1) as f32 / PX_PER_MM,
            )
        })
    }
}

fn assert_bbox(got: Option<Bbox>, want: Bbox) {
    let got = got.expect("输出页上没有黑色区域");
    println!("黑色区域（mm）：左 {:.2} 上 {:.2} 宽 {:.2} 高 {:.2}；期望 {want:?}", got.0, got.1, got.2, got.3);
    for (g, w) in [(got.0, want.0), (got.1, want.1), (got.2, want.2), (got.3, want.3)] {
        assert!((g - w).abs() <= 1.0, "黑色区域 {got:?} 与期望 {want:?} 相差超过 1mm");
    }
}

fn assert_size_mm(got: (f32, f32), want: (f32, f32)) {
    assert!(
        (got.0 - want.0).abs() <= 1.0 && (got.1 - want.1).abs() <= 1.0,
        "页面 {:.2}x{:.2}mm，期望 {}x{}mm",
        got.0,
        got.1,
        want.0,
        want.1
    );
}

fn a4_template() -> Vec<u8> {
    template(
        r##"{"version":1,"page":{"width":210,"height":297},"items":[
            {"type":"text","x":20,"y":20,"width":170,"height":12,"text":"prt4web Windows 打印测试 收货人张三","fontSize":14},
            {"type":"barcode","x":20,"y":40,"width":30,"height":30,"format":"qrcode","value":"PRT-4WEB-A4"}
        ]}"##,
    )
}

/// 把几份 PDF 按顺序合成一份（每份的所有页依次排列）。
fn merge(pdfs: &[Vec<u8>]) -> Vec<u8> {
    use lopdf::{dictionary, Document, Object, ObjectId};
    let mut out = Document::with_version("1.7");
    let pages_id = out.new_object_id();
    let mut kids: Vec<Object> = Vec::new();
    for bytes in pdfs {
        let mut doc = Document::load_mem(bytes).unwrap();
        doc.renumber_objects_with(out.max_id + 1);
        out.max_id = doc.max_id;
        let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
        for (id, obj) in doc.objects {
            match obj.type_name().unwrap_or(b"") {
                b"Catalog" | b"Pages" => {}
                _ => {
                    out.objects.insert(id, obj);
                }
            }
        }
        for id in page_ids {
            let page = out.get_object_mut(id).unwrap().as_dict_mut().unwrap();
            page.set("Parent", pages_id);
            kids.push(id.into());
        }
    }
    let count = kids.len() as i64;
    out.objects.insert(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }.into(),
    );
    let catalog = out.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    out.trailer.set("Root", catalog);
    let mut buf = Vec::new();
    out.save_to(&mut buf).unwrap();
    buf
}

#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn a4_template_prints_one_page_at_a4() {
    let _g = setup();
    let out = print(&a4_template(), &opts(210.0, 297.0, 1));
    let sizes = page_sizes_mm(&out.bytes);
    println!("输出页：{sizes:?}；{}", pdfinfo::inspect_bytes(&out.bytes).unwrap());
    assert_eq!(sizes.len(), 1);
    assert_size_mm(sizes[0], (210.0, 297.0));
    assert_eq!(out.warning, None, "A4 用的就是请求的纸张，不应有提示");
}

fn print_fonts(label: &str, doc: &lopdf::Document, page_id: lopdf::ObjectId) -> usize {
    let fonts = doc.get_page_fonts(page_id).unwrap_or_default();
    for (name, font) in &fonts {
        let get = |k: &[u8]| font.get(k).and_then(|o| o.as_name()).map(String::from_utf8_lossy).ok();
        println!(
            "{label}字体 {}：Subtype={:?} BaseFont={:?}",
            String::from_utf8_lossy(name),
            get(b"Subtype"),
            get(b"BaseFont")
        );
    }
    println!("{label}字体数：{}", fonts.len());
    fonts.len()
}

/// 在一组资源字典里按名字找 XObject（按顺序找，先找到的算）。
fn find_xobject<'a>(
    doc: &'a lopdf::Document,
    resources: &[&'a lopdf::Dictionary],
    name: &[u8],
) -> Option<&'a lopdf::Stream> {
    resources.iter().find_map(|res| {
        let xobjects = res.get(b"XObject").ok()?;
        let xobjects = doc.dereference(xobjects).ok()?.1.as_dict().ok()?;
        let obj = xobjects.get(name).ok()?;
        doc.dereference(obj).ok()?.1.as_stream().ok()
    })
}

/// 统计一段内容流里的位图：内嵌图片（BI）和 Image XObject，并递归进 Form XObject（任意层）。
/// 同时累计所有层的操作符次数到 `ops`。
fn bitmaps_in(
    doc: &lopdf::Document,
    content: &[u8],
    resources: &[&lopdf::Dictionary],
    depth: u32,
    ops: &mut std::collections::BTreeMap<String, usize>,
) -> usize {
    assert!(depth < 16, "Form XObject 嵌套过深");
    let content = lopdf::content::Content::decode(content).expect("内容流无法解析");
    let mut bitmaps = 0;
    for op in &content.operations {
        *ops.entry(op.operator.clone()).or_default() += 1;
        match op.operator.as_str() {
            "BI" => bitmaps += 1,
            "Do" => {
                let name = op.operands.first().and_then(|o| o.as_name().ok()).expect("Do 没有名字");
                let xobj = find_xobject(doc, resources, name).expect("Do 引用的 XObject 不存在");
                let subtype = xobj.dict.get(b"Subtype").and_then(|o| o.as_name()).unwrap_or(b"");
                match subtype {
                    b"Image" => bitmaps += 1,
                    b"Form" => {
                        let mut inner: Vec<&lopdf::Dictionary> = Vec::new();
                        if let Some(r) = xobj
                            .dict
                            .get(b"Resources")
                            .ok()
                            .and_then(|r| doc.dereference(r).ok())
                            .and_then(|(_, r)| r.as_dict().ok())
                        {
                            inner.push(r);
                        }
                        inner.extend_from_slice(resources);
                        let bytes = xobj.decompressed_content().unwrap_or_else(|_| xobj.content.clone());
                        bitmaps += bitmaps_in(doc, &bytes, &inner, depth + 1, ops);
                    }
                    other => panic!("未知的 XObject 类型 {}", String::from_utf8_lossy(other)),
                }
            }
            _ => {}
        }
    }
    bitmaps
}

/// 原计划是 `output_keeps_text_as_text`（断言输出里有字体资源）。实测 PDFium 默认把文字画成字形轮廓（路径），
/// `Microsoft Print to PDF` 的输出里没有任何字体资源，这一点已被接受（见 docs/findings/windows-printing.md）。
/// 这里断言：页面和所有层级的 Form XObject 里都没有位图，有矢量填充，文字区域确实画出了内容。
#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn output_is_vector_not_bitmap() {
    let _g = setup();
    let pdf = a4_template();
    let input = lopdf::Document::load_mem(&pdf).unwrap();
    print_fonts("输入", &input, input.page_iter().next().unwrap());

    let out = print(&pdf, &opts(210.0, 297.0, 1));
    let doc = lopdf::Document::load_mem(&out.bytes).unwrap();
    let page_id = doc.page_iter().next().unwrap();
    let fonts = print_fonts("输出", &doc, page_id);
    let (own, inherited) = doc.get_page_resources(page_id).unwrap();
    let mut resources: Vec<&lopdf::Dictionary> = own.into_iter().collect();
    resources.extend(inherited.iter().filter_map(|id| doc.get_dictionary(*id).ok()));
    let content = doc.get_page_content(page_id);
    let mut ops = std::collections::BTreeMap::<String, usize>::new();
    let bitmaps = bitmaps_in(&doc, &content, &resources, 0, &mut ops);
    println!("输出：{} 字节，位图 {bitmaps} 个，内容流操作符（含所有 Form XObject）{ops:?}", out.bytes.len());

    assert_eq!(bitmaps, 0, "输出里有位图");
    let fills = ["f", "f*", "F", "B", "B*"].iter().filter_map(|k| ops.get(*k)).sum::<usize>();
    let text_ops = ["Tj", "TJ", "'", "\""].iter().filter_map(|k| ops.get(*k)).sum::<usize>();
    println!("填充操作 {fills} 个，文字操作 {text_ops} 个，字体 {fonts} 个");
    assert!(fills + text_ops > 0, "输出页面上没有矢量内容");
    // 文字框在 y=20..32mm，二维码从 y=40mm 开始：黑色区域的上沿落在文字框里，说明文字确实画出来了。
    let bbox = black_bbox_mm(&out.bytes, 0).expect("输出页上没有黑色内容");
    println!("黑色区域（mm）：{bbox:?}");
    assert!(bbox.1 >= 19.0 && bbox.1 < 32.0, "文字没有画出来：{bbox:?}");
    assert!((bbox.0 - 20.0).abs() <= 1.0, "左边距不对：{bbox:?}");
}

#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn position_is_preserved() {
    let _g = setup();
    let pdf = template(
        r##"{"version":1,"page":{"width":210,"height":297},"items":[
            {"type":"rect","x":20,"y":30,"width":40,"height":10,"strokeWidth":0,"fill":"#000000"}
        ]}"##,
    );
    println!("输入：");
    assert_bbox(black_bbox_mm(&pdf, 0), (20.0, 30.0, 40.0, 10.0));
    let out = print(&pdf, &opts(210.0, 297.0, 1));
    println!("输出：");
    assert_bbox(black_bbox_mm(&out.bytes, 0), (20.0, 30.0, 40.0, 10.0));
}

#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn landscape_a4_prints_landscape() {
    let _g = setup();
    let pdf = template(
        r##"{"version":1,"page":{"width":210,"height":297,"orientation":"landscape"},"items":[
            {"type":"rect","x":20,"y":30,"width":40,"height":10,"strokeWidth":0,"fill":"#000000"}
        ]}"##,
    );
    let o = opts(297.0, 210.0, 1);
    let out = print(&pdf, &o);
    let sizes = page_sizes_mm(&out.bytes);
    println!("输出页：{sizes:?}");
    assert_eq!(sizes.len(), 1);
    assert!(sizes[0].0 > sizes[0].1, "横向输出应宽大于高：{sizes:?}");
    assert_size_mm(sizes[0], (297.0, 210.0));
    assert_bbox(black_bbox_mm(&out.bytes, 0), (20.0, 30.0, 40.0, 10.0));
    assert_eq!(out.warning, None, "横向 A4 用的就是请求的纸张，不应有提示");
}

#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn custom_size_is_not_scaled() {
    let _g = setup();
    let pdf = template(
        r##"{"version":1,"page":{"width":100,"height":150},"items":[
            {"type":"rect","x":10,"y":10,"width":20,"height":20,"strokeWidth":0,"fill":"#000000"}
        ]}"##,
    );
    let o = opts(100.0, 150.0, 1);
    let choice = spooler::devmode_for(PRINTER, &o).unwrap();
    println!(
        "custom_size_accepted={}；驱动给出的纸张 {:.1}x{:.1}mm；驱动处理份数={}",
        choice.custom_size_accepted, choice.paper_mm.0, choice.paper_mm.1, choice.copies_by_driver
    );
    println!("设备参数：{:?}", spooler::device_info(PRINTER, &choice.devmode).unwrap());
    let out = print(&pdf, &o);
    let sizes = page_sizes_mm(&out.bytes);
    println!("输出页：{sizes:?}");
    assert_eq!(sizes.len(), 1);
    assert_size_mm(sizes[0], choice.paper_mm);
    assert_bbox(black_bbox_mm(&out.bytes, 0), (10.0, 10.0, 20.0, 20.0));
    // Microsoft Print to PDF 不接受自定义纸张，退回它的默认纸张（开发机上是 A4，CI 的美国区域 runner 上可能是 Letter）：
    // 这件事必须报告出来，不能悄悄地“成功”。
    assert!(!choice.custom_size_accepted, "这台虚拟打印机预期不接受 100x150mm");
    let warning = out.warning.as_deref().expect("纸张与请求不同，应有提示");
    assert!(warning.contains("100.0×150.0 mm"), "{warning}");
    let used = format!("{:.1}×{:.1} mm", choice.paper_mm.0, choice.paper_mm.1);
    assert!(warning.contains(&used), "提示里应有实际纸张 {used}：{warning}");
    assert!(warning.contains("1:1"), "{warning}");
}

#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn three_pages_print_three_pages() {
    let _g = setup();
    // 每页的方块位置不同，用来确认页序。
    let pages: Vec<Vec<u8>> = (0..3)
        .map(|i| {
            template(&format!(
                r##"{{"version":1,"page":{{"width":210,"height":297}},"items":[
                    {{"type":"rect","x":20,"y":{},"width":20,"height":20,"strokeWidth":0,"fill":"#000000"}}
                ]}}"##,
                20 + 50 * i
            ))
        })
        .collect();
    let pdf = merge(&pages);
    assert_eq!(page_sizes_mm(&pdf).len(), 3, "合成的输入应有 3 页");
    let out = print(&pdf, &opts(210.0, 297.0, 1));
    let sizes = page_sizes_mm(&out.bytes);
    println!("输出页：{sizes:?}");
    assert_eq!(sizes.len(), 3);
    for i in 0..3 {
        assert_bbox(black_bbox_mm(&out.bytes, i), (20.0, 20.0 + 50.0 * i as f32, 20.0, 20.0));
    }
}

#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn two_copies() {
    let _g = setup();
    let o = opts(210.0, 297.0, 2);
    let choice = spooler::devmode_for(PRINTER, &o).unwrap();
    println!("驱动保留份数={}，逐份={}", choice.copies_by_driver, choice.collate_by_driver);
    let out = print(&a4_template(), &o);
    let n = page_sizes_mm(&out.bytes).len();
    println!("输出页数：{n}");
    assert_eq!(n, 2);
}

/// 多页多份的真实路径（不用任何钩子）：`Microsoft Print to PDF` 保留 dmCopies 但不保留逐份，
/// 所以由我们把份数改成 1、重新校正，再把整份文档画两遍。必须正好 4 页，顺序 a,b,a,b。
#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn multi_page_copies_are_collated_by_us() {
    let _g = setup();
    let page = |y: u32| {
        template(&format!(
            r##"{{"version":1,"page":{{"width":210,"height":297}},"items":[
                {{"type":"rect","x":20,"y":{y},"width":20,"height":20,"strokeWidth":0,"fill":"#000000"}}
            ]}}"##
        ))
    };
    let pdf = merge(&[page(20), page(70)]);
    let o = opts(210.0, 297.0, 2);
    let choice = spooler::devmode_for(PRINTER, &o).unwrap();
    println!("驱动保留份数={}，逐份={}", choice.copies_by_driver, choice.collate_by_driver);
    assert!(
        choice.copies_by_driver && !choice.collate_by_driver,
        "本测试假定这台打印机保留份数但不保留逐份（这样才会走“我们自己重复”）"
    );
    let out = print(&pdf, &o);
    let sizes = page_sizes_mm(&out.bytes);
    println!("输出页：{sizes:?}");
    assert_eq!(sizes.len(), 4, "两页两份应正好 4 页（不是 2 页，也不是 8 页）");
    for (i, y) in [20.0, 70.0, 20.0, 70.0].into_iter().enumerate() {
        assert_bbox(black_bbox_mm(&out.bytes, i), (20.0, y, 20.0, 20.0));
    }
}

#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn unknown_printer_is_rejected_before_any_gdi_call() {
    let _g = setup();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.pdf");
    let o = PrintOptions {
        printer: Some("不存在-7f3a".into()),
        copies: 1,
        page_width_mm: 210.0,
        page_height_mm: 297.0,
    };
    let before = gdi_objects();
    assert_eq!(
        WindowsBackend::new().print_pdf(&a4_template(), &o),
        Err(PrintError::PrinterNotFound("不存在-7f3a".into()))
    );
    assert_eq!(
        WindowsBackend::new().print_pdf_to_file(&a4_template(), &o, &out),
        Err(PrintError::PrinterNotFound("不存在-7f3a".into()))
    );
    assert_eq!(gdi_objects(), before, "拒绝之前不应创建任何 GDI 对象");
    std::thread::sleep(Duration::from_secs(1));
    assert!(!out.exists(), "不应产生输出文件");
}

#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn garbage_pdf_is_rejected_before_any_job() {
    let _g = setup();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.pdf");
    let o = opts(210.0, 297.0, 1);
    match WindowsBackend::new().print_pdf_to_file(b"not a pdf", &o, &out) {
        Err(PrintError::Io(m)) => println!("拒绝：{m}"),
        other => panic!("期望 Io 错误，得到 {other:?}"),
    }
    std::thread::sleep(Duration::from_secs(2));
    assert!(!out.exists(), "不应产生输出文件");
}

fn gdi_objects() -> u32 {
    // SAFETY: 查询本进程的 GDI 对象数，没有副作用。
    unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) }
}

#[test]
#[ignore = "需要 Windows 的 Microsoft Print to PDF 和 vendor/pdfium"]
fn no_gdi_handle_leak() {
    let _g = setup();
    let pdf = template(
        r##"{"version":1,"page":{"width":100,"height":150},"items":[
            {"type":"text","x":10,"y":10,"width":80,"height":12,"text":"句柄泄漏测试","fontSize":14},
            {"type":"rect","x":10,"y":30,"width":20,"height":20,"strokeWidth":0,"fill":"#000000"}
        ]}"##,
    );
    let o = opts(100.0, 150.0, 1);
    // 先打一次，让 PDFium、字体缓存等一次性的分配发生在计数之前。
    drop(print(&pdf, &o));
    let before = gdi_objects();
    let start = Instant::now();
    for _ in 0..50 {
        drop(print(&pdf, &o));
    }
    let after = gdi_objects();
    println!("GDI 对象：前 {before}，50 次之后 {after}，用时 {:?}", start.elapsed());
    assert!(after <= before + 5, "GDI 对象从 {before} 增加到 {after}");
}
