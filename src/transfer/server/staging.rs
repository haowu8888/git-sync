use super::*;
use crate::lock::replace_file;
use crate::transfer::protocol::{unique_dest_path, validate_name, validate_rel_path};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct StagingState {
    /// `rel_path` -> 已校验完成的元数据。
    pub(super) completed: HashMap<String, CompletedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CompletedFile {
    pub(super) size: u64,
    pub(super) mtime: i64,
    pub(super) sha256: String,
}

impl StagingState {
    pub(super) fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("解析断点记录失败"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err.into()),
        }
    }

    pub(super) fn resume(
        &mut self,
        dest: &Path,
        entry: &FileEntry,
        index: usize,
    ) -> Result<Option<ResumeEntry>> {
        let meta = match fs::metadata(dest) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.completed.remove(&entry.path);
                return Ok(None);
            }
            Err(err) => return Err(err.into()),
        };
        let len = meta.len();
        if self.completed.get(&entry.path).is_some_and(|done| {
            done.size == entry.size
                && done.mtime == entry.mtime
                && meta.is_file()
                && len == entry.size
        }) {
            return Ok(Some(ResumeEntry::Complete { index }));
        }
        self.completed.remove(&entry.path);
        if !meta.is_file() || len == 0 || len > entry.size {
            return Ok(None);
        }
        let (prefix_sha256, _) = hash_prefix(&mut File::open(dest)?, len)?;
        Ok(Some(ResumeEntry::Partial {
            index,
            offset: len,
            prefix_sha256,
        }))
    }

    pub(super) fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string(self)?;
        replace_file(path, &text)
    }
}

pub(super) fn validate_manifest(
    roots: &[RootEntry],
    dirs: &[String],
    files: &[FileEntry],
) -> Result<()> {
    if roots.is_empty() {
        bail!("传输清单不能为空");
    }
    let mut root_names = HashSet::new();
    for root in roots {
        validate_name(&root.name)?;
        if !root_names.insert(root.name.as_str()) {
            bail!("传输清单中存在重复的顶层名称：{}", root.name);
        }
    }
    for dir in dirs {
        validate_rel_path(dir)?;
        let top = dir.split('/').next().unwrap_or("");
        if !root_names.contains(top) {
            bail!("目录 {dir:?} 不属于任何顶层项");
        }
    }
    let mut seen_files = HashSet::new();
    for file in files {
        validate_rel_path(&file.path)?;
        let top = file.path.split('/').next().unwrap_or("");
        if !root_names.contains(top) {
            bail!("文件 {:?} 不属于任何顶层项", file.path);
        }
        if !seen_files.insert(file.path.as_str()) {
            bail!("传输清单中存在重复文件：{}", file.path);
        }
    }
    Ok(())
}

pub(super) fn finalize_transfer(
    data_dir: &Path,
    receive_dir: &Path,
    roots: &[RootEntry],
) -> Result<Vec<String>> {
    let mut saved_paths = Vec::with_capacity(roots.len());
    #[cfg(windows)]
    let destination = fs::canonicalize(receive_dir).context("解析接收目录失败")?;
    #[cfg(not(windows))]
    let destination = receive_dir;
    for root in roots {
        let src = data_dir.join(&root.name);
        if !src
            .try_exists()
            .with_context(|| format!("检查暂存项 {} 失败", root.name))?
        {
            if root.is_dir {
                fs::create_dir_all(&src)?;
            } else {
                bail!("暂存文件缺失：{}", root.name);
            }
        }
        let dest = unique_dest_path(&destination, &root.name, root.is_dir)?;
        move_entry(&src, &dest).with_context(|| format!("移动到 {} 失败", dest.display()))?;
        // 桌面端使用用户配置的目录，避免向资源管理器传递内部路径前缀。
        let name = dest.file_name().context("接收目标缺少文件名")?;
        saved_paths.push(receive_dir.join(name).to_string_lossy().into_owned());
    }
    Ok(saved_paths)
}

fn move_entry(src: &Path, dest: &Path) -> Result<()> {
    // Windows 上杀毒软件或索引器可能短暂占用刚写完的文件，稍作重试。
    for attempt in 0..20 {
        match fs::rename(src, dest) {
            Ok(()) => return Ok(()),
            Err(err)
                if cfg!(windows)
                    && err.kind() == std::io::ErrorKind::PermissionDenied
                    && attempt < 19 =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(err.into()),
        }
    }
    fs::rename(src, dest)?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn apply_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if mode & 0o111 != 0 {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o111);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

#[cfg(not(unix))]
pub(super) fn apply_mode(_path: &Path, _mode: u32) {}
