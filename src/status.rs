//! `gitsync status`：本机保存了什么，以及它对其他机器了解多少。

use std::fmt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

use crate::apply::{plan, Plan};
use crate::config::Config;
use crate::daemon;
use crate::fetch::{fetched_peer_names, peer_heads, peer_heads_prefix, remembered_peers};
use crate::folders::{folder_path, Folder, Folders};
use crate::git::Git;
use crate::service::Service;
use crate::snapshot::{has_unsaved_changes, wip_ref};
use crate::text::age_text;
use crate::trust::TrustList;
use crate::ui::{self, bold, commands, dim, label, state, yellow, Tone};
use crate::update;
use crate::watch;

#[derive(Debug, Clone)]
pub struct Status {
    pub machine_id: String,
    pub config_path: PathBuf,
    pub config_found: bool,
    pub config: Config,
    /// 当前检出的分支；HEAD 游离时为 `None`。
    pub branch: Option<String>,
    /// 当前提交；仓库没有提交时为 `None`。
    pub head: Option<String>,
    /// 本机的最新快照。
    pub snapshot: Option<SnapshotInfo>,
    /// 自最新快照以来，工作区、HEAD 或检出的分支有变化。
    pub unsaved_changes: bool,
    /// 本仓库中找到的其他机器的快照，按机器 id 索引。
    pub other_snapshots: Vec<(String, SnapshotInfo)>,
    /// 对端：先是已配置的，然后是以前在局域网中发现的。
    pub peers: Vec<PeerStatus>,
    /// 本目录在同步列表中的条目。
    pub folder: Option<Folder>,
    /// 已配对的机器。
    trusted: TrustList,
    /// `gitsync watch` 是否在运行、是服务还是手动启动。
    pub watcher: (Tone, &'static str),
}

#[derive(Debug, Clone)]
pub struct PeerStatus {
    pub name: String,
    /// 取自配置；在局域网中发现的对端为 `None`
    /// （只有 `gitsync watch` 收到其公布时才知道地址）。
    pub url: Option<String>,
    /// 已拉取的分支；从未拉取过则为空。
    pub branches: Vec<PeerBranch>,
    /// 将如何处理对端的快照。
    pub plan: Plan,
    /// 最近一次拉取失败的原因（仅 `gitsync watch` 运行中时有效）。
    pub fetch_error: Option<String>,
    /// 是否已与本机配对（在 gitsync 传输的信任列表中）。
    pub paired: bool,
}

/// 从对端拉取的分支，与本机同名分支的比较结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerBranch {
    pub name: String,
    pub commit: String,
    pub relation: Relation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// 与本机分支是同一个提交。
    Same,
    /// 对端有这么多本机没有的提交（本机可以快进）。
    PeerAhead(usize),
    /// 本机有这么多对端没有的提交（对端会来拉取）。
    PeerBehind(usize),
    /// 双方都有对方没有的提交。
    Diverged { ours: usize, theirs: usize },
    /// 本机没有这个名字的分支。
    OnlyOnPeer,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub commit: String,
    /// 创建快照时所在的分支（其 `gitsync-branch` trailer）。
    pub branch: String,
    /// 创建时间，以文字表示（如 "5 minutes ago"）。
    pub age: String,
}

impl Status {
    /// 收集状态。`config` 是实际生效的配置（文件加命令行参数覆盖）；
    /// `machine_id` 已经解析完毕。
    pub fn collect(git: &Git, machine_id: &str, config: Config) -> Result<Self> {
        Self::read(git, machine_id, config, true)
    }

    /// 只收集 `gitsync list` 显示的内容：不读取快照的时间和分支，也不比较各个分支。
    pub fn brief(git: &Git, machine_id: &str, config: Config) -> Result<Self> {
        Self::read(git, machine_id, config, false)
    }

    fn read(git: &Git, machine_id: &str, config: Config, full: bool) -> Result<Self> {
        let git = &git.remembering();
        let config_path = Config::path(git)?;
        let head = git.rev("HEAD")?;
        let snapshot = match git.rev(&wip_ref(machine_id))? {
            Some(commit) if full => Some(snapshot_info(git, &commit)?),
            _ => None,
        };

        let mut other_snapshots = Vec::new();
        for (refname, _) in git.refs()?.under(&["refs/gitsync/"]) {
            let Some(machine) = refname
                .strip_prefix("refs/gitsync/")
                .and_then(|rest| rest.strip_suffix("/wip"))
            else {
                continue;
            };
            if machine != machine_id {
                let info = match full {
                    true => snapshot_info(git, refname)?,
                    false => SnapshotInfo::default(),
                };
                other_snapshots.push((machine.to_string(), info));
            }
        }

        let mut names: Vec<(String, Option<String>)> = config
            .peers
            .iter()
            .map(|peer| (peer.name.clone(), Some(peer.url.clone())))
            .collect();
        for peer in remembered_peers(git, machine_id)? {
            if !names.iter().any(|(n, _)| *n == peer.name) {
                names.push((peer.name, Some(peer.url)));
            }
        }
        let peer_errors = watch::peer_errors(git);
        for name in fetched_peer_names(git)? {
            if name != machine_id && !names.iter().any(|(n, _)| *n == name) {
                names.push((name, None));
            }
        }
        for name in peer_errors.keys() {
            if name != machine_id && !names.iter().any(|(n, _)| n == name) {
                names.push((name.clone(), None));
            }
        }
        let trusted = TrustList::load()?;
        let peers = names
            .into_iter()
            .map(|(name, url)| {
                Ok(PeerStatus {
                    paired: trusted.key_for(&name).is_some(),
                    branches: match full {
                        true => peer_branches(git, &name)?,
                        false => Vec::new(),
                    },
                    plan: plan(git, machine_id, &name)?,
                    fetch_error: peer_errors.get(&name).cloned(),
                    name,
                    url,
                })
            })
            .collect::<Result<_>>()?;

        Ok(Self {
            peers,
            trusted,
            folder: Folders::load()?.get(&folder_path(git)?).cloned(),
            watcher: watcher(git),
            machine_id: machine_id.to_string(),
            config_found: config_path.exists(),
            config_path,
            config,
            branch: git.branch()?,
            head,
            snapshot,
            unsaved_changes: full && has_unsaved_changes(git, machine_id)?,
            other_snapshots,
        })
    }
}

/// 本仓库的同步是否在运行，以及由什么运行。
fn watcher(git: &Git) -> (Tone, &'static str) {
    let running = watch::is_running(git).unwrap_or(false);
    let enabled = folder_path(git).is_ok_and(|path| {
        Folders::load().is_ok_and(|folders| folders.get(&path).is_some_and(|f| f.enabled))
    });
    let daemon = daemon::is_running().unwrap_or(false);
    match (running, enabled, daemon) {
        (true, true, true) => (Tone::Good, "运行中"),
        (false, ..) => stopped_watcher_with(
            enabled,
            daemon,
            folder_path(git).is_ok_and(|path| daemon::needs_permission(&path)),
        ),
        // 只在这时检查旧版服务：要运行系统工具。
        (true, ..)
            if Service::legacy(git)
                .and_then(|s| s.state())
                .is_ok_and(|s| s.running) =>
        {
            (Tone::Warn, "旧版服务运行中（gitsync start . 可更新）")
        }
        (true, ..) => (Tone::Good, "运行中（终端）"),
    }
}

/// `gitsync watch` 未运行时的本机同步状态。
pub(crate) fn stopped_watcher(path: &str, enabled: bool) -> (Tone, &'static str) {
    let daemon = daemon::is_running().unwrap_or(false);
    let needs_permission = enabled && daemon && daemon::needs_permission(path);
    stopped_watcher_with(enabled, daemon, needs_permission)
}

fn stopped_watcher_with(
    enabled: bool,
    daemon: bool,
    needs_permission: bool,
) -> (Tone, &'static str) {
    match (enabled, daemon) {
        (true, true) if needs_permission => (Tone::Bad, permission_text()),
        (true, true) => (Tone::Busy, "启动中（未恢复请看日志）"),
        (true, false) => (Tone::Bad, "服务未运行（gitsync start .）"),
        (false, _) => (Tone::Off, "已停止（gitsync start .）"),
    }
}

fn permission_text() -> &'static str {
    match cfg!(target_os = "macos") {
        true => "等待授权（在 macOS 弹窗中点“允许”，或在系统设置的“文件与文件夹”中打开）",
        false => "没有权限（后台服务不能读取这个目录）",
    }
}

fn snapshot_info(git: &Git, rev: &str) -> Result<SnapshotInfo> {
    let out = git.run(&[
        "log",
        "-1",
        "--format=%H%x00%ct%x00%(trailers:key=gitsync-branch,valueonly)",
        rev,
    ])?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let mut fields = out.split('\0');
    let mut next = || fields.next().unwrap_or("").trim().to_string();
    Ok(SnapshotInfo {
        commit: next(),
        age: age_text(now.saturating_sub(next().parse().unwrap_or(now))),
        branch: next(),
    })
}

fn peer_branches(git: &Git, peer: &str) -> Result<Vec<PeerBranch>> {
    let prefix = peer_heads_prefix(peer);
    let mut branches = Vec::new();
    for head in peer_heads(git, peer)? {
        let relation = match &head.ours {
            None => Relation::OnlyOnPeer,
            Some(ours) if *ours == head.theirs => Relation::Same,
            Some(_) => {
                // "<ours> <theirs>"：仅本机有的提交数、仅对端有的提交数。
                let name = &head.name;
                let range = format!("refs/heads/{name}...{prefix}{name}");
                let counts = git.run(&["rev-list", "--left-right", "--count", &range])?;
                let mut counts = counts
                    .split_whitespace()
                    .map(|n| n.parse::<usize>().unwrap_or(0));
                match (counts.next().unwrap_or(0), counts.next().unwrap_or(0)) {
                    (0, 0) => Relation::Same,
                    (0, theirs) => Relation::PeerAhead(theirs),
                    (ours, 0) => Relation::PeerBehind(ours),
                    (ours, theirs) => Relation::Diverged { ours, theirs },
                }
            }
        };
        branches.push(PeerBranch {
            name: head.name,
            commit: head.theirs,
            relation,
        });
    }
    Ok(branches)
}

impl fmt::Display for Relation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Relation::Same => write!(f, "与本机相同"),
            Relation::PeerAhead(n) => write!(f, "比本机多 {n} 个提交"),
            Relation::PeerBehind(n) => write!(f, "比本机少 {n} 个提交"),
            Relation::Diverged { ours, theirs } => {
                write!(f, "已分叉：本机多 {ours} 个提交，对方多 {theirs} 个")
            }
            Relation::OnlyOnPeer => write!(f, "仅对方有"),
        }
    }
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(12)]
}

/// 其他机器中的一台，用于显示。
pub struct Machine<'a> {
    pub name: &'a str,
    pub tone: Tone,
    state: String,
    /// 对方快照的时间。
    age: Option<&'a str>,
    /// 与本目录关联的目录。
    pub path: Option<&'a str>,
    /// 已知的 IP；已配对但只能在局域网中找到时没有。
    ip: Option<&'a str>,
}

impl Machine<'_> {
    pub fn text(&self) -> &str {
        &self.state
    }
}

impl Status {
    pub fn machines(&self) -> Vec<Machine<'_>> {
        let path = |name: &str| {
            let link = self.folder.as_ref().and_then(|f| f.link(name));
            link.map(|link| link.path.as_str())
        };
        let ip = |name: &str| {
            let mut paired = self.trusted.peers.iter();
            paired.find(|p| p.machine == name)?.host.as_deref()
        };
        let mut machines: Vec<Machine> = Vec::new();
        for peer in &self.peers {
            let snapshot = self.other_snapshots.iter().find(|(m, _)| *m == peer.name);
            let gitsync = peer.url.as_deref();
            let gitsync = gitsync.is_some_and(|url| url.starts_with("gitsync:"));
            let (tone, state) = if gitsync && !peer.paired {
                (Tone::Warn, "未配对（gitsync pair）".to_string())
            } else if matches!(peer.plan, Plan::Conflict { .. }) {
                (peer.plan.tone(), peer.plan.to_string())
            } else if let Some(err) = &peer.fetch_error {
                let state = match peer.plan {
                    Plan::OursNewer => format!("{err}；本机有新改动"),
                    _ => err.clone(),
                };
                (Tone::Warn, state)
            } else {
                (peer.plan.tone(), peer.plan.to_string())
            };
            machines.push(Machine {
                name: &peer.name,
                tone,
                state,
                age: snapshot.map(|(_, snap)| snap.age.as_str()),
                path: path(&peer.name),
                ip: ip(&peer.name),
            });
        }
        // 不在配置中的机器：只有拉取过的快照，或只有关联。
        for (name, snap) in &self.other_snapshots {
            if !machines.iter().any(|m| m.name == name) {
                machines.push(Machine {
                    name,
                    tone: Tone::Off,
                    state: "已收到快照".to_string(),
                    age: Some(&snap.age),
                    path: path(name),
                    ip: ip(name),
                });
            }
        }
        for link in self.folder.iter().flat_map(|f| &f.links) {
            if !machines.iter().any(|m| m.name == link.machine) {
                machines.push(Machine {
                    name: &link.machine,
                    tone: Tone::Off,
                    state: "未同步（已关联；对方的同步还没有运行，或连不上）".to_string(),
                    age: None,
                    path: Some(&link.path),
                    ip: ip(&link.machine),
                });
            }
        }
        for peer in &self.trusted.peers {
            if peer.machine != self.machine_id && !machines.iter().any(|m| m.name == peer.machine) {
                machines.push(Machine {
                    name: &peer.machine,
                    tone: Tone::Off,
                    state: "未同步".to_string(),
                    age: None,
                    path: None,
                    ip: peer.host.as_deref(),
                });
            }
        }
        machines
    }

    /// 本机和其他机器：名字、IP、是否关联。
    fn table(&self) -> String {
        let folder = self.folder.as_ref().map_or("", |f| f.path.as_str());
        let mut rows = vec![vec![
            ui::own_name(&self.machine_id),
            ui::own_ip(),
            String::new(),
            state(self.watcher.0, ui::brief(self.watcher.1)),
            folder.to_string(),
        ]];
        for machine in self.machines() {
            let paired = self.trusted.key_for(machine.name).is_some();
            let linked = match (machine.path, paired) {
                (Some(_), _) => state(Tone::Good, "已关联"),
                (None, true) => state(Tone::Off, "未关联"),
                (None, false) => state(Tone::Off, "未配对"),
            };
            let ip = match machine.ip {
                Some(ip) => ip.to_string(),
                None if paired => dim("仅局域网"),
                None => dim("未知"),
            };
            let age = machine.age.map(|age| dim(&format!("  {age}")));
            let brief = state(machine.tone, ui::brief(&machine.state));
            rows.push(vec![
                bold(machine.name),
                ip,
                linked,
                format!("{brief}{}", age.unwrap_or_default()),
                machine.path.unwrap_or("").to_string(),
            ]);
        }
        ui::table(&["机器", "IP", "关联", "状态", "目录"], rows)
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = |text| label(text, 6);
        if let Some(folder) = self.folder.as_ref().filter(|folder| folder.id > 0) {
            writeln!(f, "{}{}", label("编号"), folder.id)?;
        }
        writeln!(
            f,
            "{}{}",
            label("同步"),
            state(self.watcher.0, self.watcher.1)
        )?;
        let branch = bold(self.branch.as_deref().unwrap_or("（游离 HEAD）"));
        let head = match &self.head {
            Some(head) => dim(&format!("（{}）", short(head))),
            None => yellow("（还没有提交）"),
        };
        writeln!(f, "{}{branch}{head}", label("分支"))?;
        let snapshot = match &self.snapshot {
            None => dim("暂无"),
            Some(snap) if self.unsaved_changes => format!("{}，{}", snap.age, yellow("有新改动")),
            Some(snap) => snap.age.clone(),
        };
        writeln!(f, "{}{snapshot}", label("快照"))?;
        if let Some(Ok(log)) = self.folder.as_ref().map(|f| daemon::log_path(&f.path)) {
            writeln!(f, "{}{}", label("日志"), dim(&log.display().to_string()))?;
        }
        let missing = if self.config_found {
            ""
        } else {
            "（未创建）"
        };
        let config = format!("{}{missing}", self.config_path.display());
        writeln!(f, "{}{}", label("配置"), dim(&config))?;

        writeln!(f, "\n{}", self.table())?;
        if self.trusted.peers.is_empty() {
            writeln!(f, "{}", commands("还没有配对其他机器（gitsync pair）"))?;
        }
        // 表格中只有结论：在下面写出完整的说明，以及与本机不同的分支。
        for machine in self.machines() {
            let mut details = Vec::new();
            if ui::brief(&machine.state) != machine.state {
                details.push(state(machine.tone, &machine.state));
            }
            let peer = self.peers.iter().find(|peer| peer.name == machine.name);
            for branch in peer.iter().flat_map(|peer| &peer.branches) {
                if branch.relation != Relation::Same {
                    let relation = dim(&branch.relation.to_string());
                    details.push(format!("{}  {relation}", branch.name));
                }
            }
            if !details.is_empty() {
                writeln!(f, "{}\n  {}", bold(machine.name), details.join("\n  "))?;
            }
        }
        if let Some(latest) = update::available() {
            let text = commands(&format!("有新版本 {latest}（gitsync update）"));
            writeln!(f, "\n{} {text}", yellow("!"))?;
        }
        Ok(())
    }
}
