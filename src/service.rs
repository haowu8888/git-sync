//! 在各操作系统中安装后台服务：在后台运行 `gitsync daemon`，由它同步本机的所有目录；用户登录时启动，
//! 出错停止后自动重启（DESIGN.md §9）。每台机器一个服务，使用各操作系统自带的机制：
//!
//! - 使用 systemd 的 Linux：用户 unit；日志写入 journal。
//! - 使用 OpenRC（0.60 或更新）的 Linux：用户服务，由 supervise-daemon 保持运行；
//!   日志写入 `~/.gitsync/logs/`。
//! - 使用 runit 的 Linux：位于用户自己的 runsvdir（`~/service` 或 `$SVDIR`）中的服务；
//!   日志写入 `~/.gitsync/logs/`。
//! - macOS：launchd agent；日志写入 `~/.gitsync/logs/`。
//! - Windows：登录时启动的计划任务，通过 `conhost --headless` 运行，因此不会出现
//!   控制台窗口；日志写入 `%USERPROFILE%\.gitsync\logs\`。

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tracing::warn;

use crate::git::Git;
use crate::identity::config_dir;
use crate::lock::ProcessLock;
use crate::log_file::open_append;
use crate::text::{exit_text, io_text};

/// 由什么来运行服务：init 系统或服务管理器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    Systemd,
    OpenRc,
    Runit,
    Launchd,
    TaskScheduler,
}

impl Manager {
    /// 本机所使用的那个。
    pub fn detect() -> Result<Self> {
        if cfg!(windows) {
            return Ok(Self::TaskScheduler);
        }
        if cfg!(target_os = "macos") {
            return Ok(Self::Launchd);
        }
        // 它们各自都会留下由自己启动系统的标记（对 systemd 而言就是
        // sd_booted() 的检查方式）；第一个进程的名字作为后备判断。
        let init = fs::read_to_string("/proc/1/comm").unwrap_or_default();
        if Path::new("/run/systemd/system").is_dir() {
            Ok(Self::Systemd)
        } else if Path::new("/run/openrc").is_dir() || init.trim() == "openrc-init" {
            Ok(Self::OpenRc)
        } else if Path::new("/run/runit").is_dir() || init.trim() == "runit" {
            Ok(Self::Runit)
        } else {
            bail!(
                "后台服务支持 systemd、OpenRC 和 runit，但本系统没有运行其中任何一种；请在自己的启动脚本中运行 `gitsync watch`"
            )
        }
    }

    /// 服务在什么时候自动启动。
    pub fn starts_at(self) -> &'static str {
        match self {
            // runit 从系统启动时就运行用户的服务（见 `note`）。
            Self::Runit => "开机",
            _ => "登录",
        }
    }
}

/// 一个后台服务，以及它运行的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub manager: Manager,
    /// unit / agent / 任务的名称。
    pub name: String,
    /// 程序名之后的参数。
    pub args: Vec<String>,
    /// 服务运行时持有的锁，以及锁所在的目录：Windows 据此判断它是否在运行并结束它。
    pub lock_dir: PathBuf,
    pub locks: &'static [&'static str],
    /// 服务运行的 gitsync 程序。
    pub exe: PathBuf,
    /// 写日志的位置（`None`：系统 journal）。
    pub log_file: Option<PathBuf>,
    /// 安装时的 `PATH`，使服务找到的 `git` 和 `ssh` 与安装它的 shell
    /// 相同（Linux 和 macOS）。
    pub path_env: Option<String>,
}

/// 服务是否已安装、是否在运行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub installed: bool,
    pub running: bool,
}

impl Service {
    /// 本机的后台服务，运行当前这个程序。
    pub fn machine() -> Result<Self> {
        let manager = Manager::detect()?;
        let dir = config_dir()?;
        let log_file = match manager {
            Manager::Systemd => None,
            _ => Some(dir.join("logs/gitsync.log")),
        };
        let mut args = vec!["daemon".to_string()];
        // 服务不会继承当前的环境变量，自定义的数据目录要写进参数。
        if env::var_os("GITSYNC_CONFIG_DIR").is_some_and(|dir| !dir.is_empty()) {
            args.push("--data-dir".to_string());
            args.push(path_str(&dir)?);
        }
        if let Some(log) = &log_file {
            args.push("--log-file".to_string());
            args.push(log.display().to_string());
        }
        Ok(Self {
            manager,
            name: "gitsync".to_string(),
            args,
            lock_dir: dir,
            locks: &["daemon"],
            exe: env::current_exe().context("找不到 gitsync 程序")?,
            log_file,
            path_env: env::var("PATH").ok(),
        })
    }

    /// 0.4 及更早版本为每个仓库单独安装的服务。只用于检查和移除。
    pub fn legacy(git: &Git) -> Result<Self> {
        Ok(Self {
            name: service_name(&git.top_path()?),
            lock_dir: git.git_dir()?,
            // 先连同 watch 一起结束服务循环，再结束残留的 watch。
            locks: &["service", "watch"],
            ..Self::machine()?
        })
    }

    /// 移除旧版为 `git` 安装的服务（如果有），避免它与后台服务争抢同一个仓库。
    pub fn remove_legacy(git: &Git) -> Result<bool> {
        let legacy = Self::legacy(git)?;
        let installed = legacy.installed()?;
        if installed {
            legacy.uninstall().context("移除旧版服务失败")?;
        }
        Ok(installed)
    }

    /// 如何查看服务日志。
    pub fn log_hint(&self) -> String {
        match &self.log_file {
            Some(path) => path.display().to_string(),
            // （在 journal 不保存按用户划分的文件时，`--user-unit` 也能用。）
            None => format!("journalctl --user-unit {} -f", self.name),
        }
    }

    /// systemd 用户 unit（Linux）。
    pub fn systemd_unit(&self) -> String {
        let mut exec = systemd_quote(&self.exe.display().to_string());
        for arg in &self.args {
            exec.push(' ');
            exec.push_str(&systemd_quote(arg));
        }
        let mut unit = format!(
            "# Written by `gitsync service install`; remove with `gitsync service uninstall`.\n\
             [Unit]\n\
             Description=gitsync: keep git repos in sync\n\
             \n\
             [Service]\n\
             ExecStart={exec}\n"
        );
        if let Some(path) = &self.path_env {
            unit.push_str(&format!(
                "Environment={}\n",
                systemd_quote(&format!("PATH={path}")).replace("$$", "$")
            ));
        }
        unit.push_str(
            "Restart=on-failure\n\
             RestartSec=10\n\
             # Stopped with SIGTERM (or Ctrl+C when run by hand): a normal end.\n\
             SuccessExitStatus=130 143\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n",
        );
        unit
    }

    /// launchd agent（macOS）。
    pub fn launchd_plist(&self) -> String {
        let mut args = format!(
            "    <string>{}</string>\n",
            xml(&self.exe.display().to_string())
        );
        for arg in &self.args {
            args.push_str(&format!("    <string>{}</string>\n", xml(arg)));
        }
        let env = match &self.path_env {
            Some(path) => format!(
                "  <key>EnvironmentVariables</key>\n  <dict>\n    <key>PATH</key>\n    <string>{}</string>\n  </dict>\n",
                xml(path)
            ),
            None => String::new(),
        };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Written by `gitsync service install`; remove with `gitsync service uninstall`. -->
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{args}  </array>
{env}  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>ProcessType</key>
  <string>Background</string>
</dict>
</plist>
"#,
            label = xml(&self.name),
        )
    }

    /// OpenRC 用户服务脚本。
    pub fn openrc_script(&self) -> String {
        // OpenRC 会用 `eval` 再次拆分 `command` 和 `command_args`，
        // 所以先为此给每个参数加引号，再为变量赋值给整体加引号。
        let args: Vec<String> = self.args.iter().map(|a| sh_quote(a)).collect();
        let mut script = format!(
            "#!/sbin/openrc-run\n\
             # Written by `gitsync service install`; remove with `gitsync service uninstall`.\n\
             description={}\n\
             supervisor=supervise-daemon\n\
             command={}\n\
             command_args={}\n",
            sh_quote("gitsync: keep git repos in sync"),
            sh_quote(&sh_quote(&self.exe.display().to_string())),
            sh_quote(&args.join(" ")),
        );
        if let Some(path) = &self.path_env {
            // 只对 gitsync 生效：如果在脚本里设置 PATH，OpenRC
            // 运行自己的命令时也会用它。
            let env = format!("--env {}", sh_quote(&format!("PATH={path}")));
            script.push_str(&format!("supervise_daemon_args={}\n", sh_quote(&env)));
        }
        script.push_str(
            "# Start it again 10 s after it stops, however often that happens.\n\
             respawn_delay=10\n\
             respawn_max=0\n",
        );
        script
    }

    /// runit 的 `run` 脚本。
    pub fn runit_run(&self) -> String {
        let mut script = String::from(
            "#!/bin/sh\n\
             # Written by `gitsync service install`; remove with `gitsync service uninstall`.\n",
        );
        if let Some(path) = &self.path_env {
            script.push_str(&format!("export PATH={}\n", sh_quote(path)));
        }
        script.push_str(&format!(
            "exec {}",
            sh_quote(&self.exe.display().to_string())
        ));
        for arg in &self.args {
            script.push(' ');
            script.push_str(&sh_quote(arg));
        }
        script.push_str(" 2>&1\n");
        script
    }

    /// runit 的 `finish` 脚本：服务停止后 runit 会在一秒后重新启动它；
    /// 如果是失败退出，则与其他系统一样等待 10 秒。
    pub fn runit_finish() -> &'static str {
        "#!/bin/sh\n\
         # Written by `gitsync service install`; remove with `gitsync service uninstall`.\n\
         # $1: how gitsync watch ended: its exit code, or -1 if signal $2 ended\n\
         # it. Stopped with SIGTERM (by `sv`) or Ctrl+C is a normal end.\n\
         case \"$1:$2\" in\n\
         \x20   0:* | 130:* | -1:15 | -1:2) ;;\n\
         \x20   *) sleep 10 ;;\n\
         esac\n"
    }

    /// 计划任务（Windows），用户为 `user`（`DOMAIN\name`）。
    pub fn windows_task_xml(&self, user: &str) -> String {
        let mut args = format!(
            "--headless {}",
            windows_quote(&self.exe.display().to_string())
        );
        for arg in &self.args {
            args.push(' ');
            args.push_str(&windows_quote(arg));
        }
        format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>gitsync: keep git repos in sync. Written by `gitsync service install`; remove with `gitsync service uninstall`.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{conhost}</Command>
      <Arguments>{args}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
            user = xml(user),
            conhost = xml(&conhost()),
            args = xml(&args),
        )
    }

    /// 安装服务并立即启动。
    pub fn install(&self) -> Result<()> {
        match self.manager {
            Manager::TaskScheduler => {
                // 可能有旧版本正在运行：像 systemd 那样替换它。
                if self.installed()? {
                    self.stop()?;
                }
                let xml = self.windows_task_xml(&windows_user()?);
                // schtasks 以 UTF-16（带字节顺序标记）读取任务 XML。
                let mut bytes = vec![0xFF, 0xFE];
                bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
                let file = env::temp_dir().join(format!("{}.xml", self.name));
                fs::write(&file, bytes).with_context(|| format!("写入 {} 失败", file.display()))?;
                let created = run(
                    "schtasks",
                    &[
                        "/Create",
                        "/TN",
                        &self.name,
                        "/XML",
                        &path_str(&file)?,
                        "/F",
                    ],
                );
                let _ = fs::remove_file(&file);
                created?;
                run("schtasks", &["/Run", "/TN", &self.name])?;
            }
            Manager::Launchd => {
                let plist = self.launchd_plist_path()?;
                write_file(&plist, &self.launchd_plist())?;
                let _ = self.launchd_bootout();
                run(
                    "launchctl",
                    &["bootstrap", &launchd_domain()?, &path_str(&plist)?],
                )?;
            }
            Manager::Systemd => {
                write_file(&self.systemd_unit_path()?, &self.systemd_unit())?;
                run("systemctl", &["--user", "daemon-reload"])?;
                run("systemctl", &["--user", "enable", &self.unit()])?;
                // 启动服务；如果已在运行则重启，以使用新的 unit 文件、
                // 程序或配置。
                run("systemctl", &["--user", "restart", &self.unit()])?;
            }
            Manager::OpenRc => {
                let help = output("rc-service", &["--help"])?;
                if !String::from_utf8_lossy(&help.stdout).contains("--user") {
                    bail!(
                        "此 OpenRC 早于 0.60，缺少后台服务需要的用户服务功能；请在自己的启动脚本中运行 `gitsync watch`"
                    );
                }
                let script = self.openrc_script_path()?;
                write_file(&script, &self.openrc_script())?;
                make_executable(&script)?;
                // 相当于 `rc-update --user add` 所做的事，但那个命令还需要
                // 用户会话；OpenRC 会在第一次会话时创建 runlevel 目录。
                let link = self.openrc_runlevel_link()?;
                let runlevel = link.parent().unwrap();
                fs::create_dir_all(runlevel)
                    .with_context(|| format!("创建 {} 失败", runlevel.display()))?;
                if !exists(&link) {
                    symlink(&script, &link)?;
                }
                if openrc_session_running() {
                    // 启动服务；已在运行则重启，以使用新的脚本或程序。
                    rc_service(&[&self.name, "restart"])?;
                }
            }
            Manager::Runit => {
                let running = self.state()?.running;
                let dir = self.runit_dir()?;
                for (file, text) in [
                    ("run", self.runit_run()),
                    ("finish", Self::runit_finish().into()),
                ] {
                    write_file(&dir.join(file), &text)?;
                    make_executable(&dir.join(file))?;
                }
                let svdir = runit_svdir()?;
                fs::create_dir_all(&svdir)
                    .with_context(|| format!("创建 {} 失败", svdir.display()))?;
                let link = self.runit_link()?;
                if !exists(&link) {
                    symlink(&dir, &link)?;
                }
                if runsvdir_running(&svdir) {
                    // runsvdir 每 5 秒查找一次新服务。
                    wait_for(&dir.join("supervise/ok"), Duration::from_secs(10))?;
                    let action = if running { "restart" } else { "up" };
                    run("sv", &[action, &path_str(&link)?])?;
                }
            }
        }
        Ok(())
    }

    /// 停止并移除服务。
    pub fn uninstall(&self) -> Result<()> {
        match self.manager {
            Manager::TaskScheduler => {
                let _ = self.stop();
                run("schtasks", &["/Delete", "/TN", &self.name, "/F"])?;
            }
            Manager::Launchd => {
                let _ = self.launchd_bootout();
                remove(&self.launchd_plist_path()?)?;
            }
            Manager::Systemd => {
                run("systemctl", &["--user", "disable", "--now", &self.unit()])?;
                remove(&self.systemd_unit_path()?)?;
                run("systemctl", &["--user", "daemon-reload"])?;
            }
            Manager::OpenRc => {
                if openrc_session_running() {
                    let _ = rc_service(&[&self.name, "stop"]);
                }
                let link = self.openrc_runlevel_link()?;
                if exists(&link) {
                    remove(&link)?;
                }
                remove(&self.openrc_script_path()?)?;
            }
            Manager::Runit => {
                let link = self.runit_link()?;
                let _ = run("sv", &["stop", &path_str(&link)?]);
                remove(&link)?;
                // 之后 runsvdir 会在 5 秒内结束该服务的 runsv；
                // 在那之前它仍会向该目录写入。
                let dir = self.runit_dir()?;
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while std::time::Instant::now() < deadline
                    && output("sv", &["status", &path_str(&dir)?])
                        .is_ok_and(|out| out.status.success())
                {
                    std::thread::sleep(Duration::from_millis(250));
                }
                fs::remove_dir_all(&dir).with_context(|| format!("删除 {} 失败", dir.display()))?;
            }
        }
        Ok(())
    }

    /// 启动已安装的服务（直到下次停止；每次登录时也会启动）。
    pub fn start(&self) -> Result<()> {
        match self.manager {
            Manager::TaskScheduler => {
                run("schtasks", &["/Run", "/TN", &self.name])?;
            }
            Manager::Launchd => {
                run(
                    "launchctl",
                    &[
                        "bootstrap",
                        &launchd_domain()?,
                        &path_str(&self.launchd_plist_path()?)?,
                    ],
                )?;
            }
            Manager::Systemd => {
                run("systemctl", &["--user", "start", &self.unit()])?;
            }
            Manager::OpenRc => {
                self.check_started_by_init()?;
                rc_service(&[&self.name, "start"])?;
            }
            Manager::Runit => {
                self.check_started_by_init()?;
                run("sv", &["up", &path_str(&self.runit_link()?)?])?;
            }
        }
        Ok(())
    }

    /// 停止服务，直到执行 `start` 或下次登录。
    pub fn stop(&self) -> Result<()> {
        match self.manager {
            Manager::TaskScheduler => {
                if self.locks == ["daemon"] && self.lock_dir.is_dir() {
                    crate::daemon::ask_to_stop(&self.lock_dir)?;
                }
                // 结束任务只会结束 conhost，而不会结束其下的 gitsync。
                let _ = run("schtasks", &["/End", "/TN", &self.name]);
                for lock in self.locks {
                    if let Some(pid) = ProcessLock::holder(&self.lock_dir, lock)? {
                        let killed = run("taskkill", &["/PID", &pid.to_string(), "/T", "/F"]);
                        // 它可能刚好自己结束了。
                        if ProcessLock::is_held(&self.lock_dir, lock)? {
                            killed?;
                        }
                    }
                }
            }
            Manager::Launchd => {
                self.launchd_bootout()?;
            }
            Manager::Systemd => {
                run("systemctl", &["--user", "stop", &self.unit()])?;
            }
            Manager::OpenRc => {
                self.check_started_by_init()?;
                rc_service(&[&self.name, "stop"])?;
            }
            Manager::Runit => {
                self.check_started_by_init()?;
                // 会一直等到它停止。
                run("sv", &["stop", &path_str(&self.runit_link()?)?])?;
            }
        }
        Ok(())
    }

    /// 是否已安装。每次启动和停止同步都会检查，因此要快：不用 PowerShell，启动它就要一两秒。
    pub fn installed(&self) -> Result<bool> {
        Ok(match self.manager {
            // 任务不存在时以错误退出；打印的内容随系统语言变化，不看它。
            Manager::TaskScheduler => output("schtasks", &["/Query", "/TN", &self.name])?
                .status
                .success(),
            Manager::Launchd => self.launchd_plist_path()?.exists(),
            Manager::Systemd => self.systemd_unit_path()?.exists(),
            Manager::OpenRc => self.openrc_script_path()?.exists(),
            Manager::Runit => exists(&self.runit_link()?),
        })
    }

    pub fn state(&self) -> Result<State> {
        let installed = self.installed()?;
        Ok(match self.manager {
            Manager::TaskScheduler => State {
                installed,
                running: self.lock_dir.is_dir()
                    && ProcessLock::is_held(&self.lock_dir, self.locks[0])?,
            },
            Manager::Launchd => {
                let out = output("launchctl", &["print", &self.launchd_target()?])?;
                let text = String::from_utf8_lossy(&out.stdout);
                State {
                    installed,
                    running: out.status.success() && text.contains("state = running"),
                }
            }
            Manager::Systemd => {
                let out = output("systemctl", &["--user", "is-active", &self.unit()])?;
                State {
                    installed,
                    running: String::from_utf8_lossy(&out.stdout).trim() == "active",
                }
            }
            Manager::OpenRc => State {
                installed,
                running: openrc_session_running() && rc_service(&[&self.name, "status"]).is_ok(),
            },
            Manager::Runit => {
                let link = self.runit_link()?;
                let running = installed && {
                    let out = output("sv", &["status", &path_str(&link)?])?;
                    String::from_utf8_lossy(&out.stdout).starts_with("run:")
                };
                State { installed, running }
            }
        })
    }

    /// 服务定义所在的位置，供人查看。
    pub fn location(&self) -> Result<String> {
        Ok(match self.manager {
            Manager::TaskScheduler => format!("任务计划程序中的任务 \\{}", self.name),
            Manager::Launchd => self.launchd_plist_path()?.display().to_string(),
            Manager::Systemd => self.systemd_unit_path()?.display().to_string(),
            Manager::OpenRc => self.openrc_script_path()?.display().to_string(),
            Manager::Runit => format!(
                "{} -> {}",
                self.runit_link()?.display(),
                self.runit_dir()?.display()
            ),
        })
    }

    /// 仅 Linux：为了让服务自动启动（或在无人登录时运行），
    /// 用户还需要以 root 身份做一次的设置。
    pub fn note(&self) -> Option<String> {
        let user = env::var("USER").ok()?;
        match self.manager {
            Manager::Systemd => {
                let out = output(
                    "loginctl",
                    &["show-user", &user, "--property=Linger", "--value"],
                )
                .ok()?;
                (String::from_utf8_lossy(&out.stdout).trim() == "no").then(|| {
                    format!(
                        "登录期间运行；要在开机后无需登录就运行：sudo loginctl enable-linger {user}"
                    )
                })
            }
            Manager::OpenRc => {
                // /etc/init.d/user.<name> 会从系统启动时运行该用户的服务。
                let from_boot = fs::read_dir("/etc/runlevels")
                    .ok()?
                    .flatten()
                    .any(|level| exists(&level.path().join(format!("user.{user}"))));
                if from_boot {
                    return None;
                }
                let first = if openrc_session_running() {
                    "登录期间运行"
                } else {
                    "OpenRC 现在没有运行你的用户服务，因此会在下次登录时启动（需要配置 openrc-user-pam）"
                };
                Some(format!(
                    "{first}；要在开机后无需登录就运行，请以 root 身份运行一次（需要 openrc-user 包，并在登录时设置 XDG_RUNTIME_DIR，例如通过 pam_rundir、elogind 或 ~/.profile）：\n         ln -s user /etc/init.d/user.{user}\n         rc-update add user.{user} default\n         rc-service user.{user} start"
                ))
            }
            Manager::Runit => {
                let svdir = runit_svdir().ok()?;
                if runsvdir_running(&svdir) {
                    return None;
                }
                let home = home().ok()?;
                let (defs, enabled) = runit_system_dirs();
                let def = format!("{defs}/runsvdir-{user}");
                Some(format!(
                    "runit 还没有运行 {svdir} 中的服务，因此它没有运行。请以 root 身份运行一次，为你的用户建立自己的 runsvdir（开机启动）：\n         mkdir {def}\n         printf '%s\\n' '#!/bin/sh' 'export USER={user} HOME={home}' 'exec chpst -u \"{user}:$(id -Gn {user} | tr \" \" :)\" runsvdir {svdir}' > {def}/run\n         chmod +x {def}/run\n         ln -s {def} {enabled}/",
                    svdir = svdir.display(),
                    home = home.display(),
                ))
            }
            Manager::Launchd | Manager::TaskScheduler => None,
        }
    }

    /// 如果 init 系统当前没有运行该用户的服务（OpenRC 没有用户会话、runit 没有该用户的
    /// runsvdir），返回 false，此时服务还无法启动。
    pub fn can_start(&self) -> bool {
        match self.manager {
            Manager::OpenRc => openrc_session_running(),
            Manager::Runit => runit_svdir().is_ok_and(|svdir| runsvdir_running(&svdir)),
            _ => true,
        }
    }

    /// 如果服务当前无法启动，则返回错误并说明该怎么做。
    fn check_started_by_init(&self) -> Result<()> {
        if !self.can_start() {
            match self.note() {
                Some(note) => bail!("{note}"),
                None => bail!("init 系统没有运行你的用户服务"),
            }
        }
        Ok(())
    }

    fn unit(&self) -> String {
        format!("{}.service", self.name)
    }

    fn systemd_unit_path(&self) -> Result<PathBuf> {
        Ok(xdg_dir("XDG_CONFIG_HOME", ".config")?
            .join("systemd/user")
            .join(self.unit()))
    }

    fn openrc_script_path(&self) -> Result<PathBuf> {
        Ok(xdg_dir("XDG_CONFIG_HOME", ".config")?
            .join("rc/init.d")
            .join(&self.name))
    }

    fn openrc_runlevel_link(&self) -> Result<PathBuf> {
        Ok(xdg_dir("XDG_CONFIG_HOME", ".config")?
            .join("rc/runlevels/default")
            .join(&self.name))
    }

    /// 服务的目录（含 `run`、`finish`），会链接到 runsvdir 中。
    fn runit_dir(&self) -> Result<PathBuf> {
        Ok(xdg_dir("XDG_DATA_HOME", ".local/share")?
            .join("gitsync/runit")
            .join(&self.name))
    }

    fn runit_link(&self) -> Result<PathBuf> {
        Ok(runit_svdir()?.join(&self.name))
    }

    fn launchd_plist_path(&self) -> Result<PathBuf> {
        Ok(home()?
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", self.name)))
    }

    /// 停止服务并等它真正结束：bootout 会提前返回，而旧进程结束之前
    /// 无法用同一个名称重新启动。
    fn launchd_bootout(&self) -> Result<()> {
        let target = self.launchd_target()?;
        run("launchctl", &["bootout", &target])?;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while output("launchctl", &["print", &target])?.status.success() {
            if std::time::Instant::now() > deadline {
                bail!("等待 {} 停止超时", self.name);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    fn launchd_target(&self) -> Result<String> {
        Ok(format!("{}/{}", launchd_domain()?, self.name))
    }
}

/// 0.4 及更早版本安装的 Windows 任务运行的内容（`gitsync service run`）：保持 `gitsync watch` 运行，
/// 无论因何停止，都会在 10 秒后重新启动并记录原因。之所以需要它，是因为计划任务程序
/// 只在任务启动失败时才重启，而不会在所启动的程序停止时重启。Linux 和 macOS 则使用
/// systemd 和 launchd 自己的重启设置。
pub fn supervise(git: &Git, log_file: &Path) -> Result<()> {
    let Some(_lock) = ProcessLock::acquire(&git.git_dir()?, "service")? else {
        bail!("本仓库的 gitsync 服务已在运行");
    };
    let exe = env::current_exe().context("找不到 gitsync 程序")?;
    loop {
        let child = Command::new(&exe)
            .arg("-C")
            .arg(git.workdir())
            .args(["watch", "--log-file"])
            .arg(log_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        let reason = match child {
            Ok(mut child) => {
                // 它停止前打印的内容（其日志写在文件里）。
                let mut printed = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut printed);
                }
                let status = child.wait()?;
                match printed.trim() {
                    "" => format!("已停止（{}）", exit_text(status)),
                    text => format!("已停止（{}）：{text}", exit_text(status)),
                }
            }
            Err(err) => format!("无法启动：{}", io_text(&err)),
        };
        warn!("gitsync watch {reason}；10 秒后重新启动");
        std::thread::sleep(Duration::from_secs(10));
    }
}

/// 每条消息都重新打开 `path` 的日志写入器：服务循环很少写日志，而且不能在 `watch`
/// 重命名日志文件以新建一份时占用该文件，否则 Windows 会拒绝重命名。
pub fn append_to(path: PathBuf) -> impl Fn() -> Box<dyn Write> {
    move || match open_append(&path) {
        Ok(file) => Box::new(file),
        Err(_) => Box::new(io::sink()),
    }
}

/// `folder` 是否在 macOS 保护的文件夹中：后台程序首次访问时系统会弹窗询问，
/// 在用户允许之前 git 会一直卡住。
pub fn needs_folder_permission(folder: &str) -> bool {
    cfg!(target_os = "macos")
        && home().is_ok_and(|home| {
            ["Desktop", "Documents", "Downloads"]
                .iter()
                .any(|name| Path::new(folder).starts_with(home.join(name)))
        })
}

/// `gitsync-<目录名>-<8 位十六进制>`：可读，且每个仓库路径唯一。
/// 哈希使用 FNV-1a，它（不同于 Rust 自带的哈希器）永远不变，
/// 因此新版 gitsync 仍能找到旧版安装的服务。
pub fn service_name(repo: &str) -> String {
    let folder = repo
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");
    let mut base: String = folder
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    base = base.trim_matches('-').to_string();
    if base.is_empty() {
        base = "repo".to_string();
    }
    let mut hash: u32 = 0x811c_9dc5;
    for byte in repo.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("gitsync-{base}-{hash:08x}")
}

/// systemd `ExecStart=` 行中的一个参数。
fn systemd_quote(arg: &str) -> String {
    let escaped = arg
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// Windows 命令行中的一个参数（按 Rust 或 C 运行时程序的拆分规则）。
fn windows_quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn conhost() -> String {
    let windir = env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    format!(r"{windir}\System32\conhost.exe")
}

/// 当前运行者的 `DOMAIN\user`，计划任务程序需要这种形式。
fn windows_user() -> Result<String> {
    let out = run("whoami", &[])?;
    let user = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if user.is_empty() {
        bail!("`whoami` 没有输出");
    }
    Ok(user)
}

fn launchd_domain() -> Result<String> {
    let out = run("id", &["-u"])?;
    Ok(format!(
        "gui/{}",
        String::from_utf8_lossy(&out.stdout).trim()
    ))
}

fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .context("没有设置 HOME")
}

/// `$var`；未设置时为 `~/<default>`（XDG 基础目录）。
fn xdg_dir(var: &str, default: &str) -> Result<PathBuf> {
    match env::var_os(var) {
        Some(dir) if !dir.is_empty() => Ok(PathBuf::from(dir)),
        _ => Ok(home()?.join(default)),
    }
}

/// POSIX shell 的一个参数。
fn sh_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// 用户的运行时目录，OpenRC 在其中保存用户会话的状态：优先 `$XDG_RUNTIME_DIR`，
/// 否则为 `/run/user/<uid>`（在设置了该变量的系统上，它就等于这个路径；
/// ssh 会话中可能没有该变量）。
fn runtime_dir() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    #[cfg(unix)]
    {
        // SAFETY: getuid 不会失败，也没有副作用。
        let uid = unsafe { libc::getuid() };
        let dir = PathBuf::from(format!("/run/user/{uid}"));
        if dir.is_dir() {
            return Some(dir);
        }
    }
    None
}

/// OpenRC 正在为该用户运行用户会话时返回 true。
fn openrc_session_running() -> bool {
    runtime_dir().is_some_and(|dir| dir.join("openrc/softlevel").exists())
}

/// `rc-service --user ...`，按上述方式查找用户会话。
fn rc_service(args: &[&str]) -> Result<Output> {
    let mut cmd = Command::new("rc-service");
    cmd.arg("--user").args(args);
    if let Some(dir) = runtime_dir() {
        cmd.env("XDG_RUNTIME_DIR", dir);
    }
    let out = cmd.output().context("无法运行 `rc-service`")?;
    check("rc-service", args.last().copied().unwrap_or(""), out)
}

/// 用户的 runsvdir 所运行服务的目录：`$SVDIR`（`sv` 也读取它），
/// 否则为 `~/service`（Void Linux 的默认设置）。
fn runit_svdir() -> Result<PathBuf> {
    match env::var_os("SVDIR") {
        Some(dir) if !dir.is_empty() => Ok(PathBuf::from(dir)),
        _ => Ok(home()?.join("service")),
    }
}

/// 有某个 `runsvdir` 进程正在运行 `svdir` 中的服务时返回 true。
fn runsvdir_running(svdir: &Path) -> bool {
    let want = fs::canonicalize(svdir).unwrap_or_else(|_| svdir.to_path_buf());
    let Ok(procs) = fs::read_dir("/proc") else {
        return false;
    };
    procs.flatten().any(|proc| {
        let Ok(cmdline) = fs::read(proc.path().join("cmdline")) else {
            return false;
        };
        let mut args = cmdline
            .split(|&b| b == 0)
            .map(|arg| String::from_utf8_lossy(arg).into_owned());
        let is_runsvdir = args
            .next()
            .is_some_and(|prog| prog.rsplit('/').next() == Some("runsvdir"));
        // `runsvdir [-P] dir [log]`
        is_runsvdir
            && args.any(|arg| {
                let path = Path::new(&arg);
                path.is_absolute()
                    && fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()) == want
            })
    })
}

/// 本系统存放 runit 服务目录的位置，以及正在运行的服务所在目录
/// （Void：/etc/sv、/var/service；Artix：/etc/runit/sv、/run/runit/service；
/// Debian 和 Alpine：/etc/sv、/etc/service）。
fn runit_system_dirs() -> (&'static str, &'static str) {
    let defs = if Path::new("/etc/runit/sv").is_dir() {
        "/etc/runit/sv"
    } else {
        "/etc/sv"
    };
    let enabled = ["/var/service", "/run/runit/service", "/etc/service"]
        .into_iter()
        .find(|dir| Path::new(dir).is_dir())
        .unwrap_or("/var/service");
    (defs, enabled)
}

/// 等待直到 `path` 存在。
fn wait_for(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    while !path.exists() {
        if std::time::Instant::now() > deadline {
            bail!("等待 {} 超时", path.display());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// `path` 存在，或它是一个链接（即使指向不存在的目标）时返回 true。
fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn remove(path: &Path) -> Result<()> {
    fs::remove_file(path).with_context(|| format!("删除 {} 失败", path.display()))
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("把 {} 设为可执行失败", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link).with_context(|| {
        format!(
            "创建从 {} 到 {} 的链接失败",
            link.display(),
            target.display()
        )
    })
}

#[cfg(not(unix))]
fn symlink(_target: &Path, link: &Path) -> Result<()> {
    bail!("无法为 {} 创建链接：不是 Unix 系统", link.display())
}

fn path_str(path: &Path) -> Result<String> {
    path.to_str().map(String::from).context("路径不是 UTF-8")
}

fn write_file(path: &Path, contents: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
    }
    fs::write(path, contents).with_context(|| format!("写入 {} 失败", path.display()))
}

fn output(program: &str, args: &[&str]) -> Result<Output> {
    Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("无法运行 `{program}`"))
}

/// 运行系统工具；失败时返回包含其输出的错误。
fn run(program: &str, args: &[&str]) -> Result<Output> {
    let out = output(program, args)?;
    check(program, args.first().copied().unwrap_or(""), out)
}

/// 返回 `out`；如果 `program` 失败，则返回包含其输出的错误。
fn check(program: &str, what: &str, out: Output) -> Result<Output> {
    if !out.status.success() {
        let mut message = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if message.is_empty() {
            message = String::from_utf8_lossy(&out.stdout).trim().to_string();
        }
        bail!("`{program} {what}` 失败：{message}");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(repo: &str, exe: &str, log: Option<&str>) -> Service {
        Service {
            manager: Manager::Systemd,
            name: service_name(repo),
            args: ["-C", repo, "watch"]
                .into_iter()
                .chain(log.into_iter().flat_map(|log| ["--log-file", log]))
                .map(String::from)
                .collect(),
            lock_dir: PathBuf::new(),
            locks: &["daemon"],
            exe: PathBuf::from(exe),
            log_file: log.map(PathBuf::from),
            path_env: Some("/usr/local/bin:/usr/bin".to_string()),
        }
    }

    #[test]
    fn names_are_readable_stable_and_unique_per_path() {
        assert_eq!(
            service_name("/home/me/code/My Project"),
            service_name("/home/me/code/My Project")
        );
        assert!(service_name("/home/me/code/My Project").starts_with("gitsync-my-project-"));
        assert_ne!(service_name("/a/demo"), service_name("/b/demo"));
        assert!(service_name("C:/Users/me/repos/Demo").starts_with("gitsync-demo-"));
        // 永远固定不变：路径的 FNV-1a 值。
        assert_eq!(service_name("/a/demo"), "gitsync-demo-f4e174a9");
        assert!(service_name("/").starts_with("gitsync-repo-"));
    }

    #[test]
    fn systemd_unit_quotes_paths() {
        let unit = service("/home/me/my repo", "/home/me/.local/bin/gitsync", None).systemd_unit();
        assert!(
            unit.contains(
                "ExecStart=\"/home/me/.local/bin/gitsync\" \"-C\" \"/home/me/my repo\" \"watch\"\n"
            ),
            "{unit}"
        );
        assert!(unit.contains("Environment=\"PATH=/usr/local/bin:/usr/bin\"\n"));
        assert!(unit.contains("WantedBy=default.target"));
        let odd = service("/home/me/100% $HOME", "/bin/gitsync", None).systemd_unit();
        assert!(odd.contains("\"/home/me/100%% $$HOME\""), "{odd}");
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(sh_quote("/a b/c"), "'/a b/c'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote("$HOME"), "'$HOME'");
    }

    #[test]
    fn openrc_script_quotes_for_eval() {
        let script = service(
            "/home/me/it's mine",
            "/home/me/my bin/gitsync",
            Some("/home/me/.local/state/gitsync/logs/x.log"),
        )
        .openrc_script();
        assert!(script.starts_with("#!/sbin/openrc-run\n"), "{script}");
        assert!(script.contains("supervisor=supervise-daemon\n"));
        assert!(
            script.contains(r#"command=''\''/home/me/my bin/gitsync'\'''"#),
            "{script}"
        );
        assert!(
            script.contains(
                r#"command_args=''\''-C'\'' '\''/home/me/it'\''\'\'''\''s mine'\'' '\''watch'\'' "#
            ),
            "{script}"
        );
        assert!(
            script
                .contains(r#"supervise_daemon_args='--env '\''PATH=/usr/local/bin:/usr/bin'\'''"#),
            "{script}"
        );
        assert!(script.contains("respawn_max=0\n"));
    }

    #[test]
    fn runit_scripts() {
        let run = service(
            "/home/me/my repo",
            "/home/me/.local/bin/gitsync",
            Some("/home/me/.local/state/gitsync/logs/x.log"),
        )
        .runit_run();
        assert!(
            run.contains("export PATH='/usr/local/bin:/usr/bin'\n"),
            "{run}"
        );
        assert!(
            run.contains(
                "exec '/home/me/.local/bin/gitsync' '-C' '/home/me/my repo' 'watch' \
                 '--log-file' '/home/me/.local/state/gitsync/logs/x.log' 2>&1\n"
            ),
            "{run}"
        );
        assert!(Service::runit_finish().contains("0:* | 130:* | -1:15 | -1:2) ;;"));
    }

    #[test]
    fn launchd_plist_lists_arguments() {
        let plist = service(
            "/Users/me/a&b",
            "/opt/homebrew/bin/gitsync",
            Some("/Users/me/Library/Logs/gitsync/x.log"),
        )
        .launchd_plist();
        assert!(
            plist.contains("<string>/Users/me/a&amp;b</string>"),
            "{plist}"
        );
        assert!(plist.contains("<string>--log-file</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
    }

    #[test]
    fn windows_task_runs_hidden_and_on_battery() {
        let xml = service(
            "C:/Users/me/repos/My Demo",
            r"C:\Users\me\.cargo\bin\gitsync.exe",
            Some(r"C:\Users\me\AppData\Local\gitsync\logs\x.log"),
        )
        .windows_task_xml(r"AzureAD\Me");
        assert!(xml.contains(r"<UserId>AzureAD\Me</UserId>"));
        assert!(xml.contains(r"\System32\conhost.exe</Command>"), "{xml}");
        assert!(xml.contains(
            r#"<Arguments>--headless C:\Users\me\.cargo\bin\gitsync.exe -C &quot;C:/Users/me/repos/My Demo&quot; watch --log-file C:\Users\me\AppData\Local\gitsync\logs\x.log</Arguments>"#
        ), "{xml}");
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
    }

    #[test]
    fn windows_quoting() {
        assert_eq!(windows_quote(r"C:\a\b"), r"C:\a\b");
        assert_eq!(windows_quote(r"C:\my dir\"), r#""C:\my dir\\""#);
        assert_eq!(windows_quote(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(windows_quote(""), r#""""#);
    }
}
