#![cfg(windows)]

use prt_print::windows::spooler::{list, resolve};
use prt_print::PrintError;

#[test]
fn lists_printers_without_error() {
    let printers = list().expect("list 应成功");
    for p in &printers {
        println!("打印机：{:?} 默认={}", p.name, p.is_default);
        assert!(!p.name.is_empty());
    }
    assert!(printers.iter().filter(|p| p.is_default).count() <= 1);
}

#[test]
fn resolve_rejects_unknown_printer() {
    assert_eq!(
        resolve(Some("不存在的打印机-7f3a")),
        Err(PrintError::PrinterNotFound("不存在的打印机-7f3a".into()))
    );
}

#[test]
fn resolve_is_case_insensitive_and_returns_canonical_name() {
    let printers = list().unwrap();
    let Some(first) = printers.first() else {
        println!("本机没有打印机，跳过");
        return;
    };
    assert_eq!(resolve(Some(&first.name.to_uppercase())).unwrap(), first.name);
}

#[test]
fn resolve_blank_uses_default() {
    assert_eq!(resolve(Some("  ")), resolve(None));
}

#[test]
#[ignore]
fn print_to_pdf_printer_exists_on_dev_host() {
    let printers = list().unwrap();
    assert!(printers.iter().any(|p| p.name == "Microsoft Print to PDF"));
}
