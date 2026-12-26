use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

/// 校验单个名称（顶层文件或文件夹名）是否安全。
pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." {
        bail!("非法文件名：{name:?}");
    }
    if name.contains(['/', '\\', '\0']) {
        bail!("文件名不能包含路径分隔符：{name:?}");
    }
    if name.chars().any(|c| c.is_control()) {
        bail!("文件名不能包含控制字符：{name:?}");
    }
    if is_windows_forbidden_component(name) {
        bail!("文件名包含不受支持的字符：{name:?}");
    }
    Ok(())
}

/// 校验以 `/` 分隔的相对路径是否安全（防路径穿越、绝对路径、盘符等）。
pub fn validate_rel_path(rel: &str) -> Result<()> {
    if rel.is_empty() || rel.starts_with('/') || rel.ends_with('/') {
        bail!("非法相对路径：{rel:?}");
    }
    for part in rel.split('/') {
        validate_name(part)?;
    }
    Ok(())
}

fn is_windows_forbidden_component(part: &str) -> bool {
    // 禁止盘符（如 C:）或控制字符；在 Windows 上额外禁止非法字符。
    if part.len() >= 2 && part.as_bytes()[0].is_ascii_alphabetic() && part.as_bytes()[1] == b':' {
        return true;
    }
    if cfg!(windows) {
        if part.contains(['<', '>', ':', '"', '|', '?', '*']) {
            return true;
        }
        if part.ends_with(['.', ' ']) {
            return true;
        }
    }
    false
}

/// 把校验过的相对路径拼接到基准目录 `base` 下。
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf> {
    validate_rel_path(rel)?;
    let mut out = base.to_path_buf();
    for part in rel.split('/') {
        out.push(part);
    }
    Ok(out)
}

/// 在 `dir` 中为 `name` 分配一个不与现有文件/目录冲突的目标路径。
/// 例如：`foo.txt` → `foo (1).txt`，`folder` → `folder (1)`。
pub fn unique_dest_path(dir: &Path, name: &str, is_dir: bool) -> Result<PathBuf> {
    validate_name(name)?;
    let first = dir.join(name);
    if !first.try_exists()? {
        return Ok(first);
    }
    let (stem, ext) = if is_dir {
        (name, "")
    } else {
        split_filename(name)
    };
    for i in 1..=10_000 {
        let candidate = if ext.is_empty() {
            dir.join(format!("{stem} ({i})"))
        } else {
            dir.join(format!("{stem} ({i}).{ext}"))
        };
        if !candidate.try_exists()? {
            return Ok(candidate);
        }
    }
    bail!("目标目录中同名文件过多：{name}");
}

fn split_filename(name: &str) -> (&str, &str) {
    // 保留隐藏文件如 `.env` 整体作为 stem，而 `.tar.gz` 拆分最后一个后缀。
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}
