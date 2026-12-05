//! 枚举本机和已连接的网络打印机（只读，不打开任何打印机）。

use crate::{PrintError, Printer};
use windows::core::{Error, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER};
use windows::Win32::Graphics::Printing::{
    EnumPrintersW, GetDefaultPrinterW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL,
    PRINTER_INFO_4W,
};

/// 打印机列表在两次调用之间可能变化，缓冲区不够时最多重试的次数。
const MAX_ATTEMPTS: usize = 5;

fn spooler_err(what: &str, e: &Error) -> PrintError {
    PrintError::Spooler(format!("{what}：{}", e.message()))
}

/// 读取以 NUL 结尾的 UTF-16 字符串；空指针得到空串。
///
/// # Safety
/// `p` 为空，或指向以 NUL 结尾且有效的 UTF-16 数据。
unsafe fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: 由调用者保证。
    unsafe { p.to_string().unwrap_or_else(|_| String::from_utf16_lossy(p.as_wide())) }
}

fn default_printer() -> Result<Option<String>, PrintError> {
    let mut len: u32 = 0;
    for _ in 0..MAX_ATTEMPTS {
        // u16 缓冲区；len 为 0 时传空指针只查询所需长度（单位：字符，含结尾 NUL）。
        let mut buf = vec![0u16; len as usize];
        let ptr = if buf.is_empty() {
            None
        } else {
            Some(PWSTR(buf.as_mut_ptr()))
        };
        // SAFETY: ptr 要么为空且 len 为 0，要么指向 len 个 u16 的可写缓冲区。
        let ok = unsafe { GetDefaultPrinterW(ptr, &mut len) };
        if ok.as_bool() {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return Ok(Some(String::from_utf16_lossy(&buf[..n])));
        }
        let err = Error::from_thread();
        if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
            return Ok(None);
        }
        if err.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() {
            return Err(spooler_err("查询默认打印机失败", &err));
        }
    }
    Err(PrintError::Spooler("查询默认打印机失败：缓冲区大小一直在变".into()))
}

fn enum_names() -> Result<Vec<String>, PrintError> {
    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let mut needed: u32 = 0;
    for _ in 0..MAX_ATTEMPTS {
        // 用 u64 做底层存储，保证 PRINTER_INFO_4W（含指针）对齐。
        let mut store = vec![0u64; (needed as usize).div_ceil(8)];
        let bytes: &mut [u8] = {
            // SAFETY: 把 u64 切片按字节重新解释，长度与对齐都满足 u8。
            unsafe {
                std::slice::from_raw_parts_mut(store.as_mut_ptr().cast::<u8>(), store.len() * 8)
            }
        };
        let cap = needed;
        let mut returned: u32 = 0;
        // SAFETY: bytes 是有效可写缓冲区；needed / returned 是有效的输出指针。
        let res = unsafe {
            EnumPrintersW(
                flags,
                PCWSTR::null(),
                4,
                if cap == 0 { None } else { Some(&mut bytes[..cap as usize]) },
                &mut needed,
                &mut returned,
            )
        };
        match res {
            Ok(()) => {
                let infos = store.as_ptr().cast::<PRINTER_INFO_4W>();
                let mut names = Vec::with_capacity(returned as usize);
                for i in 0..returned as usize {
                    // SAFETY: 系统在缓冲区里写入了 returned 个 PRINTER_INFO_4W，
                    // 其字符串指针指向同一缓冲区内的 NUL 结尾 UTF-16 数据，store 仍存活。
                    let name = unsafe { pwstr_to_string((*infos.add(i)).pPrinterName) };
                    if !name.is_empty() {
                        names.push(name);
                    }
                }
                return Ok(names);
            }
            Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => continue,
            Err(e) => return Err(spooler_err("枚举打印机失败", &e)),
        }
    }
    Err(PrintError::Spooler("枚举打印机失败：缓冲区大小一直在变".into()))
}

/// 本机和已连接的网络打印机；没有默认打印机时所有项的 `is_default` 都是 false。
pub fn list() -> Result<Vec<Printer>, PrintError> {
    let default = default_printer()?;
    let names = enum_names()?;
    Ok(names
        .into_iter()
        .map(|name| {
            let is_default = default.as_deref() == Some(name.as_str());
            Printer { name, is_default }
        })
        .collect())
}

/// 把用户给的名字变成列表里的规范名字。`None` 或空白取默认打印机。
/// 之后所有打开打印机的调用都必须先过这一关。
pub fn resolve(name: Option<&str>) -> Result<String, PrintError> {
    let printers = list()?;
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        None => printers
            .into_iter()
            .find(|p| p.is_default)
            .map(|p| p.name)
            .ok_or(PrintError::NoPrinter),
        Some(n) => {
            let lower = n.to_lowercase();
            printers
                .into_iter()
                .find(|p| p.name.to_lowercase() == lower)
                .map(|p| p.name)
                .ok_or_else(|| PrintError::PrinterNotFound(n.to_string()))
        }
    }
}
