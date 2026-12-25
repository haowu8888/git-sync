//! 用普通的 `git fetch` 拉取对端的分支和快照：`gitsync://` 对端走 gitsync 传输
//! （DESIGN.md §11），其他走 ssh（或 URL 指定的方式）。见 DESIGN.md §5。
//!
//! 只拉不推：绝不向对端写入。对端的分支放在私有命名空间里，
//! 绝不触碰本机自己的分支：
//!
//! ```text
//! 对端 refs/heads/*            → refs/gitsync-peers/<peer>/heads/*
//! 对端 refs/gitsync/<peer>/*   → refs/gitsync/<peer>/*
//! ```

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};

use anyhow::{Context, Result};

use crate::config::{gitsync_address, Peer};
use crate::discovery::repo_id;
use crate::git::Git;
use crate::serve::default_port;
use crate::trust::TrustList;

/// 对端的分支在本地的存放位置。
pub fn peer_heads_prefix(peer: &str) -> String {
    format!("refs/gitsync-peers/{peer}/heads/")
}

/// 以前拉取过的对端（存在 `refs/gitsync-peers/<peer>/` 命名空间），
/// 包括在局域网中发现而非配置的对端。
pub fn fetched_peer_names(git: &Git) -> Result<Vec<String>> {
    let refs = git.refs()?;
    let mut names: Vec<String> = refs
        .under(&["refs/gitsync-peers/"])
        .filter_map(|(name, _)| name.strip_prefix("refs/gitsync-peers/")?.split('/').next())
        .map(str::to_string)
        .collect();
    names.dedup();
    Ok(names)
}

/// 对端的一个分支。
pub struct PeerHead {
    pub name: String,
    pub theirs: String,
    /// 本机同名分支的提交；本机没有这个分支时为 `None`。
    pub ours: Option<String>,
}

/// 从 `peer` 拉取的全部分支，以及本机的同名分支。
pub fn peer_heads(git: &Git, peer: &str) -> Result<Vec<PeerHead>> {
    let prefix = peer_heads_prefix(peer);
    let refs = git.refs()?;
    let ours: HashMap<&str, &str> = refs
        .under(&["refs/heads/"])
        .filter_map(|(name, oid)| Some((name.strip_prefix("refs/heads/")?, oid)))
        .collect();
    let prefixes = [prefix.as_str()];
    let theirs = refs
        .under(&prefixes)
        .filter_map(|(name, oid)| Some((name.strip_prefix(&prefix)?, oid)));
    Ok(theirs
        .map(|(name, theirs)| PeerHead {
            name: name.to_string(),
            theirs: theirs.to_string(),
            ours: ours.get(name).map(ToString::to_string),
        })
        .collect())
}

/// 配对时记住了地址的对端（例如 Tailscale 上的机器），端口为本仓库的默认端口。
pub fn remembered_peers(git: &Git, machine_id: &str) -> Result<Vec<Peer>> {
    let known: Vec<(String, IpAddr)> = TrustList::load()?
        .peers
        .into_iter()
        .filter(|p| p.machine != machine_id)
        .filter_map(|p| Some((p.machine, p.host?.parse().ok()?)))
        .collect();
    if known.is_empty() {
        return Ok(Vec::new());
    }
    let Some(repo) = repo_id(git)? else {
        return Ok(Vec::new());
    };
    let port = default_port(&repo);
    let url = |ip| format!("gitsync://{}", SocketAddr::new(ip, port));
    Ok(known
        .into_iter()
        .map(|(machine, ip)| Peer::new(machine, url(ip)))
        .collect())
}

/// 一次拉取中发生变化的 ref。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefChange {
    pub name: String,
    /// 新 ref 时为 `None`。
    pub old: Option<String>,
    /// ref 被删除时为 `None`（对端删除了它）。
    pub new: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchReport {
    pub peer: String,
    pub changes: Vec<RefChange>,
    /// 对端在 `refs/gitsync/<peer>/` 下没有快照时为 false，
    /// 通常说明它的 `machine_id` 与我们给它起的名字不同。
    pub has_snapshot: bool,
}

/// 拉取一个对端。对端不可达或 ssh 需要密码时失败。
pub fn fetch_peer(git: &Git, peer: &Peer) -> Result<FetchReport> {
    let git = &git.remembering();
    let heads = peer_heads_prefix(&peer.name);
    let snapshots = format!("refs/gitsync/{}/", peer.name);
    let before = list_refs(git, &[&heads, &snapshots])?;

    let heads_spec = format!("+refs/heads/*:{heads}*");
    let snapshots_spec = format!("+{snapshots}*:{snapshots}*");
    let mut args = Vec::new();
    let mut envs = vec![("GIT_TERMINAL_PROMPT", "0")];
    let ssh;
    let url = if peer.url.starts_with("gitsync:") {
        // 只对这一条命令放行；用户自己的 git 仍然禁用 ext::。
        args.extend(["-c", "protocol.ext.allow=always"]);
        ext_url(git, peer)?
    } else {
        ssh = ssh_command(git, peer.host_key_alias.as_deref())?;
        if let Some(ssh) = &ssh {
            envs.push(("GIT_SSH_COMMAND", ssh.as_str()));
        }
        peer.url.clone()
    };
    args.extend([
        "fetch",
        "--quiet",
        "--no-tags",
        "--prune",
        // FETCH_HEAD 属于用户自己的 `git fetch`/`git pull`。
        "--no-write-fetch-head",
        &url,
        &heads_spec,
        &snapshots_spec,
    ]);
    git.run_env(&args, &envs)
        .map_err(|err| match ssh_hint(&format!("{err:#}"), peer) {
            Some(hint) => err.context(hint),
            None => err,
        })
        .with_context(|| format!("从 {:?}（{}）拉取失败", peer.name, peer.url))?;

    let after = list_refs(git, &[&heads, &snapshots])?;
    let has_snapshot = after.keys().any(|name| name.starts_with(&snapshots));
    Ok(FetchReport {
        peer: peer.name.clone(),
        changes: diff_refs(&before, &after),
        has_snapshot,
    })
}

/// 让 git 通过 `gitsync connect` 拉取的 `ext::` URL：
/// `ext::<gitsync> connect <peer> <host:port> <repo id> %S`。
fn ext_url(git: &Git, peer: &Peer) -> Result<String> {
    let addr = gitsync_address(&peer.url)?;
    let repo = repo_id(git)?.context("本仓库还没有提交，其他机器无法判断是不是同一个项目")?;
    let exe = match std::env::var_os("GITSYNC_EXE") {
        Some(exe) => std::path::PathBuf::from(exe),
        None => std::env::current_exe().context("找不到 gitsync 程序")?,
    };
    let exe = exe.to_string_lossy();
    let exe = exe.strip_prefix(r"\\?\").unwrap_or(&exe);
    Ok(format!(
        "ext::{} connect {} {} {} %S",
        ext_escape(exe),
        ext_escape(&peer.name),
        ext_escape(addr),
        ext_escape(&repo)
    ))
}

/// `ext::` 按空格拆分命令并展开 `%` 序列：字面空格写作 `% `，`%` 写作 `%%`。
fn ext_escape(arg: &str) -> String {
    arg.replace('%', "%%").replace(' ', "% ")
}

/// ssh 绝不能停下来询问密码或主机密钥：gitsync 是无人值守运行的。
/// 仅在用户没有配置自己的 ssh 命令时使用。
///
/// `host_key_alias`（用于通过 mDNS 发现的对端）让 ssh 按该名字而不是
/// IP 地址校验主机密钥。
fn ssh_command(git: &Git, host_key_alias: Option<&str>) -> Result<Option<String>> {
    if std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some() {
        return Ok(None);
    }
    if git.try_run(&["config", "core.sshCommand"])?.is_some() {
        return Ok(None);
    }
    let mut command = "ssh -o BatchMode=yes -o ConnectTimeout=10 \
         -o ServerAliveInterval=10 -o ServerAliveCountMax=3"
        .to_string();
    if let Some(alias) = host_key_alias {
        // 别名是固定前缀加校验过的机器 id：无需加引号。
        command.push_str(&format!(" -o HostKeyAlias={alias}"));
    }
    Ok(Some(command))
}

/// 针对新环境常见 ssh 失败的建议，因为 gitsync 无法代替用户回答 ssh 的提问。
fn ssh_hint(error: &str, peer: &Peer) -> Option<String> {
    let host = peer
        .url
        .strip_prefix("ssh://")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("对方机器");
    let target = ssh_target(host);
    if error.contains("Host key verification failed") {
        let command = match &peer.host_key_alias {
            Some(alias) => format!("ssh -o HostKeyAlias={alias} {target}"),
            None => format!("ssh {target}"),
        };
        Some(format!(
            "ssh 还不认识这台机器的主机密钥；请手动运行一次 `{command}` 并接受它"
        ))
    } else if error.contains("Permission denied") {
        Some(format!(
            "ssh 需要免密的密钥登录；请把公钥加入 {host} 的 ~/.ssh/authorized_keys（或加载到 ssh-agent）"
        ))
    } else {
        None
    }
}

/// 把 URL 中的 `user@host:port` 转成 `ssh` 命令的参数：
/// `-p port user@host`（ssh 的端口是选项，IPv6 不带方括号）。
pub fn ssh_target(authority: &str) -> String {
    let (user, rest) = match authority.rsplit_once('@') {
        Some((user, rest)) => (format!("{user}@"), rest),
        None => (String::new(), authority),
    };
    let (addr, port) = match rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
        Some((addr, tail)) => (addr, tail.strip_prefix(':')),
        None => match rest.rsplit_once(':') {
            Some((addr, port)) => (addr, Some(port)),
            None => (rest, None),
        },
    };
    match port {
        Some(port) => format!("-p {port} {user}{addr}"),
        None => format!("{user}{addr}"),
    }
}

fn list_refs(git: &Git, prefixes: &[&str]) -> Result<BTreeMap<String, String>> {
    let refs = git.refs()?;
    let found = refs.under(prefixes);
    Ok(found
        .map(|(name, oid)| (name.to_string(), oid.to_string()))
        .collect())
}

fn diff_refs(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<RefChange> {
    let mut names: Vec<&String> = before.keys().chain(after.keys()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter(|name| before.get(*name) != after.get(*name))
        .map(|name| RefChange {
            name: name.clone(),
            old: before.get(name).cloned(),
            new: after.get(name).cloned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{ext_escape, ssh_hint, ssh_target};
    use crate::config::Peer;

    #[test]
    fn ext_escaping() {
        assert_eq!(
            ext_escape("C:/Program Files/gitsync 100%.exe"),
            "C:/Program% Files/gitsync% 100%%.exe"
        );
        assert_eq!(ext_escape("[2001:db8::5]:7431"), "[2001:db8::5]:7431");
    }

    #[test]
    fn ssh_targets() {
        assert_eq!(ssh_target("me@host"), "me@host");
        assert_eq!(ssh_target("me@10.0.0.9:2222"), "-p 2222 me@10.0.0.9");
        assert_eq!(
            ssh_target("me@[2001:db8::5]:2222"),
            "-p 2222 me@2001:db8::5"
        );
        assert_eq!(ssh_target("me@[2001:db8::5]"), "me@2001:db8::5");
    }

    #[test]
    fn hints_for_common_ssh_failures() {
        let peer = Peer::new("desktop", "ssh://me@desktop.local/code/proj");
        let host_key = ssh_hint("Host key verification failed.", &peer).unwrap();
        assert!(host_key.contains("`ssh me@desktop.local`"), "{host_key}");
        let denied = ssh_hint("Permission denied (publickey).", &peer).unwrap();
        assert!(denied.contains("authorized_keys"), "{denied}");
        assert_eq!(ssh_hint("Connection refused", &peer), None);
    }

    #[test]
    fn host_key_hint_for_discovered_peer_uses_the_alias() {
        let mut peer = Peer::new("windows", "ssh://me@10.0.0.9:2222/c/repo");
        peer.host_key_alias = Some("gitsync-windows".into());
        let hint = ssh_hint("Host key verification failed.", &peer).unwrap();
        assert!(
            hint.contains("`ssh -o HostKeyAlias=gitsync-windows -p 2222 me@10.0.0.9`"),
            "{hint}"
        );
    }
}
