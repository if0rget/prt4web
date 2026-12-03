#![cfg(unix)]

use prt_print::{CommandRunner, SystemRunner};
use std::io;
use std::time::{Duration, Instant};

#[test]
fn runs_command_and_captures_output() {
    let out = SystemRunner
        .run("sh", &["-c".into(), "echo out; echo err >&2; exit 3".into()], Duration::from_secs(10))
        .unwrap();
    assert_eq!(out.status, 3);
    assert_eq!(out.stdout, "out\n");
    assert_eq!(out.stderr, "err\n");
}

#[test]
fn slow_command_is_killed_and_reaped_at_the_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    // exec 让 sleep 沿用 sh 的进程号，记下来以便确认进程已经不在了。
    let script = format!("echo $$ > '{}'; exec sleep 5", pid_file.display());
    let started = Instant::now();
    let err = SystemRunner
        .run("sh", &["-c".into(), script], Duration::from_millis(200))
        .unwrap_err();
    let elapsed = started.elapsed();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(elapsed < Duration::from_secs(2), "用了 {elapsed:?}");
    let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
    // 已回收的进程不存在了；没回收的僵尸进程 kill -0 仍会成功。
    let alive = std::process::Command::new("kill")
        .args(["-0", &pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(!alive, "进程 {pid} 仍然存在");
}
