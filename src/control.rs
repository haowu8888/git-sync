//! 已配对的机器之间互相启动、停止同步目录（DESIGN.md §9）。后台服务监听一个固定端口，
//! 每个连接是一行请求 `gitsync/1 <操作> <repo id> <接收方的目录> <发送方的目录>`
//! （以制表符分隔），以 `ok <目录>` 或 `error <原因>` 应答。
//!
//! 对方只能操作已建立对应关系的目录。建立对应关系时，指定的目录必须是同一个仓库
//! （第一个提交相同），因此对方不能借此读取本机上它不知道的仓库。

use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use tracing::{debug, info};

use crate::allow::Allowed;
use crate::connect::{dial, dial_with_timeout};
use crate::discovery::repo_id;
use crate::folders::{folder_path, Folder, Folders, Link};
use crate::git::Git;
use crate::identity::Identity;
use crate::repos;
use crate::serve::{accept_with_limit, listen, Gate, PROTOCOL};
use crate::service::Service;
use crate::text::error_text;
use crate::transfer::{self, TransferConfig};
use crate::trust::TrustList;
use crate::watch;

/// 后台服务监听的端口。
pub const PORT: u16 = 7432;
/// 查询某个仓库当前同步端口的请求前缀：`gitsync/1 port <repo id>\n`。
const PORT_PREFIX: &str = "gitsync/1 port ";
/// 控制与文件传输共用端口时的总并发上限（为启停命令保留充足名额）。
const MAX_TOTAL_CONNECTIONS: usize = 24;
/// 同时接受的文件传输会话上限。
const MAX_TRANSFERS: usize = 8;
/// 请求中有两个路径。
const MAX_LINE: usize = 16 * 1024;
/// 对方可能要先移除旧版服务，在 Windows 上需要几秒。
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
/// 查询仓库端口用于自动发现回退端口，对端离线时尽快返回。
const PORT_QUERY_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const PORT_QUERY_ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// 建立对应关系并开始同步。
    Link,
    /// 取消对应关系。
    Unlink,
    Start,
    Stop,
}

impl Action {
    const ALL: [Self; 4] = [Self::Link, Self::Unlink, Self::Start, Self::Stop];

    fn word(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Unlink => "unlink",
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// 测试在一台机器上运行多个后台服务，用环境变量区分它们的端口。
fn port(var: &str) -> u16 {
    env::var(var)
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(PORT)
}

/// 请 `machine` 对它的目录 `theirs` 执行 `action`；`ours` 是本机对应的目录。
/// 返回对方确认的目录。
pub fn request(
    machine: &str,
    action: Action,
    repo: &str,
    theirs: &str,
    ours: &str,
) -> Result<String> {
    if [theirs, ours]
        .iter()
        .any(|p| p.contains(['\t', '\n', '\r']))
    {
        bail!("目录名中不能有制表符或换行");
    }
    let trusted = TrustList::load()?;
    let Some(peer) = trusted.peers.iter().find(|p| p.machine == machine) else {
        bail!("未配对：{machine}（gitsync list 查看已配对的机器）");
    };
    let Some(host) = &peer.host else {
        bail!("未设置 {machine} 的 IP（gitsync address {machine} <IP>）");
    };
    let port = port("GITSYNC_PEER_CONTROL_PORT");
    let addr = match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(ip)) => format!("[{ip}]:{port}"),
        _ => format!("{host}:{port}"),
    };
    let line = format!("{PROTOCOL}\t{}\t{repo}\t{theirs}\t{ours}\n", action.word());
    let (.., answer) = dial(machine, &addr, &line, MAX_LINE, ANSWER_TIMEOUT)?;
    match answer.split_once(' ') {
        Some(("ok", path)) => Ok(path.to_string()),
        Some(("error", reason)) => bail!("{machine}：{reason}"),
        _ => bail!("{machine}（{addr}）返回了无法识别的内容"),
    }
}

/// 查询对方后台服务（7432）某仓库同步端口的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortQuery {
    /// 对方确认了该目录当前实际监听的同步端口。
    Port(u16),
    /// 对方后台服务在线，但明确告知该目录当前未在同步（此时不可回退到默认端口，
    /// 以免串连到对方同一仓库的另一个副本）。
    NotRunning(String),
    /// 对方离线、未运行后台服务，或版本过旧不支持端口查询：可沿用默认端口。
    Unavailable,
}

/// 向 `machine` 的后台服务（默认端口 7432）查询仓库 `repo`（及可选关联目录 `target_path`）
/// 当前实际监听的同步端口。
pub fn query_port(machine: &str, repo: &str, target_path: Option<&str>) -> PortQuery {
    let Ok(trusted) = TrustList::load() else {
        return PortQuery::Unavailable;
    };
    let Some(peer) = trusted.peers.iter().find(|p| p.machine == machine) else {
        return PortQuery::Unavailable;
    };
    let Some(host) = peer.host.as_deref() else {
        return PortQuery::Unavailable;
    };
    let port = port("GITSYNC_PEER_CONTROL_PORT");
    let addr = match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(ip)) => format!("[{ip}]:{port}"),
        _ => format!("{host}:{port}"),
    };
    let target = target_path.filter(|p| !p.is_empty() && !p.contains(['\t', '\n', '\r']));
    let line = match target {
        Some(path) => format!("{PORT_PREFIX}{repo}\t{path}\n"),
        None => format!("{PORT_PREFIX}{repo}\n"),
    };
    let (.., answer) = match dial_with_timeout(
        machine,
        &addr,
        &line,
        MAX_LINE,
        PORT_QUERY_CONNECT_TIMEOUT,
        PORT_QUERY_ANSWER_TIMEOUT,
    ) {
        Ok(reply) => reply,
        Err(err) => {
            debug!("查询 {machine} 的仓库端口失败：{err:#}");
            return PortQuery::Unavailable;
        }
    };
    if let Some(port) = answer
        .strip_prefix("ok ")
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
    {
        return PortQuery::Port(port);
    }
    // 兼容 0.8.10：旧版端口查询只接受 `gitsync/1 port <repo>`，不认识 `\t<path>`。
    if target.is_some() && answer.trim() == "error 不支持的请求" {
        return query_port(machine, repo, None);
    }
    if let Some(reason) = answer.strip_prefix("error not-running ") {
        return PortQuery::NotRunning(reason.trim().to_string());
    }
    PortQuery::Unavailable
}

/// 开始监听并在后台处理请求，返回端口号。
pub fn start() -> Result<u16> {
    let identity = Identity::load_or_create()?;
    let (listeners, port) = listen(port("GITSYNC_CONTROL_PORT"))?;
    let gate = Gate::default();
    let active_transfers = Arc::new(AtomicUsize::new(0));
    accept_with_limit(listeners, MAX_TOTAL_CONNECTIONS, move |sock| {
        answer(&gate, &identity, &active_transfers, sock)
    });
    Ok(port)
}

fn answer(
    gate: &Gate,
    identity: &Identity,
    active_transfers: &Arc<AtomicUsize>,
    sock: std::net::TcpStream,
) -> Result<()> {
    let Some(mut visitor) = gate.admit(sock, identity, MAX_LINE)? else {
        return Ok(());
    };
    if visitor.line.trim_end_matches('\r') == transfer::HANDSHAKE_LINE {
        return answer_transfer(visitor, active_transfers);
    }
    let answer = match visitor.refused {
        Some(reason) => format!("error {reason}\n"),
        None => {
            let trimmed = visitor.line.trim_end_matches('\r');
            if let Some(repo) = trimmed.strip_prefix(PORT_PREFIX) {
                match handle_port(repo) {
                    Ok(port) => format!("ok {port}\n"),
                    Err(err) => format!("error {}\n", error_text(&err).replace('\n', " ")),
                }
            } else {
                match handle(&visitor.line, &visitor.machine) {
                    Ok(path) => format!("ok {path}\n"),
                    Err(err) => format!("error {}\n", error_text(&err).replace('\n', " ")),
                }
            }
        }
    };
    let mut stream = rustls::Stream::new(&mut visitor.conn, &mut visitor.sock);
    stream.write_all(answer.as_bytes())?;
    stream.flush()?;
    visitor.conn.send_close_notify();
    let _ = visitor.conn.complete_io(&mut visitor.sock);
    Ok(())
}

fn answer_transfer(
    mut visitor: crate::serve::Visitor,
    active_transfers: &Arc<AtomicUsize>,
) -> Result<()> {
    struct TransferSlot(Arc<AtomicUsize>);
    impl Drop for TransferSlot {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    let refusal = if let Some(reason) = visitor.refused {
        Some(reason)
    } else if !TransferConfig::load().map(|c| c.enabled).unwrap_or(true) {
        Some("对方已关闭文件接收".to_string())
    } else {
        None
    };

    if let Some(reason) = refusal {
        let mut stream = rustls::Stream::new(&mut visitor.conn, &mut visitor.sock);
        stream.write_all(format!("error {reason}\n").as_bytes())?;
        stream.flush()?;
        visitor.conn.send_close_notify();
        let _ = visitor.conn.complete_io(&mut visitor.sock);
        return Ok(());
    }

    let _slot = TransferSlot(active_transfers.clone());
    if active_transfers.fetch_add(1, Ordering::SeqCst) >= MAX_TRANSFERS {
        let mut stream = rustls::Stream::new(&mut visitor.conn, &mut visitor.sock);
        stream.write_all("error 对方同时进行的传输任务过多，请稍后重试\n".as_bytes())?;
        stream.flush()?;
        visitor.conn.send_close_notify();
        let _ = visitor.conn.complete_io(&mut visitor.sock);
        return Ok(());
    }

    {
        let mut stream = rustls::Stream::new(&mut visitor.conn, &mut visitor.sock);
        stream.write_all(b"ok\n")?;
        stream.flush()?;
    }
    transfer::handle_session(visitor.conn, visitor.sock, &visitor.machine)
}

/// 查找本机正在同步仓库 `repo`（及可选指定目录 `target_path`）的实际 TCP 端口。
fn handle_port(payload: &str) -> Result<u16> {
    let (repo, target_path) = match payload.split_once('\t') {
        Some((repo, path)) if !path.is_empty() => (repo, Some(path)),
        Some((repo, _)) => (repo, None),
        None => (payload, None),
    };
    if !((1..=64).contains(&repo.len()) && repo.bytes().all(|b| b.is_ascii_hexdigit())) {
        bail!("不支持的请求");
    }
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    if let Ok(folders) = Folders::load() {
        for folder in folders.folders {
            if seen.insert(folder.path.clone()) {
                candidates.push(folder.path);
            }
        }
    }
    if let Ok(recorded) = repos::list() {
        for path in recorded {
            if seen.insert(path.clone()) {
                candidates.push(path);
            }
        }
    }
    if let Some(target) = target_path {
        let matched = candidates
            .iter()
            .find(|path| same_folder_path(path, target))
            .map(String::as_str)
            .unwrap_or(target);
        if Path::new(matched).is_dir() {
            let git = Git::new(matched);
            if let Some(port) = watch::serving_port(&git) {
                if repo_id(&git).ok().flatten().as_deref() == Some(repo) {
                    return Ok(port);
                }
            }
        }
        bail!("not-running 对方未启动该目录的同步（{target}）");
    }
    for path in candidates {
        if !Path::new(&path).is_dir() {
            continue;
        }
        let git = Git::new(&path);
        let Some(port) = watch::serving_port(&git) else {
            continue;
        };
        if repo_id(&git).ok().flatten().as_deref() == Some(repo) {
            return Ok(port);
        }
    }
    bail!("对方没有在同步这个仓库")
}

fn same_folder_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_string();
    let (a, b) = (norm(a), norm(b));
    if cfg!(windows) {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

/// 执行 `machine` 发来的请求，返回本机的目录。
fn handle(line: &str, machine: &str) -> Result<String> {
    let parts: Vec<&str> = line.trim_end_matches('\r').split('\t').collect();
    let [PROTOCOL, word, repo, ours, theirs] = parts[..] else {
        bail!("两台机器的 gitsync 版本不同，请都更新");
    };
    let Some(action) = Action::ALL.into_iter().find(|a| a.word() == word) else {
        bail!("两台机器的 gitsync 版本不同，请都更新");
    };
    if !Allowed::load()?.remote_control {
        bail!("对方禁止远程启停（remote_control = false）");
    }

    if action == Action::Link {
        let dir = expand(ours);
        if !dir.is_absolute() {
            bail!("请填写对方的完整路径：{ours}");
        }
        if !dir.is_dir() {
            bail!("对方没有目录 {ours}，请先在对方克隆仓库");
        }
        let git = Git::new(&dir);
        if repo_id(&git)?.as_deref() != Some(repo) {
            bail!("两边不是同一个仓库，请从同一处克隆");
        }
        watch::check_worktree_conflict(&git)?;
        let path = folder_path(&git)?;
        Service::remove_legacy(&git)?;
        Folders::update(|folders| {
            let folder = folders.entry(&path);
            folder.set_link(machine, theirs);
            folder.enabled = true;
        })?;
        info!("{machine} 把 {path} 与它的 {theirs} 建立了对应关系，开始同步");
        return Ok(path);
    }

    let folders = Folders::load()?;
    if folders
        .get(ours)
        .and_then(|folder| folder.link(machine))
        .is_none()
    {
        bail!("对方目录未关联，请重新运行 gitsync link");
    }
    if action == Action::Start {
        let git = Git::new(ours);
        watch::check_worktree_conflict(&git)?;
        Service::remove_legacy(&git)?;
    }
    Folders::update(|folders| {
        // 本机可能刚刚移除了它，或取消了关联。
        let folder = folders.get_mut(ours);
        let Some(folder) = folder.filter(|folder| folder.link(machine).is_some()) else {
            return;
        };
        match action {
            Action::Unlink => folder.unlink(machine),
            _ => folder.enabled = action == Action::Start,
        }
    })?;
    match action {
        Action::Start => info!("{machine} 启动了 {ours} 的同步"),
        Action::Stop => info!("{machine} 停止了 {ours} 的同步"),
        _ => info!("{machine} 取消了 {ours} 的对应关系"),
    }
    Ok(ours.to_string())
}

/// 把开头的 `~` 换成用户目录。
fn expand(path: &str) -> PathBuf {
    let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    match (path.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            Path::new(&home).join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(path),
    }
}

/// 已发出的请求：机器名，以及从哪里得到结果。
pub type Asked = (String, Receiver<Result<String>>);

/// 请各个目录对应的机器启动、停止或移除对应关系，立即返回；结果与 `folders` 一一对应。
/// 各台机器同时进行，但每台同时只有几个请求：对方会丢弃过多的连接（serve::MAX_CONNECTIONS）。
pub fn request_all(action: Action, folders: &[&Folder]) -> Vec<Vec<Asked>> {
    const AT_ONCE: usize = 3;
    let mut queues: HashMap<String, VecDeque<_>> = HashMap::new();
    let mut ask = |folder: &Folder, link: &Link| {
        let (tx, rx) = mpsc::channel();
        let job = (link.path.clone(), folder.path.clone(), tx);
        queues
            .entry(link.machine.clone())
            .or_default()
            .push_back(job);
        (link.machine.clone(), rx)
    };
    let asked = folders
        .iter()
        .map(|folder| folder.links.iter().map(|link| ask(folder, link)).collect())
        .collect();
    for (machine, queue) in queues {
        let threads = queue.len().min(AT_ONCE);
        let work = Arc::new((machine, Mutex::new(queue)));
        for _ in 0..threads {
            let work = work.clone();
            std::thread::spawn(move || {
                let (machine, queue) = &*work;
                let next = || queue.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
                while let Some((theirs, ours, tx)) = next() {
                    // 只有建立对应关系时对方才检查仓库标识，这里不用提供。
                    let _ = tx.send(request(machine, action, "", &theirs, &ours));
                }
            });
        }
    }
    asked
}
