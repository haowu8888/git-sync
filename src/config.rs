//! 每个仓库的设置，位于 `~/.gitsync/repos/<目录名>-<路径哈希>.toml`。见 DESIGN.md §7。
//!
//! 该文件是可选的：不存在时所有设置都取默认值。命令行参数优先于文件。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::git::Git;
use crate::identity::config_dir;
use crate::service::service_name;
use crate::snapshot::{default_machine_id, validate_machine_id};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// 本机在 ref 名称中使用的名字。`None` 表示使用主机名。
    pub machine_id: Option<String>,
    /// 即使没有文件事件，也至少每隔这么久做一次快照。
    pub poll_interval_secs: u64,
    /// 文件变化后，静默这么久再做快照。
    pub debounce_ms: u64,
    /// 对端切换分支时，本机是否跟随切换（DESIGN.md §6）。
    pub follow_branch: bool,
    /// 如何发现对端。
    pub discovery: Discovery,
    /// 手动列出的对端（无论 `discovery` 如何设置都会使用）。
    pub peers: Vec<Peer>,
    /// 对端如何从本机拉取（DESIGN.md §11）。
    pub transport: Transport,
    /// gitsync 传输方式的监听设置。
    pub serve: Serve,
    /// 对端应如何通过 ssh 访问本机，通过 mDNS 公布。
    pub advertise: Advertise,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    /// 已配对机器之间使用 gitsync 自己的 TLS 连接。
    #[default]
    Gitsync,
    /// 通过 ssh 执行 `git fetch`。
    Ssh,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Serve {
    /// 监听的 TCP 端口（默认：由仓库 id 推导，两台机器相同）。
    pub port: Option<u16>,
}

/// 覆盖本机公布的信息（DESIGN.md §4）。每个字段都有合理的默认值，
/// 因此整个配置节都是可选的。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Advertise {
    /// 对端登录时使用的 ssh 用户（默认：当前用户）。
    pub user: Option<String>,
    /// ssh URL 中的仓库路径（默认：仓库所在目录；Windows 上使用
    /// Git Bash 形式，如 `/c/Users/...`）。
    pub path: Option<String>,
    /// ssh 端口（默认：22）。
    pub port: Option<u16>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            machine_id: None,
            poll_interval_secs: 30,
            debounce_ms: 1000,
            follow_branch: true,
            discovery: Discovery::default(),
            peers: Vec::new(),
            transport: Transport::default(),
            serve: Serve::default(),
            advertise: Advertise::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Discovery {
    /// 自动发现局域网中的对端（DESIGN.md §4）。
    #[default]
    Mdns,
    /// 不使用 mDNS：只用文件中列出的 `[[peers]]` 和配对时记住的地址。
    Static,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    /// 对端的机器 id（与 `machine_id` 一样用于 ref 名称）。
    pub name: String,
    /// 拉取地址，例如 `ssh://rafael@192.168.1.20/home/rafael/code/myproj`。
    pub url: String,
    /// 用于通过 mDNS 发现的对端：ssh 按这个名字而不是 IP 校验主机密钥，
    /// 这样 IP 变化后无需重新信任，其他主机也无法冒充该对端。不会从配置文件读取。
    #[serde(skip)]
    pub host_key_alias: Option<String>,
}

impl Peer {
    /// 手动列出的对端。
    pub fn new(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            url: url.into(),
            host_key_alias: None,
        }
    }
}

impl Config {
    /// 本仓库配置文件的位置。
    pub fn path(git: &Git) -> Result<PathBuf> {
        Self::path_in(&config_dir()?, git)
    }

    /// 以 `dir` 为数据目录时，本仓库配置文件的位置。文件名由仓库的绝对路径决定，
    /// 因此移动仓库之后需要重新配置。
    pub fn path_in(dir: &Path, git: &Git) -> Result<PathBuf> {
        let name = service_name(&git.top_path()?);
        let name = name.strip_prefix("gitsync-").unwrap_or(&name);
        Ok(dir.join("repos").join(format!("{name}.toml")))
    }

    /// 读取仓库的配置文件；不存在则返回默认值。
    pub fn load(git: &Git) -> Result<Self> {
        Ok(Self::load_file(&Self::path(git)?)?.unwrap_or_default())
    }

    /// 读取一个配置文件。文件不存在时返回 `Ok(None)`。
    pub fn load_file(path: &Path) -> Result<Option<Self>> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("读取 {} 失败", path.display())),
        };
        let config =
            Self::parse(&text).with_context(|| format!("{} 的内容有误", path.display()))?;
        Ok(Some(config))
    }

    /// 解析并检查配置文件的内容。
    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// 实际使用的机器 id：优先取文件中的 `machine_id`，否则用主机名。
    pub fn machine_id_or_default(&self) -> Result<String> {
        match &self.machine_id {
            Some(id) => Ok(id.clone()),
            None => default_machine_id(),
        }
    }

    /// 检查各项设置是否合理（命令行参数覆盖之后也会检查）。
    pub fn validate(&self) -> Result<()> {
        if let Some(id) = &self.machine_id {
            validate_machine_id(id)?;
        }
        if let Some(user) = &self.advertise.user {
            crate::discovery::validate_user(user).context("[advertise] user 无效")?;
        }
        if let Some(path) = &self.advertise.path {
            crate::discovery::validate_path(path).context("[advertise] path 无效")?;
        }
        if self.poll_interval_secs == 0 {
            bail!("poll_interval_secs 不能小于 1");
        }
        for (i, peer) in self.peers.iter().enumerate() {
            validate_machine_id(&peer.name)
                .with_context(|| format!("机器名 {:?} 无效", peer.name))?;
            if peer.url.trim().is_empty() {
                bail!("机器 {:?} 的 url 为空", peer.name);
            }
            if peer.url.starts_with("gitsync:") {
                gitsync_address(&peer.url)
                    .with_context(|| format!("机器 {:?} 的配置有误", peer.name))?;
            }
            if Some(&peer.name) == self.machine_id.as_ref() {
                bail!("机器 {:?} 与本机同名", peer.name);
            }
            if self.peers[..i].iter().any(|other| other.name == peer.name) {
                bail!("机器 {:?} 重复列出", peer.name);
            }
        }
        Ok(())
    }
}

/// 从 `gitsync://host:port` 形式的 URL 中取出 `host:port`。host 可以是名称、
/// IPv4 地址或带方括号的 IPv6 地址；端口必填。
pub fn gitsync_address(url: &str) -> Result<&str> {
    let Some(addr) = url.strip_prefix("gitsync://") else {
        bail!("{url:?} 不是 gitsync:// 地址");
    };
    let (host, port) = match addr.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => (host, port),
        _ => bail!("{url:?} 缺少端口，应类似 gitsync://192.168.1.30:7431"),
    };
    let host_ok = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')),
    };
    if !host_ok || !matches!(port.parse::<u16>(), Ok(p) if p > 0) {
        bail!("{url:?} 不是有效的 gitsync:// 地址（gitsync://主机:端口）");
    }
    Ok(addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
        assert_eq!(Config::default().transport, Transport::Gitsync);
    }

    #[test]
    fn gitsync_urls() {
        assert_eq!(
            gitsync_address("gitsync://10.0.0.9:7431").unwrap(),
            "10.0.0.9:7431"
        );
        assert_eq!(
            gitsync_address("gitsync://[2001:db8::5]:7431").unwrap(),
            "[2001:db8::5]:7431"
        );
        assert_eq!(
            gitsync_address("gitsync://pi.local:1").unwrap(),
            "pi.local:1"
        );
        for bad in [
            "gitsync://10.0.0.9",
            "gitsync://:7431",
            "gitsync://10.0.0.9:0",
            "gitsync://a b:7431",
            "gitsync://x%y:7431",
            "gitsync://[nope]:7431",
            "ssh://x",
        ] {
            assert!(gitsync_address(bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn parses_the_design_doc_example() {
        let config = Config::parse(
            r#"
            machine_id = "laptop"
            poll_interval_secs = 10
            debounce_ms = 500
            follow_branch = false
            discovery = "static"
            transport = "ssh"
            [serve]
            port = 7431
            [[peers]]
            name = "desktop"
            url = "ssh://rafael@192.168.1.20/home/rafael/code/myproj"
            [[peers]]
            name = "server"
            url = "gitsync://192.168.1.30:7431"
            "#,
        )
        .unwrap();
        assert_eq!(config.transport, Transport::Ssh);
        assert_eq!(config.serve.port, Some(7431));
        assert_eq!(config.peers[1].url, "gitsync://192.168.1.30:7431");
        assert_eq!(config.machine_id.as_deref(), Some("laptop"));
        assert_eq!(config.poll_interval_secs, 10);
        assert_eq!(config.debounce_ms, 500);
        assert!(!config.follow_branch);
        assert_eq!(config.discovery, Discovery::Static);
        assert_eq!(config.peers[0].name, "desktop");
    }

    #[test]
    fn parses_advertise_overrides() {
        let config = Config::parse(
            "[advertise]\nuser = \"rafael\"\npath = \"/c/Users/rafael/My Repos/x\"\nport = 2222\n",
        )
        .unwrap();
        assert_eq!(config.advertise.user.as_deref(), Some("rafael"));
        assert_eq!(config.advertise.port, Some(2222));
        for bad in [
            "[advertise]\nuser = \"-oProxyCommand=x\"",
            "[advertise]\npath = \"relative\"",
            "[advertise]\nhost = \"x\"",
        ] {
            assert!(Config::parse(bad).is_err(), "accepted: {bad}");
        }
    }

    #[test]
    fn rejects_mistakes() {
        for bad in [
            "poll_intervall_secs = 5",   // 键名拼写错误
            "poll_interval_secs = 0",    // 会空转
            "discovery = \"bluetooth\"", // 未知的发现方式
            "transport = \"carrier-pigeon\"",
            "[serve]\nport = 70000",
            "[[peers]]\nname = \"x\"\nurl = \"gitsync://10.0.0.9\"",
            "machine_id = \"a/b\"", // 不是单个 ref 组成部分
            "[[peers]]\nname = \"x y\"\nurl = \"u\"",
            "[[peers]]\nname = \"x\"\nurl = \"\"",
            "[[peers]]\nname = \"x\"\nurl = \"u\"\n[[peers]]\nname = \"x\"\nurl = \"v\"",
            "machine_id = \"x\"\n[[peers]]\nname = \"x\"\nurl = \"u\"",
        ] {
            assert!(Config::parse(bad).is_err(), "accepted: {bad}");
        }
    }
}
