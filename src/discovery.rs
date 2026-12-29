//! 用 mDNS / DNS-SD 在局域网中发现对端（DESIGN.md §4）。
//!
//! 每个 `gitsync watch` 都会为其仓库公布一个 `_gitsync._tcp.local.` 服务，TXT 记录
//! 说明它是谁、属于哪个项目、如何访问（gitsync 传输及其密钥，或 ssh 用户和路径），
//! 以及一个 `gen` 指纹，每当有新内容时它就会变化。
//! 对端浏览该服务，一旦 `gen` 变化就立即拉取。
//!
//! 公布的信息是不可信输入：局域网中任何人都能发送。它们只用来*找到*对端。
//! 数据本身走 gitsync 传输（校验对端密钥是否与以该名字配对的密钥一致，§11），
//! 或走 ssh（以固定名字 `gitsync-<peer>` 校验对端主机密钥）。无论哪种方式，
//! 伪造的公布信息最多只会导致一次连接失败。

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::config::{Config, Peer};
use crate::git::Git;
use crate::identity::normalize;
use crate::snapshot::validate_machine_id;

pub const SERVICE_TYPE: &str = "_gitsync._tcp.local.";

/// 本机为一个仓库公布的信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub machine: String,
    /// 仓库的第一个提交：只有同一项目的对端才会匹配。
    pub repo: String,
    /// 目录路径的不透明短哈希，用于在局域网中区分同一台机器上同一仓库的多个独立副本。
    pub folder_tag: Option<String>,
    /// 对端如何从本机拉取。
    pub reach: Reach,
    /// ssh 端口，或 gitsync 传输的监听端口。
    pub port: u16,
    /// 本机的分支或快照有变化时，它就会变化。
    pub gen: String,
}

/// 目录路径的短哈希（12 位十六进制），区分同一机器上同一仓库的不同副本而不暴露真实路径。
pub fn folder_tag(path: &str) -> String {
    let digest = Sha256::digest(path.as_bytes());
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

/// 对端从本机拉取的方式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// 通过 ssh，以 `user` 身份访问 `path`。
    Ssh { user: String, path: String },
    /// 通过 gitsync 传输；`key` 是本机指纹，仅作提示
    /// （信任来自 TLS 握手时与信任列表的比对）。
    Gitsync { key: String },
}

impl Reach {
    /// 对端如何通过 ssh 访问本仓库，以及 ssh 端口。
    pub fn ssh(git: &Git, config: &Config) -> Result<(Self, u16)> {
        let user = match &config.advertise.user {
            Some(user) => user.clone(),
            None => current_user()?,
        };
        let path = match &config.advertise.path {
            Some(path) => path.clone(),
            None => ssh_path(&git.top_path()?),
        };
        validate_user(&user).context(
            "其他机器无法使用本机的 ssh 用户名；请在配置文件中设置 [advertise] user（用 `gitsync status` 查看路径）",
        )?;
        validate_path(&path).context(
            "其他机器无法使用本仓库的路径；请在配置文件中设置 [advertise] path（用 `gitsync status` 查看路径）",
        )?;
        Ok((
            Self::Ssh { user, path },
            config.advertise.port.unwrap_or(22),
        ))
    }
}

/// `name` 作为 mDNS 实例名：最多 63 字节，更长的不会被公布，因此截短并用哈希区分。
/// 它只用来区分各条公布信息，机器名从 TXT 记录中读取。
pub(crate) fn instance_label(name: &str) -> String {
    const MAX: usize = 63;
    if name.len() <= MAX {
        return name.to_string();
    }
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    let hash = format!("-{:016x}", hasher.finish());
    let mut end = MAX - hash.len();
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{hash}", &name[..end])
}

impl Announcement {
    /// 当前应为本仓库公布的信息。第一次提交之前返回 `None`，
    /// 因为还没有可用来匹配对端的仓库 id。
    pub fn for_repo(git: &Git, machine_id: &str, reach: &Reach, port: u16) -> Result<Option<Self>> {
        let git = &git.remembering();
        let Some(repo) = repo_id(git)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            machine: machine_id.to_string(),
            repo,
            folder_tag: git.top_path().ok().map(|p| folder_tag(&p)),
            reach: reach.clone(),
            port,
            gen: gen(git, machine_id)?,
        }))
    }

    fn instance_name(&self) -> String {
        let repo = &self.repo[..self.repo.len().min(12)];
        match &self.folder_tag {
            Some(tag) => instance_label(&format!("{}-{repo}-{tag}", self.machine)),
            None => instance_label(&format!("{}-{repo}", self.machine)),
        }
    }

    fn txt(&self) -> HashMap<String, String> {
        let mut txt = HashMap::from([
            ("machine".into(), self.machine.clone()),
            ("repo".into(), self.repo.clone()),
            ("gen".into(), self.gen.clone()),
        ]);
        if let Some(tag) = &self.folder_tag {
            txt.insert("folder".into(), tag.clone());
        }
        match &self.reach {
            Reach::Ssh { user, path } => {
                txt.insert("transport".into(), "ssh".into());
                txt.insert("user".into(), user.clone());
                txt.insert("path".into(), path.clone());
            }
            Reach::Gitsync { key } => {
                txt.insert("transport".into(), "gitsync".into());
                txt.insert("key".into(), key.clone());
            }
        }
        txt
    }
}

/// 在网络上发现的、属于本仓库的对端。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub peer: Peer,
    pub gen: String,
    /// 对于 gitsync 传输的对端：它自称拥有的密钥（仅作提示）。
    pub key_hint: Option<String>,
    /// 对端目录路径的短哈希（用于区分同一台机器上同一仓库的多个副本）。
    pub folder_tag: Option<String>,
    /// mDNS 实例名，用于识别它的下线。
    pub fullname: String,
}

/// 为什么没有把某条公布信息当作对端。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    /// 其他项目，或者就是本机自己：无需关心。
    NotOurs,
    /// 格式错误或可疑；原因会写入日志。
    Invalid(String),
    /// 信息没问题，但还没有解析出可用地址（后续还会有记录）。
    NoAddressYet,
}

/// 把对端公布的信息转换为可以拉取的 [`Peer`]。
pub fn parse(
    txt: &HashMap<String, String>,
    addresses: &[IpAddr],
    port: u16,
    fullname: &str,
    our_repo: &str,
    our_machine: &str,
) -> Result<Found, Skip> {
    let field = |key: &str| {
        txt.get(key)
            .map(String::as_str)
            .ok_or_else(|| Skip::Invalid(format!("公布信息中没有 `{key}`")))
    };
    let (machine, repo, gen) = (field("machine")?, field("repo")?, field("gen")?);
    if repo != our_repo || machine == our_machine {
        return Err(Skip::NotOurs);
    }
    validate_machine_id(machine).map_err(|e| Skip::Invalid(format!("{e:#}")))?;
    if gen.len() > 64 {
        return Err(Skip::Invalid("`gen` 过长".into()));
    }
    // 旧版 gitsync 不公布传输方式：它们通过 ssh 提供服务。
    let gitsync = match txt.get("transport").map(String::as_str) {
        None | Some("ssh") => false,
        Some("gitsync") => true,
        Some(other) => return Err(Skip::Invalid(format!("未知的传输方式 {other:?}"))),
    };
    let key_hint = if gitsync {
        let key = field("key")?;
        let key = normalize(key).map_err(|e| Skip::Invalid(format!("{e:#}")))?;
        Some(key)
    } else {
        validate_user(field("user")?).map_err(|e| Skip::Invalid(format!("{e:#}")))?;
        validate_path(field("path")?).map_err(|e| Skip::Invalid(format!("{e:#}")))?;
        None
    };
    let Some(ip) = best_address(addresses) else {
        return Err(Skip::NoAddressYet);
    };
    let host = match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    let peer = if gitsync {
        Peer::new(machine, format!("gitsync://{host}:{port}"))
    } else {
        let port = if port == 22 {
            String::new()
        } else {
            format!(":{port}")
        };
        Peer {
            name: machine.to_string(),
            url: format!("ssh://{}@{host}{port}{}", field("user")?, field("path")?),
            host_key_alias: Some(host_key_alias(machine)),
        }
    };
    let folder_tag = txt
        .get("folder")
        .filter(|tag| (1..=32).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_hexdigit()))
        .cloned();
    Ok(Found {
        peer,
        gen: gen.to_string(),
        key_hint,
        folder_tag,
        fullname: fullname.to_string(),
    })
}

/// 当发现的对端 URL 使用 IPv6 时，显示在旁边的提示。优先使用 IPv4，但有些网络会
/// 丢掉 mDNS 应答中的 IPv4 部分（例如笔记本的 Wi-Fi 省电模式），IPv6 地址同样可用。
pub fn ipv6_note(url: &str) -> &'static str {
    if url.contains("@[") || url.contains("//[") {
        "（IPv6：没有收到 IPv4 应答，此地址同样可用）"
    } else {
        ""
    }
}

/// ssh 保存已发现对端的主机密钥时使用的名字。
pub fn host_key_alias(peer: &str) -> String {
    format!("gitsync-{peer}")
}

/// 可以安全放进 URL 的 ssh 用户名：不含 `@`、`/`、空格，
/// 也不含任何可能被 ssh 当作选项的内容。
pub fn validate_user(user: &str) -> Result<()> {
    let ok = (1..=64).contains(&user.len())
        && !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !ok {
        bail!("{user:?} 不是可用的 ssh 用户名");
    }
    Ok(())
}

/// 用于 ssh URL 的仓库绝对路径，不含控制字符。
pub fn validate_path(path: &str) -> Result<()> {
    if !path.starts_with('/') || path.len() > 1024 || path.chars().any(char::is_control) {
        bail!("{path:?} 不是可用的仓库路径（必须以 / 开头）");
    }
    Ok(())
}

/// 是否为 Tailscale 分配的地址（100.64.0.0/10 或 fd7a:115c:a1e0::/48）。
pub fn is_tailscale(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64,
        IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// 优先选局域网 IPv4 地址，然后是 Tailscale 的，其次是全局 IPv6 地址；绝不选回环或链路本地地址
/// （后者需要额外的作用域信息才能使用）。
pub fn best_address(addresses: &[IpAddr]) -> Option<IpAddr> {
    let mut v4: Vec<_> = addresses
        .iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() => Some(*ip),
            _ => None,
        })
        .collect();
    v4.sort_by_key(|ip| (is_tailscale(ip), *ip));
    let mut v6: Vec<_> = addresses
        .iter()
        .filter_map(|ip| match ip {
            IpAddr::V6(v6) if !v6.is_loopback() && (v6.segments()[0] & 0xffc0) != 0xfe80 => {
                Some(*ip)
            }
            _ => None,
        })
        .collect();
    v6.sort();
    v4.into_iter().chain(v6).next()
}

/// 找过的根提交多久之后重新确认。HEAD 不变时它几乎不会变，只有补全浅克隆的历史等情况例外。
const ROOT_VALID: Duration = Duration::from_secs(300);

/// 仓库的根提交（有多个时取第一个）；第一次提交之前为 `None`。
pub fn repo_id(git: &Git) -> Result<Option<String>> {
    // 需要遍历全部历史，5 万个提交约需 0.1 秒，而后台同步每一轮都要用几次。
    type Found = HashMap<PathBuf, (String, Instant, String)>;
    static FOUND: Mutex<Option<Found>> = Mutex::new(None);
    let Some(head) = git.rev("HEAD")? else {
        return Ok(None);
    };
    let found = || FOUND.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, when, root)) = found().get_or_insert_default().get(git.workdir()) {
        if *at == head && when.elapsed() < ROOT_VALID {
            return Ok(Some(root.clone()));
        }
    }
    let roots = git.run(&["rev-list", "--max-parents=0", &head])?;
    let root = roots.lines().min().map(str::to_string);
    if let Some(root) = &root {
        let entry = (head, Instant::now(), root.clone());
        found()
            .get_or_insert_default()
            .insert(git.workdir().to_path_buf(), entry);
    }
    Ok(root)
}

/// 对端会从本机拉取的全部内容（分支和快照）的指纹。状态相同则值相同，
/// 因此重启 gitsync 不会让对端白白拉取。
pub fn gen(git: &Git, machine_id: &str) -> Result<String> {
    let own = format!("refs/gitsync/{machine_id}/");
    let refs: Vec<String> = git
        .refs()?
        .under(&["refs/heads/", &own])
        .map(|(name, oid)| format!("{oid} {name}"))
        .collect();
    let refs = refs.join("\n");
    let mut hasher = DefaultHasher::new();
    refs.hash(&mut hasher);
    Ok(format!("{:016x}", hasher.finish()))
}

/// 仓库目录在 ssh URL 中的写法。在 Windows 上，对端通过 Git Bash
/// （ssh 服务端的 shell，DESIGN.md §5）访问，`C:/Users/me` 写作 `/c/Users/me`。
pub fn ssh_path(toplevel: &str) -> String {
    let path = toplevel.replace('\\', "/");
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        format!("/{}{}", (bytes[0] as char).to_ascii_lowercase(), &path[2..])
    } else {
        path
    }
}

/// 对端应使用的登录名。Windows 上 `USERNAME` 是账户名（ssh 会话还会把 `USER`
/// 设为 `domain\name`）；这里去掉域名部分并转为小写（Windows 用户名不区分大小写）。
fn current_user() -> Result<String> {
    let vars: &[&str] = if cfg!(windows) {
        &["USERNAME", "USER"]
    } else {
        &["USER", "LOGNAME"]
    };
    let user = vars
        .iter()
        .find_map(|var| std::env::var(var).ok().filter(|v| !v.is_empty()))
        .context("无法确定当前用户名；请在配置文件中设置 [advertise] user")?;
    Ok(if cfg!(windows) {
        windows_login(&user)
    } else {
        user
    })
}

/// `AzureAD\Name` 或 `DOMAIN\Name` → `name`。
fn windows_login(user: &str) -> String {
    user.rsplit('\\').next().unwrap_or(user).to_lowercase()
}

/// 本机在 mDNS 记录中使用的主机名（如 `fedora.local.`）。
pub fn mdns_hostname() -> String {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let host: String = host
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("{}.local.", host.trim_matches('-'))
}

/// 对端出现、变化或离开网络。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerEvent {
    Found(Found),
    Lost(String),
}

/// gitsync 的 mDNS 部分：公布本机并发现对端。
pub struct Mdns {
    daemon: ServiceDaemon,
    hostname: String,
    current: Mutex<Option<(String, Announcement)>>,
}

impl Mdns {
    pub fn start() -> Result<Self> {
        let daemon = ServiceDaemon::new().context("启动 mDNS 失败")?;
        Ok(Self {
            daemon,
            hostname: mdns_hostname(),
            current: Mutex::new(None),
        })
    }

    /// 公布 `announcement`，除非已经公布过完全相同的内容。
    /// 公布了新内容时返回 true。
    pub fn announce(&self, announcement: &Announcement) -> Result<bool> {
        let mut current = self.current.lock().unwrap_or_else(|p| p.into_inner());
        if current.as_ref().map(|(_, a)| a) == Some(announcement) {
            return Ok(false);
        }
        let info = ServiceInfo::new(
            SERVICE_TYPE,
            &announcement.instance_name(),
            &self.hostname,
            "",
            announcement.port,
            announcement.txt(),
        )
        .context("生成 mDNS 公布信息失败")?
        .enable_addr_auto();
        let fullname = info.get_fullname().to_string();
        // 实例名变了（机器名或仓库变化）：撤回旧的。
        if let Some((old, _)) = current.as_ref().filter(|(old, _)| *old != fullname) {
            let _ = self.daemon.unregister(old);
        }
        self.daemon.register(info).context("通过 mDNS 公布失败")?;
        *current = Some((fullname, announcement.clone()));
        Ok(true)
    }

    /// 开始浏览；`our_repo` 的对端事件会送到返回的通道，直到此 `Mdns` 被释放。
    pub fn browse(&self, our_repo: &str, our_machine: &str) -> Result<mpsc::Receiver<PeerEvent>> {
        let events = self
            .daemon
            .browse(SERVICE_TYPE)
            .context("通过 mDNS 查找失败")?;
        let (tx, rx) = mpsc::channel();
        let mut browser = Browser {
            our_repo: our_repo.to_string(),
            our_machine: our_machine.to_string(),
            names: HashMap::new(),
            last_v4: HashMap::new(),
            pending: HashMap::new(),
            warned: HashSet::new(),
        };
        thread::spawn(move || loop {
            let wait = browser
                .pending
                .values()
                .map(|(_, due)| due.saturating_duration_since(Instant::now()))
                .min()
                .unwrap_or(Duration::from_secs(3600));
            let out = match events.recv_timeout(wait) {
                Ok(event) => browser.handle(event),
                Err(mdns_sd::RecvTimeoutError::Timeout) => browser.flush_pending(),
                Err(_) => break,
            };
            for event in out {
                if tx.send(event).is_err() {
                    return;
                }
            }
        });
        Ok(rx)
    }
}

/// 对于只收到 IPv6 地址的对端要等待多久：IPv4 地址通常在下一个数据包到达，
/// 而且优先使用 IPv4（IPv6 全局地址往往是临时的“隐私”地址）。
const IPV4_GRACE: Duration = Duration::from_millis(1500);

/// 把原始 mDNS 事件转换为某个仓库的 [`PeerEvent`]。
struct Browser {
    our_repo: String,
    our_machine: String,
    /// 完整名称 → 对端名，用于报告哪个对端离开了。
    names: HashMap<String, String>,
    /// 完整名称 → 最近见到的 IPv4 地址。有些更新只带部分地址；
    /// 保留 IPv4 地址可避免 URL 在 IPv4 和 IPv6 之间来回变化。
    last_v4: HashMap<String, IpAddr>,
    /// 目前只收到 IPv6 的对端，到期后放行。
    pending: HashMap<String, (Found, Instant)>,
    /// 已经警告过的错误公布信息，避免重复警告。
    warned: HashSet<String>,
}

impl Browser {
    fn handle(&mut self, event: ServiceEvent) -> Vec<PeerEvent> {
        match event {
            ServiceEvent::ServiceResolved(info) => {
                let txt = info
                    .txt_properties
                    .iter()
                    .map(|p| (p.key().to_string(), p.val_str().to_string()))
                    .collect();
                let mut addresses: Vec<IpAddr> =
                    info.addresses.iter().map(|a| a.to_ip_addr()).collect();
                let usable_v4 = |ip: &IpAddr| matches!(ip, IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local());
                match addresses.iter().find(|ip| usable_v4(ip)) {
                    Some(v4) => {
                        self.last_v4.insert(info.fullname.clone(), *v4);
                    }
                    None => addresses.extend(self.last_v4.get(&info.fullname)),
                }
                let has_v4 = addresses.iter().any(usable_v4);
                let parsed = parse(
                    &txt,
                    &addresses,
                    info.port,
                    &info.fullname,
                    &self.our_repo,
                    &self.our_machine,
                );
                match parsed {
                    Ok(found) if has_v4 => {
                        self.pending.remove(&found.fullname);
                        self.names
                            .insert(found.fullname.clone(), found.peer.name.clone());
                        vec![PeerEvent::Found(found)]
                    }
                    Ok(found) => {
                        // 目前只有 IPv6：稍等片刻，看 IPv4 地址是否到达。
                        let due = self
                            .pending
                            .get(&found.fullname)
                            .map(|(_, due)| *due)
                            .unwrap_or_else(|| Instant::now() + IPV4_GRACE);
                        self.pending.insert(found.fullname.clone(), (found, due));
                        vec![]
                    }
                    Err(Skip::NotOurs | Skip::NoAddressYet) => vec![],
                    Err(Skip::Invalid(reason)) => {
                        if self.warned.insert(format!("{}\0{reason}", info.fullname)) {
                            warn!("忽略 mDNS 公布信息 {}：{reason}", info.fullname);
                        }
                        vec![]
                    }
                }
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                self.last_v4.remove(&fullname);
                self.pending.remove(&fullname);
                match self.names.remove(&fullname) {
                    Some(name) => vec![PeerEvent::Lost(name)],
                    None => vec![],
                }
            }
            other => {
                debug!("mDNS：{other:?}");
                vec![]
            }
        }
    }

    /// 放行已过 IPv4 等待期的对端，用现有的地址。
    fn flush_pending(&mut self) -> Vec<PeerEvent> {
        let now = Instant::now();
        let due: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, (_, due))| *due <= now)
            .map(|(fullname, _)| fullname.clone())
            .collect();
        due.into_iter()
            .filter_map(|fullname| self.pending.remove(&fullname))
            .map(|(found, _)| {
                self.names
                    .insert(found.fullname.clone(), found.peer.name.clone());
                PeerEvent::Found(found)
            })
            .collect()
    }
}

impl Mdns {
    /// 撤回本机的公布信息，让对端立即忘记本机，而不必等记录过期。
    /// 可以安全地多次调用。
    pub fn goodbye(&self) {
        let current = self
            .current
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some((fullname, _)) = current {
            if let Ok(done) = self.daemon.unregister(&fullname) {
                let _ = done.recv_timeout(std::time::Duration::from_secs(1));
            }
        }
    }
}

impl Drop for Mdns {
    fn drop(&mut self) {
        self.goodbye();
        let _ = self.daemon.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txt(machine: &str) -> HashMap<String, String> {
        HashMap::from([
            ("machine".into(), machine.into()),
            ("repo".into(), "abc".into()),
            ("user".into(), "rafael".into()),
            ("path".into(), "/c/Users/rafael/My Repos/demo".into()),
            ("gen".into(), "1".into()),
        ])
    }

    fn gitsync_txt(machine: &str) -> HashMap<String, String> {
        HashMap::from([
            ("machine".into(), machine.into()),
            ("repo".into(), "abc".into()),
            ("gen".into(), "1".into()),
            ("transport".into(), "gitsync".into()),
            ("key".into(), crate::identity::fingerprint(b"k")),
        ])
    }

    #[test]
    fn builds_gitsync_url_from_announcement() {
        let found = parse(
            &gitsync_txt("pi"),
            &ips(&["10.0.0.9"]),
            41234,
            "f",
            "abc",
            "me",
        )
        .unwrap();
        assert_eq!(found.peer.url, "gitsync://10.0.0.9:41234");
        assert_eq!(found.peer.host_key_alias, None);
        assert_eq!(found.key_hint, Some(crate::identity::fingerprint(b"k")));
        let v6 = parse(
            &gitsync_txt("pi"),
            &ips(&["2001:db8::5"]),
            7,
            "f",
            "abc",
            "me",
        )
        .unwrap();
        assert_eq!(v6.peer.url, "gitsync://[2001:db8::5]:7");
        assert!(ipv6_note(&v6.peer.url).contains("IPv6"));

        let ip = ips(&["10.0.0.9"]);
        for (key, val) in [("key", "nope"), ("transport", "smoke-signals")] {
            let mut t = gitsync_txt("pi");
            t.insert(key.into(), val.into());
            assert!(
                matches!(parse(&t, &ip, 1, "f", "abc", "me"), Err(Skip::Invalid(_))),
                "{key}"
            );
        }
        let mut no_key = gitsync_txt("pi");
        no_key.remove("key");
        assert!(matches!(
            parse(&no_key, &ip, 1, "f", "abc", "me"),
            Err(Skip::Invalid(_))
        ));
    }

    #[test]
    fn announces_by_transport() {
        let mut a = Announcement {
            machine: "laptop".into(),
            repo: "abc".into(),
            folder_tag: Some(folder_tag("/r")),
            reach: Reach::Gitsync { key: "K".into() },
            port: 7431,
            gen: "1".into(),
        };
        let txt = a.txt();
        assert_eq!(txt["transport"], "gitsync");
        assert_eq!(txt["key"], "K");
        // 不会广播仓库的位置。
        assert!(!txt.contains_key("path") && !txt.contains_key("user"));
        a.reach = Reach::Ssh {
            user: "me".into(),
            path: "/r".into(),
        };
        let txt = a.txt();
        assert_eq!(
            (txt["transport"].as_str(), txt["path"].as_str()),
            ("ssh", "/r")
        );
    }

    fn ips(list: &[&str]) -> Vec<IpAddr> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }

    #[test]
    fn builds_ssh_url_from_announcement() {
        let found = parse(
            &txt("windows"),
            &ips(&["192.168.15.228"]),
            22,
            "f",
            "abc",
            "laptop",
        )
        .unwrap();
        assert_eq!(found.peer.name, "windows");
        assert_eq!(
            found.peer.url,
            "ssh://rafael@192.168.15.228/c/Users/rafael/My Repos/demo"
        );
        assert_eq!(
            found.peer.host_key_alias.as_deref(),
            Some("gitsync-windows")
        );

        let v6 = parse(
            &txt("w"),
            &ips(&["fe80::1", "2001:db8::5"]),
            2222,
            "f",
            "abc",
            "me",
        )
        .unwrap();
        assert_eq!(
            v6.peer.url,
            "ssh://rafael@[2001:db8::5]:2222/c/Users/rafael/My Repos/demo"
        );
    }

    #[test]
    fn labels_ipv6_urls() {
        assert_eq!(ipv6_note("ssh://me@10.0.0.9/x"), "");
        assert!(ipv6_note("ssh://me@[2001:db8::5]/x").contains("IPv6"));
    }

    #[test]
    fn prefers_ipv4_and_skips_unusable_addresses() {
        let best = best_address(&ips(&[
            "2001:db8::5",
            "127.0.0.1",
            "169.254.1.1",
            "10.0.0.9",
        ]));
        assert_eq!(best, Some("10.0.0.9".parse().unwrap()));
        assert_eq!(best_address(&ips(&["fe80::1", "::1"])), None);
        // 局域网地址优先于 Tailscale 地址，尽管后者数值更小。
        let lan_first = best_address(&ips(&["100.101.1.2", "192.168.1.5"]));
        assert_eq!(lan_first, Some("192.168.1.5".parse().unwrap()));
        for (ip, expected) in [
            ("100.64.0.1", true),
            ("100.127.255.254", true),
            ("100.128.0.1", false),
            ("100.63.0.1", false),
            ("fd7a:115c:a1e0::1", true),
            ("fd00::1", false),
        ] {
            assert_eq!(is_tailscale(&ip.parse().unwrap()), expected, "{ip}");
        }
    }

    #[test]
    fn ignores_other_repos_and_ourselves() {
        let ip = ips(&["10.0.0.9"]);
        assert_eq!(
            parse(&txt("windows"), &ip, 22, "f", "other", "laptop"),
            Err(Skip::NotOurs)
        );
        assert_eq!(
            parse(&txt("laptop"), &ip, 22, "f", "abc", "laptop"),
            Err(Skip::NotOurs)
        );
    }

    #[test]
    fn rejects_malicious_announcements() {
        let ip = ips(&["10.0.0.9"]);
        let with = |key: &str, val: &str| {
            let mut t = txt("windows");
            t.insert(key.into(), val.into());
            parse(&t, &ip, 22, "f", "abc", "laptop")
        };
        for (key, val) in [
            ("machine", "../../heads/main"),
            ("machine", "a b"),
            ("user", "-oProxyCommand=evil"),
            ("user", "me@evil"),
            ("path", "relative/path"),
            ("path", "/tmp/x\nrm"),
        ] {
            assert!(
                matches!(with(key, val), Err(Skip::Invalid(_))),
                "accepted {key}={val:?}"
            );
        }
        let mut no_gen = txt("windows");
        no_gen.remove("gen");
        assert!(matches!(
            parse(&no_gen, &ip, 22, "f", "abc", "laptop"),
            Err(Skip::Invalid(_))
        ));
    }

    #[test]
    fn windows_logins_lose_the_domain() {
        assert_eq!(
            windows_login(r"AzureAD\RafaelCaetanodaSilva"),
            "rafaelcaetanodasilva"
        );
        assert_eq!(windows_login("Rafael"), "rafael");
    }

    #[test]
    fn windows_paths_become_git_bash_paths() {
        assert_eq!(ssh_path("C:/Users/Me/repos/Demo"), "/c/Users/Me/repos/Demo");
        assert_eq!(ssh_path(r"D:\work\x"), "/d/work/x");
        assert_eq!(ssh_path("/home/me/demo"), "/home/me/demo");
    }
}
