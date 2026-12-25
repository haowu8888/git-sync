//! 每个仓库的进程锁：`.git/gitsync-<name>.lock`，由运行中的 gitsync 进程持有
//! （一个 `watch`、一个 Windows 服务循环），进程 id 写在 `.git/gitsync-<name>.pid`。
//! 进程结束时（即使崩溃）操作系统会释放锁，因此不会有失效的残留锁。

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// 此值存在期间一直持有锁。
pub struct ProcessLock {
    _file: File,
}

impl ProcessLock {
    /// 获取锁；如果已被其他进程持有则返回 `None`。
    pub fn acquire(dir: &Path, name: &str) -> Result<Option<Self>> {
        // `is_held` 会短暂占用锁，因此稍等再确认。
        let deadline = Instant::now() + Duration::from_millis(200);
        Self::acquire_until(dir, name, deadline)
    }

    /// 获取锁，被占用时最多等待 5 秒。
    pub fn wait(dir: &Path, name: &str) -> Result<Self> {
        fs::create_dir_all(dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
        match Self::acquire_until(dir, name, Instant::now() + Duration::from_secs(5))? {
            Some(lock) => Ok(lock),
            None => bail!("{} 正被其他 gitsync 命令占用，请重试", dir.display()),
        }
    }

    fn acquire_until(dir: &Path, name: &str, deadline: Instant) -> Result<Option<Self>> {
        let file = open(dir, name)?;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() > deadline => return Ok(None),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
                Err(TryLockError::Error(err)) => {
                    return Err(err).with_context(|| format!("锁定 {name} 失败"))
                }
            }
        }
        // 使用单独的文件：在 Windows 上，其他进程无法读取被锁定的文件。
        let pid_file = dir.join(format!("gitsync-{name}.pid"));
        fs::write(&pid_file, std::process::id().to_string())
            .with_context(|| format!("写入 {} 失败", pid_file.display()))?;
        Ok(Some(Self { _file: file }))
    }

    /// 当前有进程持有该锁时返回 true。
    pub fn is_held(dir: &Path, name: &str) -> Result<bool> {
        let path = dir.join(format!("gitsync-{name}.lock"));
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err).with_context(|| format!("打开 {} 失败", path.display())),
        };
        // 共享锁：同时查看的几个进程不会把彼此当成持有者。
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(err)) => {
                Err(err).with_context(|| format!("锁定 {} 失败", path.display()))
            }
        }
    }

    /// 当前持有锁的进程 id（如果有，并且它写入了 id）。
    pub fn holder(dir: &Path, name: &str) -> Result<Option<u32>> {
        if !Self::is_held(dir, name)? {
            return Ok(None);
        }
        // 只有锁被持有时才可信：否则该文件可能是过期的。
        let pid = fs::read_to_string(dir.join(format!("gitsync-{name}.pid"))).unwrap_or_default();
        Ok(Some(pid.trim().parse().unwrap_or(0)).filter(|&pid| pid != 0))
    }
}

/// 做快照、应用对端改动、解决冲突期间持有，返回值释放时解锁。这些操作不能交错：
/// 对只应用了一半的工作区做快照，在对端看来就像是冲突。`watch` 和 `resolve` 是不同的
/// 进程，因此用文件锁。
pub fn repo_lock(git_dir: &Path) -> Result<File> {
    let file = open(git_dir, "work")?;
    file.lock().context("锁定仓库失败")?;
    Ok(file)
}

fn open(dir: &Path, name: &str) -> Result<File> {
    let path = dir.join(format!("gitsync-{name}.lock"));
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("打开 {} 失败", path.display()))
}

/// 整个替换 `path` 的内容，读取方不会看到写了一半的文件。调用方持有相应的锁。
pub(crate) fn replace_file(path: &Path, text: &str) -> Result<()> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let write = || {
        fs::write(&tmp, text)?;
        // Windows 上，其他进程正在读取时可能暂时不能替换。
        for _ in 0..20 {
            match fs::rename(&tmp, path) {
                Err(err) if cfg!(windows) && err.kind() == ErrorKind::PermissionDenied => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                other => return other,
            }
        }
        fs::rename(&tmp, path)
    };
    write().with_context(|| format!("写入 {} 失败", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checking_does_not_get_in_the_way_of_taking_the_lock() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(!ProcessLock::is_held(dir.path(), "x").unwrap());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        let stop = std::sync::atomic::AtomicBool::new(false);
        let stop = &stop;
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                        let _ = ProcessLock::is_held(dir.path(), "x");
                        // 实际上各处每 100 毫秒才检查一次；完全不停的话，慢的磁盘上锁一直被占用。
                        std::thread::sleep(Duration::from_millis(5));
                    }
                });
            }
            let taken = (0..50).all(|_| ProcessLock::acquire(dir.path(), "x").unwrap().is_some());
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(taken);
        });
        let _lock = ProcessLock::acquire(dir.path(), "x").unwrap().unwrap();
        assert!(ProcessLock::is_held(dir.path(), "x").unwrap());
        assert!(ProcessLock::acquire(dir.path(), "x").unwrap().is_none());
    }
}
