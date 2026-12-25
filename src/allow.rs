//! 其他机器可以对本机做什么：`~/.gitsync/config.toml` 中的 `allow_hosts`（允许哪些 IP
//! 连接）和 `remote_control`，对本机所有仓库生效。
//! 本机其他共用的设置（`check_update`）也在这个文件中。
//! 每个连接都重新读取，因此修改后立即生效。文件有误时拒绝所有连接，而不是放行。

use std::fs;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::identity::config_dir;
use crate::trust::TrustList;

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Allowed {
    /// 允许的 IP；为空表示不限制。
    #[serde(alias = "allowHosts")]
    pub allow_hosts: Vec<IpAddr>,
    /// 已配对的机器能否启动、停止本机对应的目录（见 [`crate::control`]）。
    pub remote_control: bool,
    /// 后台服务是否每天检查新版本（见 [`crate::update`]）。
    pub check_update: bool,
}

impl Default for Allowed {
    fn default() -> Self {
        Self {
            allow_hosts: Vec::new(),
            remote_control: true,
            check_update: true,
        }
    }
}

impl Allowed {
    pub fn path() -> Result<PathBuf> {
        Ok(config_dir()?.join("config.toml"))
    }

    pub fn load() -> Result<Self> {
        Self::load_file(&Self::path()?)
    }

    fn load_file(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("{} 的内容有误", path.display()))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("读取 {} 失败", path.display())),
        }
    }

    fn lists(&self, ip: IpAddr) -> bool {
        self.allow_hosts.is_empty()
            || self
                .allow_hosts
                .iter()
                .any(|allowed| allowed.to_canonical() == ip.to_canonical())
    }

    /// 是否可以接受来自 `ip` 的连接。回环地址也接受：接管了 Tailscale 地址的代理程序
    /// （例如 Surge）会在本机转发连接，看不到真实来源，要在握手后由 [`Self::machine`] 判断。
    pub fn source(&self, ip: IpAddr) -> bool {
        ip.to_canonical().is_loopback() || self.lists(ip)
    }

    /// 来自 `ip`、已通过密钥 `key` 验证身份的机器是否可以使用本机。
    /// 经本机转发的连接，按配对时登记的 IP 判断。
    pub fn machine(&self, ip: IpAddr, key: &str, trusted: &TrustList) -> bool {
        self.lists(ip)
            || ip.to_canonical().is_loopback()
                && trusted
                    .peers
                    .iter()
                    .filter(|peer| peer.key == key)
                    .filter_map(|peer| peer.host.as_deref()?.parse().ok())
                    .any(|host| self.lists(host))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn only_listed_addresses_may_connect() {
        let any: Allowed = toml::from_str("allow_hosts = []").unwrap();
        assert!(any.source(ip("192.168.1.9")));

        let one: Allowed = toml::from_str(r#"allowHosts = ["100.84.0.7"]"#).unwrap();
        assert!(one.source(ip("100.84.0.7")));
        // 双栈监听时，IPv4 来源显示为 IPv6 形式。
        assert!(one.source(ip("::ffff:100.84.0.7")));
        assert!(!one.source(ip("192.168.1.9")));
        assert!(!one.source(ip("::ffff:192.168.1.9")));
        // 转发来的连接要等握手后再判断。
        assert!(one.source(ip("127.0.0.1")));
    }

    #[test]
    fn a_broken_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(Allowed::load_file(&path).unwrap(), Allowed::default());
        for bad in [r#"allow_hosts = ["100.84.0"]"#, r#"allow_host = []"#] {
            fs::write(&path, bad).unwrap();
            assert!(Allowed::load_file(&path).is_err(), "{bad}");
        }
    }
}
