//! 用法：pdfinfo file.pdf → 输出 `pages=1 size_mm=100.0x150.0`

use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("用法：pdfinfo <file.pdf>");
        return ExitCode::from(2);
    };
    match pdfinfo::inspect_file(&path) {
        Ok(info) => {
            println!("{info}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
