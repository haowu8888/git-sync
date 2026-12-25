//! 本机由后台服务同步的目录，以及它们在其他机器上对应的目录：`~/.gitsync/folders.toml`。

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::git::Git;
use crate::identity::config_dir;
use crate::lock::{replace_file, ProcessLock};

const FILE_NAME: &str = "folders.toml";

/// 本机的一个同步目录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Folder {
    /// `gitsync list` 中的编号，移除其他目录后也不变。0 表示还没有编号（旧版的记录）。
    #[serde(default)]
    pub id: u32,
    /// 仓库的顶层目录，以 git 打印的形式。
    pub path: String,
    /// 后台服务是否同步它。
    pub enabled: bool,
    #[serde(default, rename = "link", skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
}

/// 目录在另一台机器上的位置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub machine: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Folders {
    #[serde(default, rename = "folder", skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<Folder>,
}

impl Folders {
    /// 保存同步目录的文件。
    pub fn file() -> Result<PathBuf> {
        Ok(config_dir()?.join(FILE_NAME))
    }

    pub fn load() -> Result<Self> {
        let path = Self::file()?;
        match fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("{} 的内容有误", path.display()))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("读取 {} 失败", path.display())),
        }
    }

    /// 修改并保存。命令行和后台服务可能同时修改，因此全程持有锁。
    pub fn update<T>(change: impl FnOnce(&mut Self) -> T) -> Result<T> {
        let dir = config_dir()?;
        let _lock = ProcessLock::wait(&dir, "folders")?;
        let mut folders = Self::load()?;
        folders.number();
        let result = change(&mut folders);
        replace_file(&dir.join(FILE_NAME), &toml::to_string(&folders)?)?;
        Ok(result)
    }

    /// 所有同步目录，按编号排序。先为还没有编号的目录编号，包括只在终端中运行过
    /// `gitsync watch` 的目录。
    pub fn numbered() -> Result<Vec<Folder>> {
        let mut folders = Self::load()?;
        let recorded = crate::repos::list()?;
        if folders.folders.iter().any(|folder| folder.id == 0)
            || recorded.iter().any(|path| folders.get(path).is_none())
        {
            folders = Self::update(|folders| {
                for path in &recorded {
                    folders.entry(path);
                }
                folders.clone()
            })?;
        }
        folders.folders.sort_by_key(|folder| folder.id);
        Ok(folders.folders)
    }

    /// 旧版写入的目录没有编号，按原来的顺序补上。
    fn number(&mut self) {
        while let Some(at) = self.folders.iter().position(|f| f.id == 0) {
            self.folders[at].id = self.next_id();
        }
    }

    fn next_id(&self) -> u32 {
        self.folders.iter().map(|f| f.id).max().unwrap_or(0) + 1
    }

    pub fn get(&self, path: &str) -> Option<&Folder> {
        self.folders.iter().find(|folder| folder.path == path)
    }

    pub fn get_mut(&mut self, path: &str) -> Option<&mut Folder> {
        self.folders.iter_mut().find(|folder| folder.path == path)
    }

    /// `path` 的条目；没有时新建一个未启用的。
    pub fn entry(&mut self, path: &str) -> &mut Folder {
        let at = match self.folders.iter().position(|f| f.path == path) {
            Some(at) => at,
            None => {
                self.folders.push(Folder {
                    id: self.next_id(),
                    path: path.to_string(),
                    enabled: false,
                    links: Vec::new(),
                });
                self.folders.len() - 1
            }
        };
        &mut self.folders[at]
    }

    /// 移除并返回 `path` 的条目。
    pub fn remove(&mut self, path: &str) -> Option<Folder> {
        let at = self.folders.iter().position(|f| f.path == path)?;
        Some(self.folders.remove(at))
    }

    /// 取消与 `machine` 的所有对应关系。
    pub fn forget(&mut self, machine: &str) {
        for folder in &mut self.folders {
            folder.links.retain(|link| link.machine != machine);
        }
    }
}

impl Folder {
    pub fn link(&self, machine: &str) -> Option<&Link> {
        self.links.iter().find(|link| link.machine == machine)
    }

    /// 记录本目录对应 `machine` 上的 `path`（替换之前的记录）。
    pub fn set_link(&mut self, machine: &str, path: &str) {
        self.links.retain(|link| link.machine != machine);
        self.links.push(Link {
            machine: machine.to_string(),
            path: path.to_string(),
        });
    }

    /// 取消与 `machine` 的对应关系；没有其他对应的机器时停止同步。
    pub fn unlink(&mut self, machine: &str) {
        self.links.retain(|link| link.machine != machine);
        if self.links.is_empty() {
            self.enabled = false;
        }
    }
}

/// `git` 所指仓库的顶层目录，即 [`Folder::path`] 的形式。
pub fn folder_path(git: &Git) -> Result<String> {
    git.top_path()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_from_older_versions_get_numbers_in_order() {
        let old = "[[folder]]\npath = \"/a\"\nenabled = true\n[[folder]]\npath = \"/b\"\nenabled = false\n";
        let mut folders: Folders = toml::from_str(old).unwrap();
        folders.number();
        folders.entry("/new");
        let ids: Vec<_> = folders
            .folders
            .iter()
            .map(|f| (f.path.as_str(), f.id))
            .collect();
        assert_eq!(ids, [("/a", 1), ("/b", 2), ("/new", 3)]);
    }

    #[test]
    fn links_are_replaced_and_survive_a_round_trip() {
        let mut folders = Folders::default();
        let folder = folders.entry("/a");
        folder.enabled = true;
        folder.set_link("pc", r"C:\old");
        folder.set_link("pc", r"D:\my code\a");
        folders.entry("/b");
        folders.remove("/a").unwrap();
        assert_eq!(folders.entry("/c").id, 3, "the other numbers stay");
        assert_eq!(folders.get("/b").unwrap().id, 2);
        let folder = folders.entry("/a");
        folder.enabled = true;
        folder.set_link("pc", r"D:\my code\a");
        assert_eq!(folders.entry("/a").links.len(), 1);

        let text = toml::to_string(&folders).unwrap();
        let read: Folders = toml::from_str(&text).unwrap();
        assert_eq!(read, folders);
        assert_eq!(
            read.get("/a").unwrap().link("pc").unwrap().path,
            r"D:\my code\a"
        );

        folders.entry("/a").unlink("pc");
        assert!(!folders.get("/a").unwrap().enabled);
    }
}
