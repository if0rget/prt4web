//! 外部命令执行抽象，便于测试时替换为假实现。

use std::io;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[String]) -> io::Result<Output>;
}

/// 真实执行命令：不经过 shell，并设置 `LC_ALL=C` 以固定输出语言。
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[String]) -> io::Result<Output> {
        let out = Command::new(program).args(args).env("LC_ALL", "C").output()?;
        Ok(Output {
            // 被信号终止时没有退出码，按失败处理
            status: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}
