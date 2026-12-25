//! 本机在 gitsync 传输中信任的机器（DESIGN.md §11）：与身份文件同目录的
//! `trusted_peers.toml`，把每个对端的机器 id 映射到其密钥指纹。
//! 由 `gitsync pair` 或 `gitsync trust` 写入。
//!
//! 每次使用都会重新读取该文件，因此在 `watch` 运行期间完成的配对会立即生效。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::identity::{config_dir, normalize};
use crate::lock::{replace_file, ProcessLock};

const FILE_NAME: &str = "trusted_peers.toml";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trusted {
    pub machine: String,
    pub key: String,
    /// 配对时对方的 IP（例如 Tailscale 地址），在局域网中发现不到它时使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default, rename = "peer")]
    peers: Vec<Trusted>,
}

#[derive(Debug, Clone)]
pub struct TrustList {
    path: PathBuf,
    pub peers: Vec<Trusted>,
}

impl TrustList {
    /// [`config_dir`] 中的信任列表（还没有时为空）。
    pub fn load() -> Result<Self> {
        Self::load_in(&config_dir()?)
    }

    pub fn load_in(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE_NAME);
        let peers = match fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str::<File>(&text)
                    .with_context(|| format!("{} 的内容有误", path.display()))?
                    .peers
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err).with_context(|| format!("读取 {} 失败", path.display())),
        };
        Ok(Self { path, peers })
    }

    /// 以 `machine` 之名配对的密钥。
    pub fn key_for(&self, machine: &str) -> Option<&str> {
        self.peers
            .iter()
            .find(|p| p.machine == machine)
            .map(|p| p.key.as_str())
    }

    /// 某个密钥所属的机器。
    pub fn machine_for(&self, key: &str) -> Option<&str> {
        self.peers
            .iter()
            .find(|p| p.key == key)
            .map(|p| p.machine.as_str())
    }

    /// 以 `machine` 之名信任 `key`，替换之前以该名字或该密钥信任的条目
    /// （机器重装或改名的情况）。返回被替换的条目。
    pub fn add(&mut self, machine: &str, key: &str) -> Result<Vec<Trusted>> {
        self.add_at(machine, key, None)
    }

    /// 与 [`TrustList::add`] 相同，并记住对方的 IP。
    pub fn add_at(
        &mut self,
        machine: &str,
        key: &str,
        host: Option<String>,
    ) -> Result<Vec<Trusted>> {
        let key = normalize(key)?;
        let (replaced, kept) = self
            .peers
            .drain(..)
            .partition(|p| p.machine == machine || p.key == key);
        self.peers = kept;
        self.peers.push(Trusted {
            machine: machine.to_string(),
            key,
            host,
        });
        self.peers.sort_by(|a, b| a.machine.cmp(&b.machine));
        Ok(replaced)
    }

    /// 设置 `machine` 的 IP。未配对时返回 false。
    pub fn set_host(&mut self, machine: &str, host: &str) -> bool {
        let Some(peer) = self.peers.iter_mut().find(|p| p.machine == machine) else {
            return false;
        };
        peer.host = Some(host.to_string());
        true
    }

    /// 不再信任 `machine`。如果原本就不受信任则返回 false。
    pub fn remove(&mut self, machine: &str) -> bool {
        let before = self.peers.len();
        self.peers.retain(|p| p.machine != machine);
        self.peers.len() != before
    }

    /// 修改并保存 [`config_dir`] 中的列表；`change` 失败时不保存。
    pub fn update<T>(change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let _lock = ProcessLock::wait(&config_dir()?, "trust")?;
        let mut list = Self::load()?;
        let result = change(&mut list)?;
        list.save()?;
        Ok(result)
    }

    fn save(&self) -> Result<()> {
        let text = toml::to_string(&File {
            peers: self.peers.clone(),
        })?;
        replace_file(&self.path, &text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::fingerprint;

    #[test]
    fn add_replace_remove_and_reload() {
        let dir = tempfile::TempDir::new().unwrap();
        let (a, b) = (fingerprint(b"a"), fingerprint(b"b"));
        let mut list = TrustList::load_in(dir.path()).unwrap();
        assert!(list.peers.is_empty());

        assert!(list.add("desktop", &a).unwrap().is_empty());
        // 输入时没有短横线且为小写：以规范化形式保存。
        list.add("pi", &b.replace('-', "").to_lowercase()).unwrap();
        list.save().unwrap();
        let list = TrustList::load_in(dir.path()).unwrap();
        assert_eq!(list.key_for("pi"), Some(b.as_str()));
        assert_eq!(list.machine_for(&a), Some("desktop"));

        // 以相同名字重新配对会替换旧密钥；相同密钥使用新名字则替换旧名字。
        let mut list = list;
        let c = fingerprint(b"c");
        assert_eq!(list.add("desktop", &c).unwrap()[0].key, a);
        assert_eq!(list.add("server", &c).unwrap()[0].machine, "desktop");
        assert_eq!(list.key_for("desktop"), None);

        assert!(list.remove("server"));
        assert!(!list.remove("server"));
        assert!(list.add("x", "not a key").is_err());
    }
}
