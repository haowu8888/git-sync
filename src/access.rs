//! 确认后台服务能读取各个目录。macOS 第一次访问“桌面”“文稿”等文件夹时会弹窗询问用户，
//! 在用户回答之前，读取会一直等待；程序更新之后还会再问。因此在单独的线程中读取，
//! 不耽误其他目录，并把正在等待的目录写入文件，供 `gitsync status` 等命令说明原因。

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// 每行一个等待授权的目录。
const FILE: &str = "gitsync-daemon.waiting";
/// 通常立即就能读取；更久则先处理其他目录。
const QUICK: Duration = Duration::from_millis(300);
/// 超过这么久，就认为正在等待用户授权。
const SLOW: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub enum Access {
    Ready,
    /// 还没有结果。
    Pending,
    /// 用户或系统拒绝了访问。
    Denied,
}

pub struct FolderAccess {
    file: PathBuf,
    read: fn(&str) -> io::Result<()>,
    checks: HashMap<String, (Instant, Receiver<io::Result<()>>)>,
    waiting: BTreeSet<String>,
}

impl FolderAccess {
    pub fn new(dir: &Path) -> Self {
        Self::with(dir, |path| fs::read_dir(path).map(|_| ()))
    }

    fn with(dir: &Path, read: fn(&str) -> io::Result<()>) -> Self {
        let file = dir.join(FILE);
        let _ = fs::remove_file(&file); // 上次运行留下的
        Self {
            file,
            read,
            checks: HashMap::new(),
            waiting: BTreeSet::new(),
        }
    }

    /// 能否读取目录 `path`。重复调用，直到结果不再是 `Pending`。
    pub fn check(&mut self, path: &str) -> Access {
        let (since, result) = self.checks.entry(path.to_string()).or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            let (read, path) = (self.read, path.to_string());
            std::thread::spawn(move || tx.send(read(&path)));
            (Instant::now(), rx)
        });
        let wait = match since.elapsed() < QUICK {
            true => QUICK,
            false => Duration::ZERO,
        };
        let access = match result.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) if since.elapsed() < SLOW => return Access::Pending,
            Err(RecvTimeoutError::Timeout) => Access::Pending,
            Ok(Err(err)) if err.kind() == io::ErrorKind::PermissionDenied => Access::Denied,
            // 其他问题（例如目录不存在）在启动同步时报告。
            Ok(_) | Err(RecvTimeoutError::Disconnected) => Access::Ready,
        };
        if access != Access::Pending {
            self.checks.remove(path);
        }
        let changed = match access {
            Access::Ready => self.waiting.remove(path),
            _ => self.waiting.insert(path.to_string()),
        };
        if changed {
            self.save();
        }
        access
    }

    /// 只保留 `wanted` 中的目录。
    pub fn retain(&mut self, wanted: &[String]) {
        self.checks.retain(|path, _| wanted.contains(path));
        let before = self.waiting.len();
        self.waiting.retain(|path| wanted.contains(path));
        if self.waiting.len() != before {
            self.save();
        }
    }

    fn save(&self) {
        // 只用于提示，写不了也不影响同步。
        let lines: String = self
            .waiting
            .iter()
            .map(|path| format!("{path}\n"))
            .collect();
        let _ = fs::write(&self.file, lines);
    }
}

/// 后台服务是否因为没有权限而不能同步目录 `folder`。只在它运行时有意义。
pub fn is_waiting(dir: &Path, folder: &str) -> bool {
    let text = fs::read_to_string(dir.join(FILE)).unwrap_or_default();
    text.lines().any(|line| line == folder)
}

/// 没有权限时告诉用户该怎么做。
pub fn advice() -> &'static str {
    match cfg!(target_os = "macos") {
        true => {
            "请在 macOS 弹窗中点“允许”；没有弹窗时，在系统设置的“隐私与安全性 → 文件与文件夹”中允许 gitsync"
        }
        false => "后台服务没有权限读取这个目录",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `slow` 模拟等待用户点击弹窗。
    fn read(path: &str) -> io::Result<()> {
        match path {
            "slow" => std::thread::sleep(Duration::from_millis(3000)),
            "denied" => return Err(io::ErrorKind::PermissionDenied.into()),
            "missing" => return Err(io::ErrorKind::NotFound.into()),
            _ => {}
        }
        Ok(())
    }

    #[test]
    fn a_folder_waiting_for_the_user_does_not_hold_up_others() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut access = FolderAccess::with(dir.path(), read);
        let waiting = |folder| is_waiting(dir.path(), folder);
        let start = Instant::now();
        assert_eq!(access.check("slow"), Access::Pending);
        assert_eq!(access.check("fine"), Access::Ready);
        assert_eq!(access.check("missing"), Access::Ready);
        assert_eq!(access.check("denied"), Access::Denied);
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(waiting("denied") && !waiting("slow") && !waiting("fine"));

        std::thread::sleep(SLOW);
        assert_eq!(access.check("slow"), Access::Pending);
        assert!(waiting("slow"));
        while access.check("slow") == Access::Pending {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!waiting("slow"), "forgotten once the user allows it");

        access.retain(&[]);
        assert!(!waiting("denied"));
    }
}
