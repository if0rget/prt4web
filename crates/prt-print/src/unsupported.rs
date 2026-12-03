use crate::{PrintBackend, PrintError, PrintOptions, Printer};

/// 未实现的平台：所有操作都返回 `Unsupported`。
pub struct UnsupportedBackend;

impl PrintBackend for UnsupportedBackend {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError> {
        Err(PrintError::Unsupported)
    }

    fn print_pdf(&self, _pdf: &[u8], _opts: &PrintOptions) -> Result<String, PrintError> {
        Err(PrintError::Unsupported)
    }
}
