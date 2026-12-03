//! 用法：pdfinfo file.pdf → 输出 `pages=1 size_mm=100.0x150.0`

use lopdf::{Document, Object};
use std::process::ExitCode;

const MM_PER_PT: f32 = 25.4 / 72.0;

fn run(path: &str) -> Result<String, String> {
    let doc = Document::load(path).map_err(|e| format!("无法读取 {path}：{e}"))?;
    let pages = doc.get_pages();
    let first = *pages.values().next().ok_or("PDF 没有页面")?;
    let page = doc.get_dictionary(first).map_err(|e| e.to_string())?;
    let mb = page
        .get(b"MediaBox")
        .and_then(Object::as_array)
        .map_err(|_| "第一页没有 MediaBox".to_string())?;
    let n = |i: usize| {
        mb.get(i)
            .and_then(|o| o.as_float().ok())
            .ok_or_else(|| "MediaBox 格式不正确".to_string())
    };
    let (w, h) = ((n(2)? - n(0)?) * MM_PER_PT, (n(3)? - n(1)?) * MM_PER_PT);
    Ok(format!("pages={} size_mm={:.1}x{:.1}", pages.len(), w, h))
}

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("用法：pdfinfo <file.pdf>");
        return ExitCode::from(2);
    };
    match run(&path) {
        Ok(s) => {
            println!("{s}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
