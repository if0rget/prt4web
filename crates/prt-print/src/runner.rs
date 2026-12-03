//! 外部命令执行抽象，便于测试时替换为假实现。

use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait CommandRunner: Send + Sync {
    /// 执行命令并等它结束；超过 `timeout` 时结束进程，返回 [`io::ErrorKind::TimedOut`]。
    fn run(&self, program: &str, args: &[String], timeout: Duration) -> io::Result<Output>;
}

/// 真实执行命令：不经过 shell，并设置 `LC_ALL=C` 以固定输出语言。
pub struct SystemRunner;

/// 检查子进程是否结束的间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 在后台线程里读完一个管道，避免输出较多时子进程因管道写满而卡住。
fn drain(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[String], timeout: Duration) -> io::Result<Output> {
        let mut child = Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                // 结束并回收进程，不留僵尸。读管道的线程不再等待（若有孙进程仍占着管道，它们会自己结束）。
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{program} 超时：{} 秒内没有结束", timeout.as_secs_f32()),
                ));
            }
            thread::sleep(POLL_INTERVAL);
        };
        Ok(Output {
            // 被信号终止时没有退出码，按失败处理
            status: status.code().unwrap_or(-1),
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        })
    }
}
