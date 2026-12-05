//! 出纸后端：列出打印机，并把 PDF 交给系统打印队列。

#[cfg(unix)]
pub mod cups;
pub mod placement;
pub mod runner;
pub mod unsupported;
#[cfg(windows)]
pub mod windows;

use serde::Serialize;
use std::fmt;

#[cfg(unix)]
pub use cups::CupsBackend;
pub use runner::{CommandRunner, Output, SystemRunner};
pub use unsupported::UnsupportedBackend;
#[cfg(windows)]
pub use windows::WindowsBackend;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Printer {
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrintOptions {
    pub printer: Option<String>,
    pub copies: u32,
    pub page_width_mm: f32,
    pub page_height_mm: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintError {
    Unsupported,
    NoPrinter,
    PrinterNotFound(String),
    Spooler(String),
    Io(String),
}

impl fmt::Display for PrintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrintError::Unsupported => write!(f, "当前系统暂不支持打印"),
            PrintError::NoPrinter => write!(f, "没有可用的打印机，也没有设置默认打印机"),
            PrintError::PrinterNotFound(name) => write!(f, "找不到打印机：{name}"),
            PrintError::Spooler(msg) => write!(f, "打印队列报错：{msg}"),
            PrintError::Io(msg) => write!(f, "打印时读写失败：{msg}"),
        }
    }
}

impl std::error::Error for PrintError {}

pub trait PrintBackend: Send + Sync {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError>;
    /// 交给系统打印队列，返回队列里的任务号。返回成功只表示已入队，不表示纸已打出。
    fn print_pdf(&self, pdf: &[u8], opts: &PrintOptions) -> Result<String, PrintError>;
}

#[cfg(unix)]
pub fn default_backend() -> Box<dyn PrintBackend> {
    Box::new(CupsBackend::new(Box::new(SystemRunner)))
}

#[cfg(windows)]
pub fn default_backend() -> Box<dyn PrintBackend> {
    Box::new(WindowsBackend::new())
}

#[cfg(not(any(unix, windows)))]
pub fn default_backend() -> Box<dyn PrintBackend> {
    Box::new(UnsupportedBackend)
}
