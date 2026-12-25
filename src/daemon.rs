//! `gitsync daemon`：每台机器一个的后台服务（DESIGN.md §9）。为 `folders.toml` 中每个
//! 启用的目录运行一个 `gitsync watch`，停止后 10 秒重新启动；并接受已配对机器的
//! 启动、停止请求（见 [`crate::control`]）。

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use tracing::{info, warn};

use crate::access::{self, Access, FolderAccess};
use crate::config::Config;
use crate::control;
use crate::folders::Folders;
use crate::git::Git;
use crate::identity::config_dir;
use crate::lock::ProcessLock;
use crate::log_file::modified;
use crate::service::service_name;
use crate::text::{error_text, exit_text};
use crate::update::{self, VERSION};
use crate::watch;

/// 多久检查一次各个 watch 和它们的配置。
const TICK: Duration = Duration::from_millis(500);
/// 多久看一次 `folders.toml` 是否被修改。用户点了开关正在等着，因此更频繁；只读取它的修改时间。
const GLANCE: Duration = Duration::from_millis(100);
const RETRY: Duration = Duration::from_secs(10);
/// 等待 watch 正常结束的时间，之后强制结束。
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// 出现这个文件时后台服务停止。Windows 没有 SIGTERM，用它代替。
const STOP_FILE: &str = "gitsync-daemon.stop";

fn version_file(dir: &Path) -> PathBuf {
    dir.join("gitsync-daemon.version")
}

/// 最近一次启动的后台服务的版本；用于在安装新版后更新它。
pub fn running_version() -> Option<String> {
    fs::read_to_string(version_file(&config_dir().ok()?)).ok()
}

/// 请后台服务停止，并等它结束正在进行的操作。没有按时停止时返回 false。
pub fn ask_to_stop(dir: &Path) -> Result<bool> {
    if !ProcessLock::is_held(dir, "daemon")? {
        return Ok(true);
    }
    let file = dir.join(STOP_FILE);
    fs::write(&file, "").with_context(|| format!("写入 {} 失败", file.display()))?;
    let deadline = Instant::now() + STOP_TIMEOUT + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !ProcessLock::is_held(dir, "daemon")? {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = fs::remove_file(&file);
    Ok(false)
}

/// 本机的后台服务是否在运行。
pub fn is_running() -> Result<bool> {
    let dir = config_dir()?;
    Ok(dir.is_dir() && ProcessLock::is_held(&dir, "daemon")?)
}

/// 后台服务是否在等待用户允许它访问目录 `folder`。
pub fn needs_permission(folder: &str) -> bool {
    config_dir().is_ok_and(|dir| access::is_waiting(&dir, folder))
}

/// 某个目录的 watch 写日志的位置。
pub fn log_path(folder: &str) -> Result<PathBuf> {
    Ok(config_dir()?
        .join("logs")
        .join(format!("{}.log", service_name(folder))))
}

/// 运行直到收到停止信号。`to_files` 为 false 时，watch 的日志也写到标准输出
/// （systemd 的 journal）。
pub fn run(to_files: bool) -> Result<()> {
    let dir = config_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
    let Some(_lock) = ProcessLock::acquire(&dir, "daemon")? else {
        bail!("本机的 gitsync 后台服务已在运行");
    };
    let version = version_file(&dir);
    fs::write(&version, VERSION).with_context(|| format!("写入 {} 失败", version.display()))?;
    let stop_file = dir.join(STOP_FILE);
    let _ = fs::remove_file(&stop_file); // 上次没有来得及处理的
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst))?;

    match control::start() {
        Ok(port) => info!("后台服务已启动，在 TCP 端口 {port} 上接受已配对机器的启动和停止请求"),
        Err(err) => warn!("{}；其他机器不能远程启动本机的同步", error_text(&err)),
    }

    update::watch_for_updates();

    let mut daemon = Daemon {
        dir: dir.clone(),
        exe: env::current_exe().context("找不到 gitsync 程序")?,
        to_files,
        running: HashMap::new(),
        retry: HashMap::new(),
        warned: HashSet::new(),
        folders: Folders::default(),
        access: FolderAccess::new(&dir),
    };
    let list = Folders::file()?;
    let mut next = Instant::now();
    let mut seen = None;
    while !stop.load(Ordering::SeqCst) && fs::remove_file(&stop_file).is_err() {
        // 先取修改时间再读取内容：之间的修改下次还会发现。
        let now = modified(&list);
        if now != seen || Instant::now() >= next {
            seen = now;
            daemon.tick();
            next = Instant::now() + TICK;
        }
        std::thread::sleep(GLANCE);
    }
    info!("后台服务正在停止");
    end_all(daemon.running.into_values().map(|r| r.child).collect());
    std::process::exit(130);
}

/// 一个目录的 watch，以及启动它时配置文件的修改时间。
struct Running {
    child: Child,
    config: PathBuf,
    modified: Option<SystemTime>,
}

struct Daemon {
    /// 数据目录。
    dir: PathBuf,
    exe: PathBuf,
    to_files: bool,
    running: HashMap<String, Running>,
    /// 在此之前不要启动。
    retry: HashMap<String, Instant>,
    /// 每个问题只记录一次，解决后再次出现时重新记录。
    warned: HashSet<String>,
    folders: Folders,
    access: FolderAccess,
}

impl Daemon {
    fn tick(&mut self) {
        match Folders::load() {
            Ok(folders) => {
                self.folders = folders;
                self.warned.remove("folders");
            }
            // 保持现状，等文件改好。
            Err(err) => self.warn_once("folders", &error_text(&err)),
        }
        let wanted: Vec<String> = self
            .folders
            .folders
            .iter()
            .filter(|folder| folder.enabled)
            .map(|folder| folder.path.clone())
            .collect();

        let unwanted: Vec<String> = self
            .running
            .keys()
            .filter(|path| !wanted.contains(path))
            .cloned()
            .collect();
        // 配置文件改变后重新启动，以使用新的配置。
        let changed: Vec<String> = self
            .running
            .iter()
            .filter(|(path, r)| wanted.contains(path) && modified(&r.config) != r.modified)
            .map(|(path, _)| path.clone())
            .collect();
        let mut ending = Vec::new();
        for path in changed {
            info!("{path} 的配置已改变，重新启动同步");
            ending.extend(self.running.remove(&path).map(|r| r.child));
        }
        for path in unwanted {
            info!("停止同步 {path}");
            ending.extend(self.running.remove(&path).map(|r| r.child));
        }
        end_all(ending);
        self.retry.retain(|path, _| wanted.contains(path));
        self.access.retain(&wanted);

        for path in wanted {
            if let Some(running) = self.running.get_mut(&path) {
                match running.child.try_wait() {
                    Ok(None) => continue,
                    Ok(Some(status)) => warn!(
                        "{path} 的同步已停止（{}）；10 秒后重新启动",
                        exit_text(status)
                    ),
                    Err(err) => warn!("无法检查 {path} 的同步：{err}"),
                }
                self.running.remove(&path);
                self.retry.insert(path, Instant::now() + RETRY);
                continue;
            }
            if self.retry.get(&path).is_some_and(|at| Instant::now() < *at) {
                continue;
            }
            match self.access.check(&path) {
                Access::Ready => {}
                access => {
                    if access::is_waiting(&self.dir, &path) {
                        self.warn_once(&path, &format!("等待授权：{path}：{}", access::advice()));
                    }
                    if access == Access::Denied {
                        self.retry.insert(path, Instant::now() + RETRY);
                    }
                    continue;
                }
            }
            match self.launch(&path) {
                Ok(running) => {
                    info!("开始同步 {path}");
                    self.warned.remove(&path);
                    self.retry.remove(&path);
                    self.running.insert(path, running);
                }
                Err(err) => {
                    self.warn_once(&path, &format!("无法同步 {path}：{}", error_text(&err)));
                    self.retry.insert(path, Instant::now() + RETRY);
                }
            }
        }
    }

    fn warn_once(&mut self, about: &str, message: &str) {
        if self.warned.insert(about.to_string()) {
            warn!("{message}（会继续自动重试，不再重复提示）");
        }
    }

    fn launch(&self, path: &str) -> Result<Running> {
        if !Path::new(path).is_dir() {
            bail!("目录不存在");
        }
        let git = Git::new(path);
        if watch::is_running(&git)? {
            bail!("已有另一个 gitsync watch 在运行");
        }
        let config = Config::path(&git)?;
        let modified = modified(&config);
        let mut command = Command::new(&self.exe);
        command
            .arg("-C")
            .arg(path)
            .args(["watch", "--until-stdin-closes"])
            .stdin(Stdio::piped());
        if self.to_files {
            let log = log_path(path)?;
            if let Some(dir) = log.parent() {
                fs::create_dir_all(dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
            }
            command
                .arg("--log-file")
                .arg(&log)
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
        }
        let mut child = command.spawn().context("无法启动 gitsync watch")?;
        // 启动失败的原因等，写到后台服务的日志中。
        if let Some(errors) = child.stderr.take() {
            let path = path.to_string();
            std::thread::spawn(move || {
                // 中文 Windows 的系统消息可能不是 UTF-8。必须一直读下去：管道关闭后，
                // 那边再输出就会出错。
                let mut errors = BufReader::new(errors);
                let mut line = Vec::new();
                while errors.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                    warn!("{path}：{}", String::from_utf8_lossy(&line).trim_end());
                    line.clear();
                }
            });
        }
        Ok(Running {
            child,
            config,
            modified,
        })
    }
}

/// 结束这些 watch：关闭它们的标准输入，请它们完成正在进行的操作后结束，之后再强制结束。
fn end_all(mut children: Vec<Child>) {
    for child in &mut children {
        drop(child.stdin.take());
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    for child in &mut children {
        while matches!(child.try_wait(), Ok(None)) {
            if Instant::now() > deadline {
                kill(child);
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn kill(child: &mut Child) {
    if cfg!(windows) {
        // 连同它启动的 git 一起结束。
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}
