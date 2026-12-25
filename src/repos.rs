//! 本机同步过的仓库目录，供 `gitsync list` 使用。每个仓库在 `~/.gitsync/repos/`
//! 中有一个 `.path` 文件（与其配置文件同名），内容是仓库的路径，由 `gitsync watch` 写入。

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::config::Config;
use crate::git::Git;
use crate::identity::config_dir;

/// 记录 `git` 所指的仓库。
pub fn record(git: &Git) -> Result<()> {
    let path = Config::path(git)?.with_extension("path");
    let repo = git.top_path()?;
    if fs::read_to_string(&path).is_ok_and(|text| text == repo) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
    }
    fs::write(&path, repo).with_context(|| format!("写入 {} 失败", path.display()))
}

/// 不再列出目录 `repo`，目录可以已经不存在；原本就没有记录时返回 false。
pub fn forget(repo: &str) -> Result<bool> {
    let mut found = false;
    for (file, path) in records()? {
        if path == repo {
            fs::remove_file(&file).with_context(|| format!("删除 {} 失败", file.display()))?;
            found = true;
        }
    }
    Ok(found)
}

/// 所有记录过的仓库目录，按路径排序。目录可能已经不存在。
pub fn list() -> Result<Vec<String>> {
    let mut repos: Vec<String> = records()?.into_iter().map(|(_, path)| path).collect();
    repos.sort();
    Ok(repos)
}

/// 每个 `.path` 文件和其中的仓库目录。
fn records() -> Result<Vec<(PathBuf, String)>> {
    let dir = config_dir()?.join("repos");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("读取 {} 失败", dir.display())),
    };
    let mut records = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "path") {
            let text = fs::read_to_string(&path)
                .with_context(|| format!("读取 {} 失败", path.display()))?;
            records.push((path, text.trim_end_matches(['\r', '\n']).to_string()));
        }
    }
    Ok(records)
}
