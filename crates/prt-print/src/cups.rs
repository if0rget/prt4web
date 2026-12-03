//! 基于 CUPS 命令行（`lpstat`、`lp`）的出纸后端。

use crate::{CommandRunner, PrintBackend, PrintError, PrintOptions, Printer};
use std::io::{self, Write};
use std::time::Duration;

/// `lpstat` 的时限。
pub const LPSTAT_TIMEOUT: Duration = Duration::from_secs(15);
/// `lp` 的时限（要把整份 PDF 拷进队列）。
pub const LP_TIMEOUT: Duration = Duration::from_secs(60);

pub struct CupsBackend {
    runner: Box<dyn CommandRunner>,
}

impl CupsBackend {
    pub fn new(runner: Box<dyn CommandRunner>) -> Self {
        Self { runner }
    }

    fn default_printer(&self) -> Option<String> {
        let out = self.runner.run("lpstat", &["-d".to_string()], LPSTAT_TIMEOUT).ok()?;
        if out.status != 0 {
            return None;
        }
        out.stdout
            .lines()
            .find_map(|l| l.trim().strip_prefix("system default destination:"))
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
    }
}

impl PrintBackend for CupsBackend {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError> {
        let out = match self.runner.run("lpstat", &["-e".to_string()], LPSTAT_TIMEOUT) {
            Ok(o) => o,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(command_error(e)),
        };
        if out.status != 0 {
            return Err(PrintError::Spooler(out.stderr.trim().to_string()));
        }
        let default = self.default_printer();
        Ok(out
            .stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|name| Printer {
                name: name.to_string(),
                is_default: default.as_deref() == Some(name),
            })
            .collect())
    }

    fn print_pdf(&self, pdf: &[u8], opts: &PrintOptions) -> Result<String, PrintError> {
        let printers = self.list_printers()?;
        let name = match &opts.printer {
            Some(n) => n.clone(),
            None => printers
                .iter()
                .find(|p| p.is_default)
                .map(|p| p.name.clone())
                .ok_or(PrintError::NoPrinter)?,
        };
        if !printers.iter().any(|p| p.name == name) {
            return Err(PrintError::PrinterNotFound(name));
        }
        let copies = opts.copies.clamp(1, 999);

        let mut file = tempfile::Builder::new()
            .prefix("prt4web-")
            .suffix(".pdf")
            .tempfile()
            .map_err(|e| PrintError::Io(e.to_string()))?;
        file.write_all(pdf)
            .and_then(|_| file.flush())
            .map_err(|e| PrintError::Io(e.to_string()))?;
        let path = file.path().to_string_lossy().into_owned();

        let args = vec![
            "-d".to_string(),
            name,
            "-n".to_string(),
            copies.to_string(),
            "-o".to_string(),
            format!("media=Custom.{:.1}x{:.1}mm", opts.page_width_mm, opts.page_height_mm),
            "--".to_string(),
            path,
        ];
        let result = self.runner.run("lp", &args, LP_TIMEOUT);
        drop(file); // lp 已把文件拷进队列，删除临时文件
        let out = result.map_err(command_error)?;
        if out.status != 0 {
            return Err(PrintError::Spooler(out.stderr.trim().to_string()));
        }
        parse_request_id(&out.stdout)
            .ok_or_else(|| PrintError::Spooler(format!("无法识别 lp 的输出：{}", out.stdout.trim())))
    }
}

/// 命令没能正常执行：超时算打印队列的问题，其他算读写失败。
fn command_error(e: io::Error) -> PrintError {
    if e.kind() == io::ErrorKind::TimedOut {
        PrintError::Spooler(format!("打印队列命令超时：{e}"))
    } else {
        PrintError::Io(e.to_string())
    }
}

fn parse_request_id(stdout: &str) -> Option<String> {
    let rest = stdout.split("request id is ").nth(1)?;
    rest.split_whitespace().next().map(String::from)
}
