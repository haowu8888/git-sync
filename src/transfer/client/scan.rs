use super::*;
use crate::transfer::protocol::{validate_name, RootEntry};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

pub(super) struct LocalFile {
    pub entry: FileEntry,
    pub disk_path: PathBuf,
}

pub(super) struct ScanResult {
    pub roots: Vec<RootEntry>,
    pub dirs: Vec<String>,
    pub files: Vec<LocalFile>,
    pub source_paths: Vec<String>,
}

// Windows 先解析父目录再拼文件名，避免系统将真实的 nul 文件解释为设备。
fn input_path(raw: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    if let (Some(parent), Some(name)) = (raw.parent(), raw.file_name()) {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        return Ok(fs::canonicalize(parent)?.join(name));
    }
    Ok(fs::canonicalize(raw)?)
}

pub(super) fn scan_inputs(inputs: &[PathBuf]) -> Result<ScanResult> {
    let mut roots = Vec::new();
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut source_paths = Vec::new();
    let mut used_root_names = HashSet::new();

    for raw in inputs {
        let disk_path =
            input_path(raw).with_context(|| format!("解析发送路径 {} 失败", raw.display()))?;
        let meta =
            fs::metadata(&disk_path).with_context(|| format!("无法读取 {}", raw.display()))?;
        let base_name = raw
            .file_name()
            .or_else(|| disk_path.file_name())
            .and_then(|s| s.to_str())
            .with_context(|| format!("无法获取 {} 的名称", raw.display()))?;
        validate_name(base_name)?;
        let root_name = deduplicate_name(base_name, meta.is_dir(), &mut used_root_names);
        source_paths.push(raw.to_string_lossy().into_owned());

        if meta.is_dir() {
            let before = files.len();
            dirs.push(root_name.clone());
            walk_dir(&disk_path, &root_name, &mut (&mut dirs, &mut files))?;
            let dir_size: u64 = files[before..].iter().map(|f| f.entry.size).sum();
            roots.push(RootEntry {
                name: root_name,
                is_dir: true,
                size: dir_size,
            });
        } else if meta.is_file() {
            let entry = make_file_entry(root_name.clone(), &meta);
            roots.push(RootEntry {
                name: root_name,
                is_dir: false,
                size: entry.size,
            });
            files.push(LocalFile { entry, disk_path });
        } else {
            bail!("不支持发送特殊文件：{}", raw.display());
        }
    }

    dirs.sort();
    files.sort_by(|a, b| a.entry.path.cmp(&b.entry.path));
    Ok(ScanResult {
        roots,
        dirs,
        files,
        source_paths,
    })
}

fn walk_dir(
    disk_dir: &Path,
    rel_prefix: &str,
    output: &mut (&mut Vec<String>, &mut Vec<LocalFile>),
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(disk_dir)
        .with_context(|| format!("读取目录 {} 失败", disk_dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("读取目录 {} 失败", disk_dir.display()))?;
    entries.sort_by_key(|e| e.file_name());

    for item in entries {
        let file_type = item.file_type()?;
        // 跳过目录内部的符号链接，避免循环链接或越界读取目录外的文件。
        if file_type.is_symlink() {
            continue;
        }
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            bail!("目录 {} 中存在非 UTF-8 文件名", disk_dir.display());
        };
        validate_name(name)?;
        let rel = format!("{rel_prefix}/{name}");
        let path = item.path();
        if file_type.is_dir() {
            output.0.push(rel.clone());
            walk_dir(&path, &rel, output)?;
        } else if file_type.is_file() {
            let meta = item
                .metadata()
                .with_context(|| format!("读取文件信息 {} 失败", path.display()))?;
            output.1.push(LocalFile {
                entry: make_file_entry(rel, &meta),
                disk_path: path,
            });
        }
    }
    Ok(())
}

fn make_file_entry(rel: String, meta: &fs::Metadata) -> FileEntry {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777
    };
    #[cfg(not(unix))]
    let mode = 0;
    FileEntry {
        path: rel,
        size: meta.len(),
        mtime,
        mode,
    }
}

fn deduplicate_name(name: &str, is_dir: bool, used: &mut HashSet<String>) -> String {
    if used.insert(name.to_string()) {
        return name.to_string();
    }
    let (stem, ext) = if is_dir {
        (name, "")
    } else {
        match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s, e),
            _ => (name, ""),
        }
    };
    for i in 1..=10_000 {
        let candidate = if ext.is_empty() {
            format!("{stem} ({i})")
        } else {
            format!("{stem} ({i}).{ext}")
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    name.to_string()
}
