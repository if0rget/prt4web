//! 真实 CUPS 链路：需要运行中的 cupsd 和 cups-pdf 的虚拟打印机 `PDF`，并且 `PDF` 是默认打印机
//! （CI 里用 `lpadmin -d PDF` 设置）。默认不运行：`cargo test -p prt-print -- --ignored --nocapture`。
//!
//! cups-pdf 的输出目录默认是 `~/PDF`，可以用环境变量 `PRT_CUPS_PDF_DIR` 指定。
#![cfg(target_os = "linux")]

use prt_print::{default_backend, PrintOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const WAIT: Duration = Duration::from_secs(60);

fn output_dir() -> PathBuf {
    match std::env::var_os("PRT_CUPS_PDF_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").expect("没有 HOME")).join("PDF"),
    }
}

/// 目录里修改时间不早于 `since` 的 PDF 文件。
fn new_pdfs(dir: &Path, since: SystemTime) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pdf")))
        .filter(|p| {
            std::fs::metadata(p)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= since)
        })
        .collect()
}

fn template_100x150() -> prt_core::Template {
    serde_json::from_str(
        r##"{"version":1,"page":{"width":100,"height":150},"items":[
            {"type":"rect","x":2,"y":2,"width":96,"height":146,"strokeWidth":0.5},
            {"type":"text","x":10,"y":10,"width":80,"height":12,"text":"prt4web CUPS 测试 收货人张三","fontSize":14},
            {"type":"barcode","x":10,"y":30,"width":80,"height":20,"format":"code128","value":"PRT-4WEB-001"}
        ]}"##,
    )
    .unwrap()
}

#[test]
#[ignore = "需要 cupsd 和 cups-pdf（CI 的 Ubuntu 任务里运行）"]
fn prints_template_pdf_through_cups_pdf() {
    let backend = default_backend();

    let printers = backend.list_printers().expect("列出打印机失败");
    println!("打印机：{printers:?}");
    let pdf_printer = printers
        .iter()
        .find(|p| p.name == "PDF")
        .expect("打印机列表里没有 cups-pdf 的 PDF");
    assert!(pdf_printer.is_default, "PDF 应被识别为默认打印机");

    let pdf = prt_render::render_pdf(&template_100x150()).expect("渲染模板失败");
    let sent = pdfinfo::inspect_bytes(&pdf).unwrap();
    println!("交给 CUPS 的 PDF：{sent}，{} 字节", pdf.len());

    let dir = output_dir();
    let since = SystemTime::now() - Duration::from_secs(2);
    let opts = PrintOptions {
        printer: None, // 走默认打印机识别
        copies: 1,
        page_width_mm: 100.0,
        page_height_mm: 150.0,
    };
    let job = backend.print_pdf(&pdf, &opts).expect("交给打印队列失败");
    println!("CUPS 任务号：{job}");
    assert!(job.starts_with("PDF-"), "任务号 {job}");

    let deadline = Instant::now() + WAIT;
    let file = loop {
        if let Some(f) = new_pdfs(&dir, since).into_iter().next() {
            break f;
        }
        assert!(
            Instant::now() < deadline,
            "{} 秒内 {} 下没有出现 PDF",
            WAIT.as_secs(),
            dir.display()
        );
        std::thread::sleep(Duration::from_millis(500));
    };
    // cups-pdf 写完才改名或关闭文件；等大小稳定再读。
    let mut size = 0;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let now = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        if now > 0 && now == size {
            break;
        }
        size = now;
        assert!(Instant::now() < deadline, "{} 一直在变化", file.display());
    }

    let info = pdfinfo::inspect_file(file.to_str().unwrap()).expect("读取 cups-pdf 输出失败");
    println!("cups-pdf 输出：{}，{info}，{size} 字节", file.display());
    assert_eq!(info.pages, 1, "页数");
    let off_by = (info.width_mm - 100.0).abs().max((info.height_mm - 150.0).abs());
    println!("纸张尺寸与 100x150 mm 相差 {off_by:.2} mm");
    assert!(off_by <= 1.0, "cups-pdf 输出的纸张是 {info}，期望 100x150 mm");
}
