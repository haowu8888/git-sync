//! 本机同步服务的命令，不改变目录开关或对端状态。
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use clap::Subcommand;
use gitsync::daemon;
use gitsync::folders::{folder_path, Folders};
use gitsync::git::Git;
use gitsync::lock::ProcessLock;
use gitsync::service::Service;
use gitsync::ui::{self, cyan, println};
use gitsync::update::VERSION;

const START_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Subcommand)]
pub(super) enum ServiceAction {
    /// 查看运行和开机自启状态
    Status {
        /// 以 JSON 输出，供桌面端读取
        #[arg(long)]
        json: bool,
    },
    /// 启动本机后台服务，保留自启设置
    Start,
    /// 关闭本机后台服务，保留自启和目录设置
    Stop,
    /// 开启或关闭开机自启，保留当前运行状态
    Autostart {
        #[command(subcommand)]
        mode: Mode,
    },
    /// 安装或更新
    Install,
    /// 移除，所有目录都不再同步
    Uninstall,
    /// 旧版安装的 Windows 计划任务运行的命令：保持 `gitsync watch` 运行。
    #[command(hide = true)]
    Run {
        #[arg(long, value_name = "文件")]
        log_file: PathBuf,
    },
}

#[derive(Subcommand)]
pub(super) enum Mode {
    /// 开启
    On,
    /// 关闭
    Off,
}

impl ServiceAction {
    pub(super) fn execute(&self, dir: &Path) -> Result<()> {
        if let Self::Run { log_file } = self {
            return gitsync::service::supervise(&Git::new(dir), log_file);
        }
        let service = Service::machine()?;
        if let Self::Status { json } = self {
            return status(&service, *json);
        }
        let _guard = ProcessLock::wait(&service.lock_dir, "service-control")?;
        match self {
            Self::Start => {
                start(&service)?;
                ui::done("本机后台服务已启动");
            }
            Self::Stop => {
                stop(&service)?;
                ui::done("本机后台服务已关闭");
            }
            Self::Autostart { mode } => return set_autostart(&service, matches!(mode, Mode::On)),
            Self::Install => return install_service(&service),
            Self::Uninstall => return uninstall(&service),
            _ => unreachable!("handled above"),
        }
        Ok(())
    }
}

fn set_autostart(service: &Service, enabled: bool) -> Result<()> {
    service.register(enabled)?;
    if service.autostart()? != enabled {
        bail!("系统未应用开机自启设置");
    }
    ui::done(if enabled {
        "已开启开机自启"
    } else {
        "已关闭开机自启"
    });
    Ok(())
}

fn status(service: &Service, json: bool) -> Result<()> {
    let installed = service.installed()?;
    let running = daemon::is_running()?;
    let autostart = installed && service.autostart()?;
    if json {
        let state = serde_json::json!({
            "installed": installed,
            "running": running,
            "autostart": autostart,
        });
        println!("{state}");
    } else {
        println!("后台服务：{}", if running { "运行中" } else { "已关闭" });
        println!("开机自启：{}", if autostart { "已开启" } else { "已关闭" });
    }
    Ok(())
}

fn start(service: &Service) -> Result<()> {
    if daemon::is_running()? {
        return Ok(());
    }
    if !service.installed()? {
        service.register(false)?;
    }
    service.start()?;
    wait_started(service)
}

fn stop(service: &Service) -> Result<()> {
    if service.installed()? && service.state()?.running {
        service.stop()?;
    }
    if daemon::is_running()? && !daemon::ask_to_stop(&service.lock_dir)? {
        bail!("等待本机后台服务关闭超时");
    }
    Ok(())
}

fn wait_started(service: &Service) -> Result<()> {
    let deadline = Instant::now() + START_TIMEOUT;
    while !daemon::is_running()? || daemon::running_version().as_deref() != Some(VERSION) {
        if Instant::now() >= deadline {
            bail!(
                "后台服务未能启动当前版本，请检查日志：{}",
                service.log_hint()
            );
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

pub(super) fn ensure_daemon() -> Result<()> {
    if daemon::is_running()? && daemon::running_version().as_deref() == Some(VERSION) {
        return Ok(());
    }
    let service = Service::machine()?;
    let _guard = ProcessLock::wait(&service.lock_dir, "service-control")?;
    install_service(&service)?;
    wait_started(&service)
}

fn migrate_legacy() -> Result<()> {
    // 旧版为每个仓库单独安装服务：移除它们，改由后台服务同步。
    for repo in gitsync::repos::list()?
        .iter()
        .filter(|repo| Path::new(repo).is_dir())
    {
        let git = Git::new(repo);
        let Ok(path) = folder_path(&git) else {
            continue;
        };
        if Service::remove_legacy(&git)? {
            Folders::update(|folders| folders.entry(&path).enabled = true)?;
            ui::done(&format!("已移除旧版服务：{path}"));
        }
    }

    Ok(())
}

fn install_service(service: &Service) -> Result<()> {
    migrate_legacy()?;
    let word = if service.installed()? {
        "更新"
    } else {
        "安装"
    };
    service.install()?;
    let startup = if service.autostart()? {
        format!("{}时自动启动", service.manager.starts_at())
    } else {
        "手动启动".to_string()
    };
    ui::done(&format!("后台服务已{word}，{startup}"));
    if let Some(note) = service.note() {
        ui::note(&note);
    }
    if Folders::load()?
        .folders
        .iter()
        .any(|f| f.enabled && gitsync::service::needs_folder_permission(&f.path))
    {
        ui::note("如果 macOS 弹窗询问文件夹权限，请点“允许”，否则无法同步");
    }
    if cfg!(windows) && word == "安装" {
        ui::note("请在管理员 PowerShell 中放行防火墙（只需一次）：");
        println!(
            "  {}",
            cyan(&format!(
                "netsh advfirewall firewall add rule name=\"gitsync\" dir=in action=allow program=\"{}\" protocol=TCP",
                service.exe.display()
            ))
        );
    }
    Ok(())
}

fn uninstall(service: &Service) -> Result<()> {
    if !service.installed()? {
        bail!("后台服务未安装");
    }
    service.uninstall()?;
    ui::done("后台服务已移除，所有目录停止同步");
    Ok(())
}
