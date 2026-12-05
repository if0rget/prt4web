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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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
    /// 调用者通过 [`CancelFlag`] 撤销了任务（例如打印超时），后端在交给队列之前停下。
    Cancelled,
}

impl fmt::Display for PrintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrintError::Unsupported => write!(f, "当前系统暂不支持打印"),
            PrintError::NoPrinter => write!(f, "没有可用的打印机，也没有设置默认打印机"),
            PrintError::PrinterNotFound(name) => write!(f, "找不到打印机：{name}"),
            PrintError::Spooler(msg) => write!(f, "打印队列报错：{msg}"),
            PrintError::Io(msg) => write!(f, "打印时读写失败：{msg}"),
            PrintError::Cancelled => write!(f, "打印已撤销"),
        }
    }
}

impl std::error::Error for PrintError {}

/// 交给打印队列之后的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submitted {
    /// 队列里的任务号。
    pub job_id: String,
    /// 给用户看的提示，打印照常进行（例如打印机没有用请求的纸张）。
    pub warning: Option<String>,
}

/// 撤销标志：调用者（如任务表在打印超时时）设置，后端在能安全停下的地方检查。
/// 克隆出来的标志共享同一个状态。
#[derive(Debug, Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

pub trait PrintBackend: Send + Sync {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError>;
    /// 交给系统打印队列，返回队列里的任务号。返回成功只表示已入队，不表示纸已打出。
    fn print_pdf(&self, pdf: &[u8], opts: &PrintOptions) -> Result<String, PrintError>;

    /// 同 [`print_pdf`](PrintBackend::print_pdf)，但可以被撤销，并带回给用户看的提示。任务表只调用这个方法。
    ///
    /// 撤销是尽力而为：后端在能安全停下的地方检查 `cancel`，停下时返回 [`PrintError::Cancelled`]，
    /// 已经交给队列的部分不会收回。默认实现不检查撤销、没有提示，直接调用 `print_pdf`：
    /// CUPS 的 `lp` 一次就把整份文件交给队列，中间没有可以停下的地方（它有自己的时限）。
    /// Windows 后端在每页（和我们自己重复的每一份）开始前、以及结束文档前检查。
    fn submit(&self, pdf: &[u8], opts: &PrintOptions, cancel: &CancelFlag) -> Result<Submitted, PrintError> {
        let _ = cancel;
        self.print_pdf(pdf, opts).map(|job_id| Submitted { job_id, warning: None })
    }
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
