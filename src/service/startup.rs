//! 自动启动由系统服务定义决定。切换时保留当前进程，安装或升级才重启。
use super::*;

impl Service {
    /// 未安装时，沿用 service install 的默认行为。
    pub fn install(&self) -> Result<()> {
        let autostart = !self.installed()? || self.autostart()?;
        self.register(autostart)?;
        if !self.can_start() {
            return Ok(());
        }
        match self.manager {
            Manager::Systemd => {
                run("systemctl", &["--user", "restart", &self.unit()])?;
            }
            Manager::OpenRc => {
                rc_service(&[&self.name, "restart"])?;
            }
            Manager::Runit => {
                let action = if self.state()?.running {
                    "restart"
                } else {
                    "up"
                };
                run("sv", &[action, &path_str(&self.runit_link()?)?])?;
            }
            Manager::Launchd | Manager::TaskScheduler => {
                if self.state()?.running {
                    self.stop()?;
                }
                self.start()?;
            }
        }
        Ok(())
    }

    pub fn autostart(&self) -> Result<bool> {
        match self.manager {
            Manager::TaskScheduler => {
                let out = run("schtasks", &["/Query", "/TN", &self.name, "/XML"])?;
                task_autostart(&out.stdout)
            }
            Manager::Launchd => Ok(self.launchd_plist_path()?.try_exists()?),
            Manager::Systemd => {
                let out = output("systemctl", &["--user", "is-enabled", &self.unit()])?;
                match String::from_utf8_lossy(&out.stdout).trim() {
                    "enabled" => Ok(true),
                    "disabled" | "enabled-runtime" | "masked" => Ok(false),
                    _ => {
                        check("systemctl", "is-enabled", out)?;
                        bail!("无法判断 {} 的自启状态", self.unit())
                    }
                }
            }
            Manager::OpenRc => Ok(self.openrc_runlevel_link()?.try_exists()?),
            Manager::Runit => Ok(!self.runit_dir()?.join("down").try_exists()?),
        }
    }

    /// 仅更新系统启动项，手动模式下仍可按需启动。
    pub fn register(&self, autostart: bool) -> Result<()> {
        match self.manager {
            Manager::TaskScheduler => self.register_task(autostart),
            Manager::Launchd => self.register_plist(autostart),
            Manager::Systemd => {
                write_file(&self.systemd_unit_path()?, &self.systemd_unit())?;
                run("systemctl", &["--user", "daemon-reload"])?;
                let action = if autostart { "enable" } else { "disable" };
                run("systemctl", &["--user", action, &self.unit()])?;
                Ok(())
            }
            Manager::OpenRc => self.register_openrc(autostart),
            Manager::Runit => self.register_runit(autostart),
        }
    }

    fn register_task(&self, autostart: bool) -> Result<()> {
        let xml = self.task_xml(&windows_user()?, autostart);
        // schtasks 以带字节顺序标记的 UTF-16 读取任务定义。
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
        let file = env::temp_dir().join(format!("{}-{}.xml", self.name, std::process::id()));
        let path = path_str(&file)?;
        let mut xml =
            fs::File::create_new(&file).with_context(|| format!("创建 {} 失败", file.display()))?;
        let written = xml.write_all(&bytes);
        drop(xml);
        let created = written.context("写入计划任务定义失败").and_then(|_| {
            run(
                "schtasks",
                &["/Create", "/TN", &self.name, "/XML", &path, "/F"],
            )
        });
        let cleanup = remove(&file);
        created?;
        cleanup
    }

    // launchctl 可以从 LaunchAgents 外按需 bootstrap。
    fn manual_plist(&self) -> PathBuf {
        self.lock_dir.join(format!("{}.plist", self.name))
    }

    pub(super) fn current_plist(&self) -> Result<PathBuf> {
        let login = self.launchd_plist_path()?;
        if self.locks == ["daemon"] && !login.try_exists()? {
            return Ok(self.manual_plist());
        }
        Ok(login)
    }

    fn register_plist(&self, autostart: bool) -> Result<()> {
        let login = self.launchd_plist_path()?;
        let manual = self.manual_plist();
        let (target, old) = if autostart {
            (login, manual)
        } else {
            (manual, login)
        };
        write_file(&target, &self.launchd_plist())?;
        if old.try_exists()? {
            remove(&old)?;
        }
        Ok(())
    }

    fn register_openrc(&self, autostart: bool) -> Result<()> {
        let help = output("rc-service", &["--help"])?;
        if !String::from_utf8_lossy(&help.stdout).contains("--user") {
            bail!("此 OpenRC 早于 0.60，缺少后台服务需要的用户服务功能；请在自己的启动脚本中运行 `gitsync watch`");
        }
        let script = self.openrc_script_path()?;
        write_file(&script, &self.openrc_script())?;
        make_executable(&script)?;
        let link = self.openrc_runlevel_link()?;
        if autostart && !exists(&link) {
            fs::create_dir_all(link.parent().unwrap())?;
            symlink(&script, &link)?;
        } else if !autostart && exists(&link) {
            remove(&link)?;
        }
        Ok(())
    }

    fn register_runit(&self, autostart: bool) -> Result<()> {
        let dir = self.runit_dir()?;
        for (file, text) in [
            ("run", self.runit_run()),
            ("finish", Self::runit_finish().into()),
        ] {
            write_file(&dir.join(file), &text)?;
            make_executable(&dir.join(file))?;
        }
        let down = dir.join("down");
        let svdir = runit_svdir()?;
        fs::create_dir_all(&svdir)?;
        let link = self.runit_link()?;
        let new = !exists(&link);
        // 新服务先以 down 加入监督，避免在只开启自启时立即启动。
        if new || !autostart {
            write_file(&down, "")?;
        }
        if new {
            symlink(&dir, &link)?;
        }
        if runsvdir_running(&svdir) {
            // runsvdir 每 5 秒查找一次新服务。
            wait_for(&dir.join("supervise/ok"), Duration::from_secs(10))?;
        }
        if autostart && down.try_exists()? {
            remove(&down)?;
        }
        Ok(())
    }
}

pub(super) fn task_autostart(bytes: &[u8]) -> Result<bool> {
    // 重定向的 schtasks 输出可能是 UTF-16LE 或本机代码页；只需要 ASCII 元素名。
    let text = String::from_utf8_lossy(bytes).replace('\0', "");
    let task = text.split_once("<Task ").context("无法识别计划任务 XML")?.1;
    let Some((_, trigger)) = task.split_once("<LogonTrigger") else {
        return Ok(false);
    };
    let (body, _) = trigger
        .split_once("</LogonTrigger>")
        .context("登录触发器不完整")?;
    let enabled = "<Enabled>false</Enabled>";
    Ok(!body.contains(enabled)
        && !task
            .split_once("<Settings>")
            .is_some_and(|(_, settings)| settings.contains(enabled)))
}
