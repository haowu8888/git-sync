//! `gitsync watch` 守护进程。文件变化时（经过防抖）做快照，并以定时器作为保底
//! （DESIGN.md §3）。通过 mDNS 公布本机并发现对端（§4）。在后台线程中，对端公布有新内容
//! 时进行拉取（静态对端按定时器），并应用其中安全的部分（§5、§6）。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use notify::RecursiveMode;
use notify_debouncer_full::{new_debouncer, DebounceEventResult};
use tracing::{debug, info, warn};

use crate::apply::{fast_forward_branches, sync_peer, Plan, SyncReport};
use crate::config::{gitsync_address, Config, Discovery, Peer, Transport};
use crate::connect::notify;
use crate::control::{self, PortQuery};
use crate::discovery::{
    folder_tag, gen, ipv6_note, repo_id, Announcement, Mdns, PeerEvent, Reach,
};
use crate::fetch::{fetch_peer, remembered_peers};
use crate::folders::{folder_path, Folders};
use crate::git::Git;
use crate::identity::Identity;
use crate::lock::{replace_file, repo_lock, ProcessLock};
use crate::serve;
use crate::snapshot::{snapshot, Outcome};

/// 记录当前拉取失败的对端及其原因，供 `gitsync status` / `gitsync list` 显示。
/// 只在 `gitsync watch` 持有进程锁时可信。
const PEER_ERRORS_FILE: &str = "gitsync-peers.toml";
/// 记录当前 `gitsync watch` 实际监听的 TCP 端口，供本机后台服务响应跨网络对端的端口查询。
/// 只在 `gitsync watch` 持有进程锁时可信。
const SERVE_PORT_FILE: &str = "gitsync-serve.port";

/// 对于会公布新内容的对端，仍然每隔这么久拉取一次，
/// 以防公布信息丢失（mDNS 基于 UDP）。
const SAFETY_POLL: Duration = Duration::from_secs(300);

/// 防抖器每隔防抖时间的四分之一检查一次；时间为 0 时会一直占满一个 CPU 核心。
const MIN_DEBOUNCE: Duration = Duration::from_millis(50);

/// 一直运行，直到进程被停止（Ctrl+C，或服务管理器发送的 SIGTERM）。
/// `until_stdin_closes` 时，标准输入关闭也会停止：后台服务用它来停止同步，
/// 后台服务自己意外结束时也不会留下没人管理的 watch。
pub fn watch(git: &Git, machine_id: &str, config: &Config, until_stdin_closes: bool) -> Result<()> {
    let debounce = Duration::from_millis(config.debounce_ms);
    let poll = Duration::from_secs(config.poll_interval_secs);
    // 使用规范化路径，以便与监听事件中的路径比较。
    let git_dir = git.git_dir()?.canonicalize()?;
    let common_dir = git.git_common_dir()?.canonicalize()?;
    // 每个仓库只允许一个监听进程：两个会在局域网中公布相同的名字。
    let _lock = match ProcessLock::acquire(&git_dir, "watch")? {
        Some(lock) => lock,
        None => {
            bail!("本仓库已有 gitsync watch 在运行（可能是后台服务，用 `gitsync status` 查看）")
        }
    };
    // 同一个 Git 仓库的不同 worktree 共用 .git/refs，同时同步会互相覆盖快照。
    let _repo_lock = match ProcessLock::acquire(&common_dir, "repo-watch")? {
        Some(lock) => lock,
        None => {
            bail!("同一 Git 仓库的另一个工作树（git worktree）正在同步；共用 .git/refs 会互相覆盖快照，请改用独立的 git clone 或先停止另一个工作树")
        }
    };
    let _ = fs::remove_file(peer_errors_path(&git_dir));
    let _ = fs::remove_file(serve_port_path(&git_dir));
    let workdir = git.workdir().canonicalize()?;
    let (tx, rx) = mpsc::channel::<DebounceEventResult>();

    let announced: Arc<OnceLock<Arc<Presence>>> = Arc::default();
    {
        let (git_dir, announced) = (git_dir.clone(), announced.clone());
        let _ = ctrlc::set_handler(move || stop(&git_dir, &announced));
    }
    if until_stdin_closes {
        let (git_dir, announced) = (git_dir.clone(), announced.clone());
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            stop(&git_dir, &announced);
        });
    }

    // 在整个循环期间保持防抖器存活；释放它就会停止监听。
    let _debouncer = match new_debouncer(debounce.max(MIN_DEBOUNCE), None, tx) {
        Ok(mut debouncer) => match debouncer.watch(&workdir, RecursiveMode::Recursive) {
            Ok(()) => Some(debouncer),
            Err(err) => {
                warn!("无法监视文件变化（{err}），只使用定时检查");
                None
            }
        },
        Err(err) => {
            warn!("无法监视文件变化（{err}），只使用定时检查");
            None
        }
    };

    if let Err(err) = crate::repos::record(git) {
        warn!("无法把本仓库加入 `gitsync list`：{err:#}");
    }
    info!(
        "正在监视 {}（每 {} 秒检查一次）",
        display_path(&workdir),
        poll.as_secs()
    );
    take_snapshot(git, machine_id);

    // 对端线程在同一个通道上接收对端消息（来自 mDNS，或对端直接发来的通知）
    // 和本地变化（来自下面的快照循环）。
    let (nudge, loop_rx) = mpsc::channel();
    let on_changed = {
        let nudge = nudge.clone();
        Box::new(move |machine: &str| {
            let _ = nudge.send(LoopEvent::News(machine.to_string()));
        })
    };
    let serving = match config.transport {
        Transport::Gitsync => match serve::start(git, config.serve.port, on_changed) {
            Ok(port) => {
                if let Err(err) = replace_file(&serve_port_path(&git_dir), &port.to_string()) {
                    warn!("记录监听端口失败：{err:#}");
                }
                info!("正在 TCP 端口 {port} 上为已配对的机器提供数据（gitsync 传输）");
                Some(port)
            }
            Err(err) => {
                warn!("无法通过 gitsync 传输提供数据（{err:#}），其他机器不能从本机拉取");
                None
            }
        },
        Transport::Ssh => None,
    };
    let presence = start_mdns(git, machine_id, config, serving).map(Arc::new);
    let peer_events = presence.as_ref().and_then(|p| p.browse());
    if let Some(presence) = &presence {
        let _ = announced.set(presence.clone());
    }

    if let Some(peer_events) = peer_events {
        let nudge = nudge.clone();
        std::thread::spawn(move || {
            for event in peer_events {
                if nudge.send(LoopEvent::Peer(event)).is_err() {
                    return;
                }
            }
            warn!("mDNS 已停止，只使用已知地址的机器");
        });
    }
    // 使用独立线程，这样缓慢或不可达的对端不会耽误快照。
    let mut peers = PeerLoop {
        git: git.clone(),
        git_dir: git_dir.clone(),
        machine_id: machine_id.to_string(),
        poll,
        presence: presence.clone(),
        remember: config.transport == Transport::Gitsync,
        notified: None,
        peers: BTreeMap::new(),
    };
    for peer in &config.peers {
        peers.add(peer.clone(), true);
    }
    std::thread::spawn(move || peers.run(loop_rx));
    // 刚启动时也通知一次：对端可能正等着本机上线。
    let _ = nudge.send(LoopEvent::LocalChange);

    let after_snapshot = || {
        let created = take_snapshot(git, machine_id);
        if let Some(presence) = &presence {
            presence.refresh();
        }
        // 本机可能刚好具备了应用对端搁置改动的条件：
        // 例如用户撤销了冲突的修改，或取消了暂存。
        let _ = nudge.send(LoopEvent::LocalChange);
        created
    };
    // 从上一次检查算起：不相关的文件事件再多，也不会推迟定时检查。
    let mut next_check = Instant::now() + poll;
    // 上一批文件事件没有带来新的快照：可能有程序在不断写入被忽略的文件。
    let mut idle_events = false;
    loop {
        match rx.recv_timeout(next_check.saturating_duration_since(Instant::now())) {
            Ok(Ok(events)) => {
                let paths: HashSet<&Path> = events
                    .iter()
                    .flat_map(|event| event.paths.iter())
                    .map(|path| path.as_path())
                    .filter(|path| is_relevant(path, &git_dir))
                    .collect();
                if paths.is_empty()
                    || (idle_events && only_ignored(git, &workdir, &git_dir, &paths))
                {
                    continue;
                }
                idle_events = !after_snapshot();
                next_check = Instant::now() + poll;
            }
            Ok(Err(errors)) => {
                for err in errors {
                    warn!("文件监视出错：{err}");
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                after_snapshot();
                next_check = Instant::now() + poll;
            }
            // 仅在监听器无法启动时发生：一直轮询。
            Err(RecvTimeoutError::Disconnected) => loop {
                std::thread::sleep(poll);
                after_snapshot();
            },
        }
    }
}

/// 收到 Ctrl+C、SIGTERM 或后台服务的停止请求。先等正在进行的快照或应用完成：中途退出
/// 会让文件和暂存区停在一半。再主动告别，让对端立即忘记本机，而不是等公布信息过期。
fn stop(git_dir: &Path, announced: &OnceLock<Arc<Presence>>) {
    let _lock = repo_lock(git_dir).map_err(|err| warn!("停止时没能等待同步完成：{err:#}"));
    let _ = fs::remove_file(peer_errors_path(git_dir));
    let _ = fs::remove_file(serve_port_path(git_dir));
    if let Some(presence) = announced.get() {
        presence.mdns.goodbye();
    }
    std::process::exit(130);
}

/// 尝试做一次快照。错误只记日志，不致命：例如另一个 git 命令可能短暂
/// 占用 `.git/index.lock`；下一次会重试。保存了新的快照时返回 true。
fn take_snapshot(git: &Git, machine_id: &str) -> bool {
    let result = git.git_dir().and_then(|git_dir| {
        let _lock = repo_lock(&git_dir)?;
        snapshot(git, machine_id)
    });
    match result {
        Ok(Outcome::Created(commit)) => info!("已保存快照 {}", short(&commit)),
        Ok(Outcome::Unchanged) => {
            debug!("没有改动");
            return false;
        }
        Err(err) => {
            warn!("保存快照失败：{err:#}");
            return false;
        }
    }
    true
}

/// 本机在网络上的呈现：保持公布信息为最新。
struct Presence {
    mdns: Mdns,
    git: Git,
    machine_id: String,
    /// 对端如何访问本机以及使用哪个端口；无法访问时（gitsync 监听失败）
    /// 为 `None`：此时只寻找对端。
    reach: Option<(Reach, u16)>,
    repo: String,
}

/// 如果配置要求，则启动 mDNS。出现问题只记日志，gitsync 会仅用静态对端继续运行。
/// `serving` 是 gitsync 传输的端口（如果正在监听）。
fn start_mdns(
    git: &Git,
    machine_id: &str,
    config: &Config,
    serving: Option<u16>,
) -> Option<Presence> {
    if config.discovery != Discovery::Mdns {
        return None;
    }
    let repo = match repo_id(git) {
        Ok(Some(repo)) => repo,
        Ok(None) => {
            warn!("第一次提交之后才会启动 mDNS 发现，现在只使用已知地址的机器");
            return None;
        }
        Err(err) => {
            warn!("mDNS 发现不可用（{err:#}），只使用已知地址的机器");
            return None;
        }
    };
    let reach = match (config.transport, serving) {
        (Transport::Gitsync, None) => None,
        (Transport::Gitsync, Some(port)) => match Identity::load_or_create() {
            Ok(identity) => Some((
                Reach::Gitsync {
                    key: identity.fingerprint,
                },
                port,
            )),
            Err(err) => {
                warn!("无法读取本机密钥（{err:#}），不在局域网中公布本机");
                None
            }
        },
        (Transport::Ssh, _) => match Reach::ssh(git, config) {
            Ok(reach) => Some(reach),
            Err(err) => {
                warn!("无法通过 mDNS 公布本机（{err:#}），其他机器将找不到本机");
                None
            }
        },
    };
    let mdns = match Mdns::start() {
        Ok(mdns) => mdns,
        Err(err) => {
            warn!("mDNS 不可用（{err:#}），只使用已知地址的机器");
            return None;
        }
    };
    let presence = Presence {
        mdns,
        git: git.clone(),
        machine_id: machine_id.to_string(),
        reach,
        repo,
    };
    if let Some((reach, port)) = &presence.reach {
        match presence.announce() {
            Ok(_) => match reach {
                Reach::Ssh { user, path } => {
                    info!("正在局域网中公布本机，名称 {machine_id}（ssh://{user}@<本机>{path}）")
                }
                Reach::Gitsync { .. } => {
                    info!("正在局域网中公布本机，名称 {machine_id}（gitsync 传输，端口 {port}）")
                }
            },
            Err(err) => {
                warn!("无法通过 mDNS 公布本机（{err:#}），其他机器将找不到本机")
            }
        }
    }
    Some(presence)
}

impl Presence {
    /// 公布本机当前状态；有变化时返回 true。
    fn announce(&self) -> Result<bool> {
        let Some((reach, port)) = &self.reach else {
            return Ok(false);
        };
        match Announcement::for_repo(&self.git, &self.machine_id, reach, *port)? {
            Some(announcement) => self.mdns.announce(&announcement),
            None => Ok(false),
        }
    }

    /// 如果分支或快照有变化（新的 `gen`），则重新公布。
    fn refresh(&self) {
        match self.announce() {
            Ok(true) => debug!("已公布新的状态标识"),
            Ok(false) => {}
            Err(err) => warn!("无法通过 mDNS 公布本机：{err:#}"),
        }
    }

    fn browse(&self) -> Option<Receiver<PeerEvent>> {
        match self.mdns.browse(&self.repo, &self.machine_id) {
            Ok(events) => Some(events),
            Err(err) => {
                warn!("无法通过 mDNS 查找其他机器（{err:#}），只使用已知地址的机器");
                None
            }
        }
    }
}

/// 对端线程所等待的事件。
enum LoopEvent {
    /// 对端出现、公布了新内容，或离开。
    Peer(PeerEvent),
    /// 对端直接通知它有新内容（附机器 id）。
    News(String),
    /// 做过一次快照尝试；本机状态可能已变化。
    LocalChange,
}

/// 后台线程负责保持同步的一个对端。
struct Tracked {
    peer: Peer,
    /// 在配置中列出（配置里的 URL 优先于公布的 URL）。
    is_static: bool,
    /// 配对时记住的地址：mDNS 发现不到它，或公布的地址连不上时使用。
    fallback: Option<Peer>,
    /// 当前正通过 mDNS 公布自己，因此新消息会自动到达。
    announced: bool,
    /// 是否已向对方后台服务（7432）探测过本仓库的实际同步端口。
    port_probed: bool,
    /// 最近一次记录的对方关联目录路径（变化时重新向 7432 查询端口）。
    linked_path: Option<String>,
    gen: Option<String>,
    next_fetch: Instant,
    /// 最近一次拉取失败的原因；拉取成功后清空。
    fetch_error: Option<String>,
    /// 上一次记录的“等待中”状态，每种只记录一次。
    last_plan: Option<String>,
    /// 上一次检查后确认没有内容需要应用，当时所有相关 ref 的指纹。
    settled: Option<String>,
}

struct PeerLoop {
    git: Git,
    git_dir: PathBuf,
    machine_id: String,
    poll: Duration,
    presence: Option<Arc<Presence>>,
    /// 是否使用配对时记住的地址（仅 gitsync 传输）。
    remember: bool,
    /// 上一次通知对端时本机内容的指纹。
    notified: Option<String>,
    peers: BTreeMap<String, Tracked>,
}

impl PeerLoop {
    fn add(&mut self, peer: Peer, is_static: bool) {
        self.peers.insert(
            peer.name.clone(),
            Tracked {
                fallback: (!is_static).then(|| peer.clone()),
                peer,
                is_static,
                announced: false,
                port_probed: false,
                linked_path: None,
                gen: None,
                next_fetch: Instant::now(),
                fetch_error: None,
                last_plan: None,
                settled: None,
            },
        );
    }

    fn save_peer_errors(&self) {
        let errors: BTreeMap<&str, &str> = self
            .peers
            .iter()
            .filter_map(|(name, t)| Some((name.as_str(), t.fetch_error.as_deref()?)))
            .collect();
        let path = peer_errors_path(&self.git_dir);
        if errors.is_empty() {
            let _ = fs::remove_file(path);
        } else if let Ok(text) = toml::to_string(&errors) {
            let _ = replace_file(&path, &text);
        }
    }

    /// 重新读取配对时记住的地址，使 `watch` 运行期间完成的配对立即生效。
    fn load_remembered(&mut self, git: &Git) {
        if !self.remember {
            return;
        }
        let peers = match remembered_peers(git, &self.machine_id) {
            Ok(peers) => peers,
            Err(err) => {
                debug!("读取已配对的机器失败：{err:#}");
                return;
            }
        };
        // 已取消配对，或去掉了 IP 的机器。
        let mut removed_error = false;
        self.peers.retain(|name, tracked| {
            if !tracked.is_static && !peers.iter().any(|peer| peer.name == *name) {
                tracked.fallback = None;
            }
            let keep = tracked.is_static || tracked.announced || tracked.fallback.is_some();
            if !keep && tracked.fetch_error.is_some() {
                removed_error = true;
            }
            keep
        });
        if removed_error {
            self.save_peer_errors();
        }
        for peer in peers {
            match self.peers.get_mut(&peer.name) {
                Some(tracked) if tracked.is_static || tracked.fallback.as_ref() == Some(&peer) => {}
                Some(tracked) => {
                    // 正在使用记住的地址（含自动解析出的端口）时，换成新的 IP。
                    if !tracked.announced {
                        tracked.peer = peer.clone();
                        tracked.port_probed = false;
                        tracked.next_fetch = Instant::now();
                    }
                    tracked.fallback = Some(peer);
                }
                None => {
                    info!("使用已配对的机器 {}，地址 {}", peer.name, peer.url);
                    self.add(peer, false);
                }
            }
        }
    }

    /// 本机内容有变化时，直接通知那些收不到 mDNS 公布的对端。
    /// 离线的对端跳过：它们上线后会主动拉取。
    fn notify_peers(&mut self, git: &Git) {
        let targets: Vec<(String, String)> = self
            .peers
            .iter()
            .filter(|(_, tracked)| !tracked.announced && tracked.fetch_error.is_none())
            // ssh 对端没有通知机制
            .filter_map(|(name, t)| Some((name, gitsync_address(&t.peer.url).ok()?)))
            .map(|(name, addr)| (name.clone(), addr.to_string()))
            .collect();
        if targets.is_empty() {
            return;
        }
        let (Ok(now), Ok(Some(repo))) = (gen(git, &self.machine_id), repo_id(git)) else {
            return;
        };
        if self.notified.as_ref() == Some(&now) {
            return;
        }
        self.notified = Some(now);
        for (name, addr) in targets {
            let repo = repo.clone();
            std::thread::spawn(move || {
                if let Err(err) = notify(&name, &addr, &repo) {
                    debug!("通知 {name} 失败：{err:#}");
                }
            });
        }
    }

    /// 在对端公布新内容时（或定时器到期时）拉取，并应用其中安全的部分，
    /// 一直循环。
    fn run(mut self, events: Receiver<LoopEvent>) {
        self.load_remembered(&self.git.clone());
        loop {
            let now = Instant::now();
            let wait = self
                .peers
                .values()
                .map(|t| t.next_fetch.saturating_duration_since(now))
                .min()
                .unwrap_or(self.poll);
            let mut local_change = false;
            match events.recv_timeout(wait) {
                Ok(first) => {
                    for event in std::iter::once(first).chain(events.try_iter()) {
                        match event {
                            LoopEvent::Peer(event) => self.handle(event),
                            LoopEvent::News(name) => {
                                if !self.peers.contains_key(&name) {
                                    self.load_remembered(&self.git.clone());
                                }
                                if let Some(tracked) = self.peers.get_mut(&name) {
                                    tracked.next_fetch = Instant::now();
                                }
                            }
                            LoopEvent::LocalChange => local_change = true,
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                // 快照循环已退出：进程正在结束。
                Err(RecvTimeoutError::Disconnected) => return,
            }

            if local_change {
                let git = self.git.remembering();
                self.load_remembered(&git);
                self.notify_peers(&git);
            }
            let now = Instant::now();
            let due: Vec<String> = self
                .peers
                .iter()
                .filter(|(_, t)| t.next_fetch <= now)
                .map(|(name, _)| name.clone())
                .collect();
            for name in &due {
                self.sync(name);
            }
            if local_change {
                // 用已经拉取的内容重新检查有搁置改动的对端
                // （不需要网络）。
                let waiting: Vec<String> = self
                    .peers
                    .iter()
                    .filter(|(name, t)| t.last_plan.is_some() && !due.contains(name))
                    .map(|(name, _)| name.clone())
                    .collect();
                for name in waiting {
                    self.apply(&name);
                }
            }
        }
    }

    fn handle(&mut self, event: PeerEvent) {
        let now = Instant::now();
        match event {
            // 使用 gitsync 传输时只与配对过的机器同步；ssh 的公布信息任何人都能发。
            PeerEvent::Found(found) if self.remember && found.key_hint.is_none() => {
                debug!("忽略 {}：它使用 ssh 传输", found.peer.name);
            }
            PeerEvent::Found(found) => {
                let name = found.peer.name.clone();
                if let (Some(linked), Some(tag)) =
                    (linked_peer_path(&self.git, &name), &found.folder_tag)
                {
                    if folder_tag(&linked) != *tag {
                        debug!("忽略 {name} 的局域网公布：对应的是同一仓库的另一个副本");
                        return;
                    }
                }
                match self.peers.get_mut(&name) {
                    Some(tracked) => {
                        if !tracked.is_static && tracked.peer.url != found.peer.url {
                            let note = ipv6_note(&found.peer.url);
                            info!("{name} 的地址变为 {}{note}", found.peer.url);
                            tracked.peer = found.peer;
                        }
                        if !tracked.announced {
                            debug!("{name} 开始在局域网中公布自己");
                        }
                        tracked.announced = true;
                        if tracked.gen.as_deref() != Some(found.gen.as_str()) {
                            tracked.gen = Some(found.gen);
                            tracked.next_fetch = now; // 有新内容：立即拉取
                        }
                    }
                    None => {
                        let note = ipv6_note(&found.peer.url);
                        info!("在局域网中发现 {name}（{}）{note}", found.peer.url);
                        self.peers.insert(
                            name,
                            Tracked {
                                peer: found.peer,
                                is_static: false,
                                fallback: None,
                                announced: true,
                                port_probed: false,
                                linked_path: None,
                                gen: Some(found.gen),
                                next_fetch: now,
                                fetch_error: None,
                                last_plan: None,
                                settled: None,
                            },
                        );
                    }
                }
            }
            PeerEvent::Lost(name) => {
                let Some(tracked) = self.peers.get_mut(&name) else {
                    return;
                };
                if tracked.is_static {
                    // 恢复为按定时器轮询。
                    tracked.announced = false;
                    tracked.next_fetch = tracked.next_fetch.min(now + self.poll);
                } else if let Some(fallback) = &tracked.fallback {
                    info!("{name} 已离开局域网，改用 {}", fallback.url);
                    tracked.peer = fallback.clone();
                    tracked.announced = false;
                    tracked.port_probed = false;
                    tracked.next_fetch = now;
                } else {
                    info!("{name} 已离开局域网");
                    if self
                        .peers
                        .remove(&name)
                        .is_some_and(|tracked| tracked.fetch_error.is_some())
                    {
                        self.save_peer_errors();
                    }
                }
            }
        }
    }

    /// 拉取一个对端并应用安全的部分。对端离线时只在离线和恢复时各报告一次；
    /// 等待中的状态（如“两边都改了”）只在开始时报告一次。
    fn sync(&mut self, name: &str) {
        let linked = linked_peer_path(&self.git, name);
        let should_probe = if let Some(tracked) = self.peers.get_mut(name) {
            if tracked.linked_path != linked {
                tracked.linked_path = linked.clone();
                tracked.port_probed = false;
            }
            !tracked.is_static
                && !tracked.announced
                && !tracked.port_probed
                && tracked.peer.url.starts_with("gitsync://")
        } else {
            return;
        };
        if should_probe {
            let current_url = self.peers[name].peer.url.clone();
            match resolve_peer_port(&self.git, name, &current_url, linked.as_deref()) {
                PortResolution::Url(port, url) => {
                    if let Some(tracked) = self.peers.get_mut(name) {
                        tracked.port_probed = true;
                        if url != tracked.peer.url {
                            info!("{name} 当前同步端口为 {port}，使用 {url}");
                            tracked.peer.url = url;
                        }
                    }
                }
                PortResolution::NotRunning(reason) => {
                    if let Some(tracked) = self.peers.get_mut(name) {
                        tracked.next_fetch = Instant::now() + self.poll;
                        let msg = format!("对方未运行（{reason}）");
                        if tracked.fetch_error.as_deref() != Some(msg.as_str()) {
                            warn!("{name}：{msg}（会继续自动重试，不再重复提示）");
                            tracked.fetch_error = Some(msg);
                            self.save_peer_errors();
                        }
                    }
                    return;
                }
                PortResolution::Unavailable => {
                    if let Some(tracked) = self.peers.get_mut(name) {
                        tracked.port_probed = true;
                    }
                }
            }
        }
        let Some(peer) = self.peers.get(name).map(|t| t.peer.clone()) else {
            return;
        };
        let fetched = fetch_peer(&self.git, &peer);
        let tracked = self.peers.get_mut(name).expect("still tracked");
        // 会公布新内容的对端只需要偶尔做一次保底拉取；
        // 失败则按正常定时器重试。
        tracked.next_fetch = Instant::now()
            + if tracked.announced && fetched.is_ok() {
                SAFETY_POLL
            } else {
                self.poll
            };
        match fetched {
            Ok(report) => {
                let recovered = tracked.fetch_error.take().is_some();
                for change in &report.changes {
                    let new = change.new.as_deref().map_or("已删除", short);
                    debug!("已拉取 {} → {new}", change.name);
                }
                if recovered {
                    info!("{name} 已恢复连接");
                    self.save_peer_errors();
                }
            }
            Err(err) => {
                // 公布的局域网地址连不上（例如对端刚离开局域网）：改用记住的地址。
                if tracked.announced {
                    if let Some(fallback) = tracked.fallback.clone() {
                        if fallback.url != tracked.peer.url {
                            info!("{err:#}；改为尝试 {}", fallback.url);
                            tracked.peer = fallback;
                            tracked.announced = false;
                            tracked.port_probed = false;
                            tracked.next_fetch = Instant::now();
                            return;
                        }
                    }
                }
                // 跨网络对端可能换了端口（例如默认端口被 Windows 保留、同一仓库多个副本、或重启了 watch）：
                // 向对方后台服务（7432）重新查询该目录当前监听的端口。
                if !tracked.is_static
                    && !tracked.announced
                    && tracked.peer.url.starts_with("gitsync://")
                {
                    let current_url = tracked.peer.url.clone();
                    match resolve_peer_port(&self.git, name, &current_url, linked.as_deref()) {
                        PortResolution::Url(port, url) if url != current_url => {
                            info!("{err:#}；查询到 {name} 当前同步端口为 {port}，改为尝试 {url}");
                            tracked.peer.url = url;
                            tracked.next_fetch = Instant::now();
                            return;
                        }
                        PortResolution::Url(_, _) => {}
                        PortResolution::NotRunning(reason) => {
                            tracked.port_probed = false;
                            let msg = format!("对方未运行（{reason}）");
                            if tracked.fetch_error.as_deref() != Some(msg.as_str()) {
                                warn!("{name}：{msg}（会继续自动重试，不再重复提示）");
                                tracked.fetch_error = Some(msg);
                                self.save_peer_errors();
                            }
                            return;
                        }
                        PortResolution::Unavailable => {
                            // 已明确关联目录时，下次轮询先重新向 7432 查询，避免误连同仓库其他副本。
                            if linked.is_some() {
                                tracked.port_probed = false;
                            } else if let Some(fallback) = tracked.fallback.clone() {
                                if fallback.url != tracked.peer.url {
                                    tracked.peer = fallback;
                                }
                            }
                        }
                    }
                }
                let reason = format_fetch_error(&err, name);
                if tracked.fetch_error.is_some() {
                    debug!("{err:#}");
                } else {
                    warn!("{err:#}（会继续自动重试，不再重复提示）");
                }
                let changed = tracked.fetch_error.as_deref() != Some(reason.as_str());
                if changed {
                    tracked.fetch_error = Some(reason);
                    self.save_peer_errors();
                }
                return;
            }
        }

        self.apply(name);
    }

    /// 在安全的前提下应用从 `name` 拉取的内容，并记录发生了什么。
    fn apply(&mut self, name: &str) {
        let Some(tracked) = self.peers.get_mut(name) else {
            return;
        };
        // 双方的分支和快照都与上次相同时，结论也相同，不必再检查整个工作区：
        // 本机文件有改动时，快照循环会先保存新的快照。
        let mut refs = None;
        let mut settled = false;
        let report = self.git.git_dir().and_then(|git_dir| {
            let _lock = repo_lock(&git_dir)?;
            let git = &self.git.remembering();
            refs = all_refs(git).ok();
            settled = refs.is_some() && refs == tracked.settled;
            if settled {
                // 仍可能有分支之前因为被另一个工作树占用而没有快进。
                return Ok(SyncReport {
                    branches: fast_forward_branches(git, &self.machine_id, name)?,
                    ..SyncReport::default()
                });
            }
            sync_peer(git, &self.machine_id, name)
        });
        if !settled {
            let done = matches!(&report, Ok(report) if matches!(report.plan, Some(Plan::InSync | Plan::OursNewer)));
            tracked.settled = refs.filter(|_| done);
        }
        match report {
            Ok(report) => {
                if let Some((old, new)) = &report.switched {
                    info!("跟随 {name}，已从 {old} 切换到 {new}");
                }
                if !report.applied_files.is_empty() {
                    let verb = if matches!(report.plan, Some(Plan::Merge { .. })) {
                        "已合并"
                    } else {
                        "已应用"
                    };
                    info!(
                        "{verb}来自 {name} 的改动：{}",
                        report.applied_files.join("、")
                    );
                }
                for (branch, old, new) in &report.branches {
                    info!(
                        "已快进 {branch} {}..{}，来自 {name}",
                        short(old),
                        short(new)
                    );
                }
                let waiting = report.plan.as_ref().filter(|plan| plan.is_waiting());
                let text = waiting.map(|plan| plan.to_string());
                if text.is_some() && text != tracked.last_plan {
                    info!("{name}：{}", text.as_deref().unwrap_or(""));
                }
                tracked.last_plan = text;
                if report.switched.is_some()
                    || !report.applied_files.is_empty()
                    || !report.branches.is_empty()
                {
                    if let Some(presence) = &self.presence {
                        presence.refresh();
                    }
                }
            }
            Err(err) => warn!("应用来自 {name} 的改动失败：{err:#}"),
        }
    }
}

/// 决定如何应用对端内容的全部 ref：分支、各台机器的快照和拉取到的分支。
fn all_refs(git: &Git) -> Result<String> {
    let refs = git.refs()?;
    let refs = refs.under(&["refs/heads/", "refs/gitsync/", "refs/gitsync-peers/"]);
    let lines: Vec<String> = refs.map(|(name, oid)| format!("{oid} {name}")).collect();
    Ok(lines.join("\n"))
}

/// 检查是否已有同一 Git 仓库的另一个 worktree 正在同步或已启用。
/// 同一仓库的多个 worktree 共用 `.git/refs/`，同时同步会互相覆盖快照。
pub fn check_worktree_conflict(git: &Git) -> Result<()> {
    let git_dir = git.git_dir()?.canonicalize()?;
    let common_dir = git.git_common_dir()?.canonicalize()?;
    if let Ok(folders) = Folders::load() {
        for folder in folders.folders.iter().filter(|f| f.enabled) {
            if !Path::new(&folder.path).is_dir() {
                continue;
            }
            let other = Git::new(&folder.path);
            let Ok(other_git_dir) = other.git_dir().and_then(|p| Ok(p.canonicalize()?)) else {
                continue;
            };
            if other_git_dir == git_dir {
                continue;
            }
            if other
                .git_common_dir()
                .and_then(|p| Ok(p.canonicalize()?))
                .ok()
                .as_deref()
                == Some(common_dir.as_path())
            {
                bail!(
                    "与 {} 共用同一个 Git 仓库（git worktree），不能同时同步；请改用独立的 git clone，或先停止 {}",
                    folder.path,
                    folder.path
                );
            }
        }
    }
    if ProcessLock::is_held(&common_dir, "repo-watch").unwrap_or(false)
        && !ProcessLock::is_held(&git_dir, "watch").unwrap_or(false)
    {
        bail!("同一 Git 仓库的另一个工作树（git worktree）正在同步；共用 .git/refs 会互相覆盖快照，请改用独立的 git clone 或先停止另一个工作树");
    }
    Ok(())
}

/// 当前正有 `gitsync watch` 为本仓库运行时返回 true。
pub fn is_running(git: &Git) -> Result<bool> {
    ProcessLock::is_held(&git.git_dir()?, "watch")
}

/// 当前正在运行的 `gitsync watch` 实际监听的 TCP 端口（未运行或未监听时返回 `None`）。
pub fn serving_port(git: &Git) -> Option<u16> {
    let git_dir = git.git_dir().ok()?;
    if !ProcessLock::is_held(&git_dir, "watch").unwrap_or(false) {
        return None;
    }
    fs::read_to_string(serve_port_path(&git_dir))
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|&port| port > 0)
}

fn serve_port_path(git_dir: &Path) -> PathBuf {
    git_dir.join(SERVE_PORT_FILE)
}

/// 本仓库在 `folders.toml` 中与 `machine` 关联的对方目录（如果有）。
fn linked_peer_path(git: &Git, machine: &str) -> Option<String> {
    let ours = folder_path(git).ok()?;
    let folders = Folders::load().ok()?;
    Some(folders.get(&ours)?.link(machine)?.path.clone())
}

enum PortResolution {
    Url(u16, String),
    NotRunning(String),
    Unavailable,
}

/// 向对端后台服务查询本仓库（及关联目录）当前的同步端口，并替换 `url` 中的端口号。
fn resolve_peer_port(
    git: &Git,
    machine: &str,
    url: &str,
    target_path: Option<&str>,
) -> PortResolution {
    let Some(repo) = repo_id(git).ok().flatten() else {
        return PortResolution::Unavailable;
    };
    match control::query_port(machine, &repo, target_path) {
        PortQuery::Port(port) => match replace_gitsync_port(url, port) {
            Some(resolved) => PortResolution::Url(port, resolved),
            None => PortResolution::Unavailable,
        },
        PortQuery::NotRunning(reason) => PortResolution::NotRunning(reason),
        PortQuery::Unavailable => PortResolution::Unavailable,
    }
}

fn replace_gitsync_port(url: &str, port: u16) -> Option<String> {
    let addr = gitsync_address(url).ok()?;
    let (host, _) = addr.rsplit_once(':')?;
    Some(format!("gitsync://{host}:{port}"))
}

/// 为本仓库运行的 `gitsync watch` 记录的各对端拉取错误。
/// `watch` 未运行时返回空表，避免显示过期的连接错误。
pub fn peer_errors(git: &Git) -> BTreeMap<String, String> {
    let Ok(git_dir) = git.git_dir() else {
        return BTreeMap::new();
    };
    if !ProcessLock::is_held(&git_dir, "watch").unwrap_or(false) {
        return BTreeMap::new();
    }
    read_peer_errors(&git_dir)
}

fn peer_errors_path(git_dir: &Path) -> PathBuf {
    git_dir.join(PEER_ERRORS_FILE)
}

fn read_peer_errors(git_dir: &Path) -> BTreeMap<String, String> {
    let Ok(text) = fs::read_to_string(peer_errors_path(git_dir)) else {
        return BTreeMap::new();
    };
    toml::from_str(&text).unwrap_or_default()
}

/// 把 `fetch_peer` 的错误整理成适合在状态中展示的一行中文说明：
/// 连接类错误以“连不上（...）：...”开头，其他以“拉取失败：...”开头，
/// 使 `ui::brief` 分别提取出“连不上”和“拉取失败”。
fn format_fetch_error(err: &anyhow::Error, name: &str) -> String {
    let raw = err
        .chain()
        .nth(1)
        .map(ToString::to_string)
        .unwrap_or_else(|| err.to_string());
    let reason = raw.strip_prefix("`git fetch` 失败：").unwrap_or(&raw).trim();
    let prefix = format!("连不上 {name}（");
    if let Some(pos) = reason.find(&prefix) {
        format!("连不上（{}", &reason[pos + prefix.len()..])
    } else if reason.starts_with("连不上") {
        reason.to_string()
    } else {
        format!("拉取失败：{reason}")
    }
}

/// 为本仓库运行的 `gitsync watch` 的进程 id（如果有）。
pub fn running_pid(git: &Git) -> Result<Option<u32>> {
    ProcessLock::holder(&git.git_dir()?, "watch")
}

/// 供人阅读的路径：去掉 canonicalize 在 Windows 上添加的 `\\?\` 前缀。
fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(12)]
}

/// 某个文件事件是否应触发快照。工作区中的任何事件都会触发。在 `.git/` 内，
/// 只有用户自己的分支变动才触发（提交、检出或重置会改变 `HEAD` 或 `refs/heads/`），
/// 使对端能立即得知提交；gitsync 自己在其中的写入（对象、它的 ref、它的私有索引）
/// 不能触发，否则会无限循环。
fn is_relevant(path: &Path, git_dir: &Path) -> bool {
    match path.strip_prefix(git_dir) {
        Err(_) => true,
        Ok(inside) => {
            inside == Path::new("HEAD")
                || inside == Path::new("packed-refs")
                || inside.starts_with(Path::new("refs").join("heads"))
        }
    }
}

/// 改动的是否都是被忽略的文件，例如构建产物：它们不会同步，不需要检查整个工作区。
/// 不能确定时返回 false。
fn only_ignored(git: &Git, workdir: &Path, git_dir: &Path, paths: &HashSet<&Path>) -> bool {
    let inside = |path: &&Path| {
        let path = path.strip_prefix(workdir).ok()?.to_str()?;
        // `./`：以冒号开头的文件名对 git 有特殊含义。
        (!path.is_empty()).then(|| format!("./{}", path.replace('\\', "/")))
    };
    if paths.iter().any(|path| path.starts_with(git_dir)) {
        return false;
    }
    let Some(paths) = paths.iter().map(inside).collect::<Option<Vec<_>>>() else {
        return false;
    };
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    git.all_ignored(&paths).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::{format_fetch_error, is_relevant, replace_gitsync_port};
    use crate::ui::brief;
    use anyhow::{anyhow, Context};
    use std::path::Path;

    #[test]
    fn replaces_gitsync_port_for_ipv4_ipv6_and_hostnames() {
        assert_eq!(
            replace_gitsync_port("gitsync://100.65.74.29:29992", 20093).as_deref(),
            Some("gitsync://100.65.74.29:20093")
        );
        assert_eq!(
            replace_gitsync_port("gitsync://[fd7a:115c:a1e0::1]:29992", 20093).as_deref(),
            Some("gitsync://[fd7a:115c:a1e0::1]:20093")
        );
        assert_eq!(
            replace_gitsync_port("gitsync://peer.ts.net:29992", 20093).as_deref(),
            Some("gitsync://peer.ts.net:20093")
        );
        assert_eq!(replace_gitsync_port("ssh://user@host/repo", 20093), None);
    }

    #[test]
    fn reacts_to_files_and_branch_moves_only() {
        let git = Path::new("/r/.git");
        assert!(is_relevant(Path::new("/r/src/main.rs"), git));
        assert!(is_relevant(Path::new("/r/.git/HEAD"), git));
        assert!(is_relevant(Path::new("/r/.git/refs/heads/main"), git));
        assert!(is_relevant(Path::new("/r/.git/refs/heads/main.lock"), git));
        assert!(is_relevant(Path::new("/r/.git/packed-refs"), git));
        assert!(!is_relevant(Path::new("/r/.git/objects/ab/cdef"), git));
        assert!(!is_relevant(
            Path::new("/r/.git/refs/gitsync/laptop/wip"),
            git
        ));
        assert!(!is_relevant(
            Path::new("/r/.git/refs/gitsync-peers/w/heads/main"),
            git
        ));
        assert!(!is_relevant(Path::new("/r/.git/gitsync-index.1.0"), git));
        assert!(!is_relevant(Path::new("/r/.git/index"), git));
        assert!(!is_relevant(Path::new("/r/.git/logs/HEAD"), git));
    }

    #[test]
    fn formats_fetch_errors_for_status_display() {
        let unreachable = Err::<(), _>(anyhow!(
            "`git fetch` 失败：连不上 desktop（100.100.191.79:28322）：连接超时，请检查对方的 gitsync 和防火墙"
        ))
        .context("从 \"desktop\"（gitsync://100.100.191.79:28322）拉取失败")
        .unwrap_err();
        let text = format_fetch_error(&unreachable, "desktop");
        assert_eq!(
            text,
            "连不上（100.100.191.79:28322）：连接超时，请检查对方的 gitsync 和防火墙"
        );
        assert_eq!(brief(&text), "连不上");

        let mismatch = Err::<(), _>(anyhow!(
            "`git fetch` 失败：desktop 的密钥与配对时不同，请重新配对（gitsync pair）"
        ))
        .context("从 \"desktop\"（gitsync://100.100.191.79:28322）拉取失败")
        .unwrap_err();
        let text = format_fetch_error(&mismatch, "desktop");
        assert_eq!(
            text,
            "拉取失败：desktop 的密钥与配对时不同，请重新配对（gitsync pair）"
        );
        assert_eq!(brief(&text), "拉取失败");
    }
}
