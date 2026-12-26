//! 此测试显式选择运行，使用独立的临时 Windows 任务和数据目录。
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use gitsync::lock::ProcessLock;
use gitsync::service::{service_name, Service};
use tempfile::TempDir;

const TIMEOUT: Duration = Duration::from_secs(8);
const POLL: Duration = Duration::from_millis(100);

fn wait_running(dir: &Path) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    while !ProcessLock::is_held(dir, "daemon")? {
        ensure!(Instant::now() < deadline, "等待测试后台服务启动超时");
        std::thread::sleep(POLL);
    }
    Ok(())
}

fn verify(service: &Service) -> Result<()> {
    let dir = &service.lock_dir;
    let folders = dir.join("folders.toml");
    let settings = "[[folder]]\nid=1\npath='missing-repo'\nenabled=true\n";
    std::fs::write(&folders, settings)?;
    ensure!(!service.autostart()?);
    ensure!(!service.state()?.running);
    service.start()?;
    wait_running(dir)?;
    let pid = ProcessLock::holder(dir, "daemon")?;
    ensure!(pid.is_some());
    service.register(true)?;
    ensure!(service.autostart()?);
    ensure!(ProcessLock::holder(dir, "daemon")? == pid);
    service.stop()?;
    ensure!(!service.state()?.running);
    ensure!(std::fs::read_to_string(&folders)? == settings);
    ensure!(service.autostart()?);
    service.register(false)?;
    ensure!(!service.state()?.running);
    service.install()?;
    wait_running(dir)?;
    ensure!(!service.autostart()?);
    Ok(())
}

#[test]
#[ignore = "在任务计划程序中创建并清理独立的临时任务"]
fn windows_service_lifecycle() -> Result<()> {
    let temp = TempDir::new()?;
    let dir = temp.path();
    let path = dir.to_str().unwrap();
    let log = dir.join("test.log");
    let service = Service {
        name: service_name(path),
        exe: PathBuf::from(env!("CARGO_BIN_EXE_gitsync")),
        lock_dir: dir.to_owned(),
        args: vec![
            "daemon".into(),
            "--data-dir".into(),
            path.into(),
            "--log-file".into(),
            log.display().to_string(),
        ],
        ..Service::machine()?
    };
    ensure!(!service.installed()?);
    service.register(false)?;
    let result = verify(&service);
    service.uninstall()?;
    ensure!(!service.installed()?);
    result
}
