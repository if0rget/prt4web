//! Windows 出纸后端：通过 winspool / GDI 打印。

pub mod pdfium;
pub mod spooler;

use crate::{PrintBackend, PrintError, PrintOptions, Printer};

pub struct WindowsBackend;

impl WindowsBackend {
    pub fn new() -> Self {
        WindowsBackend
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

    fn print_pdf(&self, _pdf: &[u8], _opts: &PrintOptions) -> Result<String, PrintError> {
        Err(PrintError::Unsupported)
    }
}
