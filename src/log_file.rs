//! `gitsync watch --log-file` 使用的日志文件，供没有终端的后台服务使用
//! （Windows 和 macOS 上 gitsync 也不写入系统日志）。超过大小上限时将其改名为
//! `<name>.old` 并新建文件，因此不会占满磁盘。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};

/// 日志重新开始的大小（上一份保留为 `.old`）。
const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// 打开日志以便追加。Windows 自带的 PowerShell 只有在文件带 BOM 时才按 UTF-8 读取，
/// 否则中文会显示成乱码，因此在 Windows 上新建的日志以 BOM 开头。
pub(crate) fn open_append(path: &Path) -> io::Result<File> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    if cfg!(windows) && file.metadata()?.len() == 0 {
        file.write_all("\u{feff}".as_bytes())?;
    }
    Ok(file)
}

pub(crate) fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

pub struct LogFile {
    path: PathBuf,
    file: Option<File>,
    size: u64,
}

impl LogFile {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
        }
        let mut log = Self {
            path: path.to_path_buf(),
            file: None,
            size: 0,
        };
        log.reopen()
            .with_context(|| format!("打开日志文件 {} 失败", path.display()))?;
        Ok(log)
    }

    fn reopen(&mut self) -> io::Result<()> {
        let file = open_append(&self.path)?;
        self.size = file.metadata()?.len();
        self.file = Some(file);
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        // 先关闭：Windows 不能重命名已打开的文件。
        self.file = None;
        let mut old = self.path.clone().into_os_string();
        old.push(".old");
        fs::rename(&self.path, old)?;
        self.reopen()
    }
}

impl Write for LogFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.size > 0 && self.size + buf.len() as u64 > MAX_BYTES {
            // 如果轮转失败，继续追加到当前文件。
            if self.rotate().is_err() && self.file.is_none() {
                self.reopen()?;
            }
        }
        let file = self.file.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        let written = file.write(buf)?;
        self.size += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.file.as_mut() {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_over_when_full_keeping_the_previous_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs").join("watch.log");
        let mut log = LogFile::open(&path).unwrap();
        // Windows 上每个新日志以 3 字节的 BOM 开头。
        let bom = if cfg!(windows) { 3 } else { 0 };
        let line = vec![b'x'; 1024 * 1024 - bom];
        for _ in 0..6 {
            log.write_all(&line).unwrap();
        }
        log.flush().unwrap();
        let size = |path: &Path| fs::metadata(path).unwrap().len() as usize;
        assert_eq!(size(&path), bom + line.len());
        let old = dir.path().join("logs").join("watch.log.old");
        assert_eq!(size(&old), bom + 5 * line.len());
    }
}
