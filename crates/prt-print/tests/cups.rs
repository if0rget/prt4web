#![cfg(unix)]

use prt_print::{
    CommandRunner, CupsBackend, Output, PrintBackend, PrintError, PrintOptions, Printer,
};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Call = (String, Vec<String>, Duration);
type Seen = Option<(bool, Vec<u8>)>;
type Hook = Box<dyn Fn(&[String]) + Send + Sync>;

/// 记录调用，并按程序名返回预设输出。
#[derive(Clone, Default)]
struct FakeRunner {
    replies: Arc<Mutex<HashMap<String, io::Result<Output>>>>,
    calls: Arc<Mutex<Vec<Call>>>,
    on_lp: Arc<Mutex<Option<Hook>>>,
}

fn ok(stdout: &str) -> io::Result<Output> {
    Ok(Output { status: 0, stdout: stdout.into(), stderr: String::new() })
}

impl FakeRunner {
    fn reply(self, program: &str, r: io::Result<Output>) -> Self {
        self.replies.lock().unwrap().insert(program.into(), r);
        self
    }
    fn lpstat(self, e: &str, d: &str) -> Self {
        // 同一个程序名 lpstat，按参数区分 -e / -d
        self.reply("lpstat -e", ok(e)).reply("lpstat -d", ok(d))
    }
    fn calls_to(&self, program: &str) -> Vec<Vec<String>> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _, _)| p == program)
            .map(|(_, a, _)| a.clone())
            .collect()
    }
    fn backend(&self) -> CupsBackend {
        CupsBackend::new(Box::new(self.clone()))
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, program: &str, args: &[String], timeout: Duration) -> io::Result<Output> {
        self.calls.lock().unwrap().push((program.into(), args.to_vec(), timeout));
        if program == "lp" {
            if let Some(h) = self.on_lp.lock().unwrap().as_ref() {
                h(args);
            }
        }
        let key = if program == "lpstat" {
            format!("lpstat {}", args.join(" "))
        } else {
            program.to_string()
        };
        match self.replies.lock().unwrap().get(&key) {
            Some(Ok(o)) => Ok(o.clone()),
            Some(Err(e)) => Err(io::Error::new(e.kind(), "fake")),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "no reply")),
        }
    }
}

const NO_DEFAULT: &str = "no system default destination\n";
const DEFAULT_PDF: &str = "system default destination: PDF\n";
const LP_OK: &str = "request id is PDF-12 (1 file(s))\n";

fn opts(printer: Option<&str>, copies: u32) -> PrintOptions {
    PrintOptions {
        printer: printer.map(String::from),
        copies,
        page_width_mm: 100.0,
        page_height_mm: 150.0,
    }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn lists_printers_and_marks_default() {
    let r = FakeRunner::default().lpstat("HP_LaserJet\nPDF\n", DEFAULT_PDF);
    let got = r.backend().list_printers().unwrap();
    assert_eq!(
        got,
        vec![
            Printer { name: "HP_LaserJet".into(), is_default: false },
            Printer { name: "PDF".into(), is_default: true },
        ]
    );
}

#[test]
fn no_default_printer() {
    let r = FakeRunner::default().lpstat("HP_LaserJet\nPDF\n", NO_DEFAULT);
    let got = r.backend().list_printers().unwrap();
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|p| !p.is_default));
}

#[test]
fn missing_lpstat_gives_empty_list() {
    let r = FakeRunner::default()
        .reply("lpstat -e", Err(io::Error::from(io::ErrorKind::NotFound)))
        .reply("lpstat -d", Err(io::Error::from(io::ErrorKind::NotFound)));
    assert_eq!(r.backend().list_printers().unwrap(), vec![]);
}

#[test]
fn print_invokes_lp_with_expected_args() {
    let r = FakeRunner::default().lpstat("HP_LaserJet\nPDF\n", DEFAULT_PDF).reply("lp", ok(LP_OK));
    let seen: Arc<Mutex<Seen>> = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    *r.on_lp.lock().unwrap() = Some(Box::new(move |args| {
        let p = Path::new(args.last().unwrap());
        *seen2.lock().unwrap() = Some((p.exists(), std::fs::read(p).unwrap_or_default()));
    }));
    let id = r.backend().print_pdf(b"%PDF-fake", &opts(Some("PDF"), 2)).unwrap();
    assert_eq!(id, "PDF-12");

    let lp = r.calls_to("lp");
    assert_eq!(lp.len(), 1);
    let args = &lp[0];
    let path = args.last().unwrap().clone();
    let mut expect = s(&["-d", "PDF", "-n", "2", "-o", "media=Custom.100.0x150.0mm", "--"]);
    expect.push(path.clone());
    assert_eq!(args, &expect);

    let (existed, content) = seen.lock().unwrap().clone().unwrap();
    assert!(existed, "lp 被调用时临时文件应存在");
    assert_eq!(content, b"%PDF-fake");
    assert!(!Path::new(&path).exists(), "lp 返回后临时文件应被删除");
}

#[test]
fn uses_default_printer_when_none_given() {
    let r = FakeRunner::default().lpstat("HP_LaserJet\nPDF\n", DEFAULT_PDF).reply("lp", ok(LP_OK));
    r.backend().print_pdf(b"x", &opts(None, 1)).unwrap();
    let args = &r.calls_to("lp")[0];
    assert_eq!(&args[0..2], &s(&["-d", "PDF"])[..]);
}

#[test]
fn no_printer_at_all() {
    let r = FakeRunner::default().lpstat("PDF\n", NO_DEFAULT).reply("lp", ok(LP_OK));
    let err = r.backend().print_pdf(b"x", &opts(None, 1)).unwrap_err();
    assert_eq!(err, PrintError::NoPrinter);
    assert!(r.calls_to("lp").is_empty());
}

#[test]
fn unknown_printer_never_reaches_lp() {
    let r = FakeRunner::default().lpstat("HP_LaserJet\nPDF\n", DEFAULT_PDF).reply("lp", ok(LP_OK));
    for name in ["Nope", "-oraw", "PDF; rm -rf /"] {
        let err = r.backend().print_pdf(b"x", &opts(Some(name), 1)).unwrap_err();
        assert_eq!(err, PrintError::PrinterNotFound(name.to_string()));
    }
    assert_eq!(r.calls_to("lp").len(), 0);
}

#[test]
fn copies_are_clamped() {
    let r = FakeRunner::default().lpstat("PDF\n", DEFAULT_PDF).reply("lp", ok(LP_OK));
    r.backend().print_pdf(b"x", &opts(Some("PDF"), 0)).unwrap();
    r.backend().print_pdf(b"x", &opts(Some("PDF"), 5000)).unwrap();
    let lp = r.calls_to("lp");
    assert_eq!(&lp[0][2..4], &s(&["-n", "1"])[..]);
    assert_eq!(&lp[1][2..4], &s(&["-n", "999"])[..]);
}

#[test]
fn lp_failure_is_spooler_error() {
    let fail = Ok(Output { status: 1, stdout: String::new(), stderr: "lp: Error - no such file".into() });
    let r = FakeRunner::default().lpstat("PDF\n", DEFAULT_PDF).reply("lp", fail);
    match r.backend().print_pdf(b"x", &opts(Some("PDF"), 1)).unwrap_err() {
        PrintError::Spooler(m) => assert!(m.contains("lp: Error - no such file")),
        e => panic!("unexpected {e:?}"),
    }
}

#[test]
fn commands_run_with_timeouts() {
    let r = FakeRunner::default().lpstat("PDF\n", DEFAULT_PDF).reply("lp", ok(LP_OK));
    r.backend().print_pdf(b"x", &opts(Some("PDF"), 1)).unwrap();
    let calls = r.calls.lock().unwrap().clone();
    assert!(!calls.is_empty());
    for (program, _, timeout) in calls {
        let want = if program == "lp" { 60 } else { 15 };
        assert_eq!(timeout, Duration::from_secs(want), "{program}");
    }
}

#[test]
fn timed_out_commands_are_spooler_errors() {
    let timed_out = || Err(io::Error::new(io::ErrorKind::TimedOut, "timeout"));
    let r = FakeRunner::default().reply("lpstat -e", timed_out()).reply("lpstat -d", ok(DEFAULT_PDF));
    match r.backend().list_printers().unwrap_err() {
        PrintError::Spooler(m) => assert!(m.contains("超时"), "{m}"),
        e => panic!("unexpected {e:?}"),
    }
    let r = FakeRunner::default().lpstat("PDF\n", DEFAULT_PDF).reply("lp", timed_out());
    match r.backend().print_pdf(b"x", &opts(Some("PDF"), 1)).unwrap_err() {
        PrintError::Spooler(m) => assert!(m.contains("超时"), "{m}"),
        e => panic!("unexpected {e:?}"),
    }
}

#[test]
fn printer_serializes_camel_case() {
    let j = serde_json::to_string(&Printer { name: "A".into(), is_default: true }).unwrap();
    assert_eq!(j, r#"{"name":"A","isDefault":true}"#);
}
