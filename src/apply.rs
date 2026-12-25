//! 把从对端拉取到的内容应用到本机：快照应用到工作区，分支则做快进。
//! 见 DESIGN.md §6。
//!
//! 原则：绝不破坏尚未同步的本地改动。如果从上次两台机器同步一致（即“基准”）
//! 以来本机工作区没有变化，就原样应用对端快照。如果两边都改了：改的是不同行
//! 就合并；改了相同的行则什么都不动，等用户用 `gitsync resolve` 处理。
//!
//! 如果对端切换了分支而本机没有任何改动，本机会跟随：检出同名分支
//! （没有则创建）。对端改写提交（amend、rebase）后，只要本机的提交它都有过，
//! 本机的分支也会跟过去。
//!
//! “状态”（state）就是快照记录的内容：当前检出的分支、HEAD 指向的提交，以及
//! 工作区的 tree。每个对端的基准状态保存在 `refs/gitsync-state/<peer>/base`
//! （对端永远不会拉取这个命名空间）。
//!
//! 应用或合并对端的改动之后，新快照会把对端快照作为额外的父提交。这样快照图
//! 就记录了每台机器已经吸收了谁的改动，git 也能从中找到合并所需的共同基准。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use tracing::warn;

use crate::config::Config;
use crate::fetch::peer_heads;
use crate::git::{Git, IgnoredBy, Recorded};
use crate::snapshot::{commit_tree, snapshot_known, wip_ref, working_tree, TempIndex, DETACHED};
use crate::ui::Tone;

/// 记录与 `peer` 上一次同步一致时状态的 ref。
pub fn base_ref(peer: &str) -> String {
    format!("refs/gitsync-state/{peer}/base")
}

/// 快照（或工作区）所包含的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// 当前检出的分支；HEAD 游离时为 `None`。
    pub branch: Option<String>,
    /// HEAD 指向的提交；还没有任何提交时为 `None`。
    pub head: Option<String>,
    /// 工作区内容，以 tree 对象 id 表示。
    pub tree: String,
}

/// 应该如何处理对端的最新快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// 还没有从该对端拉取到任何内容。
    NoSnapshot,
    /// 本机的分支、HEAD 和工作区已经与对端快照一致。
    InSync,
    /// 对端有更新的改动，而本机没有变化：采用对端的。
    Apply {
        /// 对端的快照提交。
        snapshot: String,
        /// 最终所在的分支：本机当前分支（对端 HEAD 更新时会一并前移），
        /// 或者对端切换后、本机要跟随的那个分支。
        branch: String,
        from: State,
        to: State,
    },
    /// 上次同步后两边都改了，但改的位置不同：`to` 是两者合并的结果，
    /// 将替换本机状态。
    Merge {
        /// 对端的快照提交。
        snapshot: String,
        /// 本机当前分支（对端 HEAD 更新时会一并前移）。
        branch: String,
        from: State,
        to: State,
    },
    /// 本机改了而对端没改：无需处理，由对端来拉取。
    OursNewer,
    /// 两边改了相同的行（或一边删除了另一边修改过的文件）。
    /// 在 `gitsync resolve` 处理之前不会应用任何内容。`files` 是冲突的路径。
    Conflict { files: Vec<String> },
    /// 对端在另一个分支上，而且无法确认跟随是安全的（或已关闭跟随）；
    /// 只保存它的快照。
    OtherBranch { ours: String, theirs: String },
    /// 两边的提交谁也不领先（例如一边改写了提交），或其中一边还没有提交。
    /// 需要用户处理；`same_files` 表示两边的文件是相同的。
    NotFastForward { same_files: bool },
    /// 当前无法应用（附带给用户看的原因）。
    Blocked(String),
}

impl Plan {
    /// 显示时的颜色。
    pub fn tone(&self) -> Tone {
        match self {
            Plan::InSync => Tone::Good,
            Plan::Apply { .. } | Plan::Merge { .. } | Plan::OursNewer => Tone::Busy,
            Plan::OtherBranch { .. } | Plan::NotFastForward { .. } | Plan::Blocked(_) => Tone::Warn,
            Plan::Conflict { .. } => Tone::Bad,
            Plan::NoSnapshot => Tone::Off,
        }
    }

    /// 对端的改动被搁置、需要等待情况变化的那些状态。
    pub fn is_waiting(&self) -> bool {
        matches!(
            self,
            Plan::Conflict { .. }
                | Plan::OtherBranch { .. }
                | Plan::NotFastForward { .. }
                | Plan::Blocked(_)
        )
    }
}

impl std::fmt::Display for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Plan::NoSnapshot => write!(f, "未同步"),
            Plan::InSync => write!(f, "已同步"),
            Plan::Apply {
                branch, from, to, ..
            } if from.branch != to.branch => {
                write!(f, "即将跟随切换到 {branch}")
            }
            Plan::Apply { .. } => write!(f, "对方有新改动，即将应用"),
            Plan::OursNewer => write!(f, "本机有新改动，等待对方拉取"),
            Plan::Merge { .. } => write!(f, "双方都有改动，即将合并"),
            Plan::Conflict { files } => {
                const SHOWN: usize = 5;
                let mut list = files[..files.len().min(SHOWN)].join("、");
                if files.len() > SHOWN {
                    list.push_str(&format!(" 等 {} 个文件", files.len()));
                }
                write!(f, "冲突：{list}（gitsync resolve）")
            }
            Plan::OtherBranch { ours, theirs } => {
                write!(f, "分支不同：对方 {theirs}，本机 {ours}，请切到同一分支")
            }
            Plan::NotFastForward { same_files: true } => {
                write!(f, "两边的提交不一致，文件相同，请手动处理")
            }
            Plan::NotFastForward { same_files: false } => {
                write!(f, "两边的提交不一致，请手动处理")
            }
            Plan::Blocked(reason) => write!(f, "等待：{reason}"),
        }
    }
}

/// [`sync_peer`] 做了什么。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncReport {
    /// 对端快照的处理决定（无法得出时为 `None`）。
    pub plan: Option<Plan>,
    /// 为跟随对端而进行的分支切换：(旧分支, 新分支)。
    pub switched: Option<(String, String)>,
    /// 工作区中变化的文件，格式同 `git diff --name-status` 的行。
    pub applied_files: Vec<String>,
    /// 被快进的分支，包括因应用快照而前移的当前分支：
    /// (分支, 旧提交, 新提交)。
    pub branches: Vec<(String, String, String)>,
}

/// 两边改了相同的行时以哪一边为准（`gitsync resolve`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Mine,
    Theirs,
}

/// 决定如何处理从 `peer` 拉取到的最新快照。不改变任何东西
/// （可能会写入 git 对象，但绝不改动 ref 或文件）。
pub fn plan(git: &Git, machine_id: &str, peer: &str) -> Result<Plan> {
    make_plan(git, machine_id, peer, None)
}

fn make_plan(git: &Git, machine_id: &str, peer: &str, favor: Option<Side>) -> Result<Plan> {
    let Some(snap) = git.rev(&wip_ref(peer))? else {
        return Ok(Plan::NoSnapshot);
    };
    let theirs = read_state(git, &snap)?;

    let head = git.rev("HEAD")?;
    let mine = State {
        branch: git.branch()?,
        head: head.clone(),
        tree: working_tree(git, machine_id)?,
    };
    if mine == theirs {
        return Ok(Plan::InSync);
    }

    // 谁已经吸收了谁的改动？快照图可以回答，无需依赖时钟。
    // 按这个顺序检查，两种判断都成立时以本地改动为准。
    let ours = match git.rev(&wip_ref(machine_id))? {
        Some(commit) => Some((read_state(git, &commit)?, commit)),
        None => None,
    };
    if let Some((_, ours)) = &ours {
        if git.is_ancestor(&snap, ours)? {
            // 本机已经包含对端的最新改动。
            return ours_newer(git, &mine, Some(ours), &theirs, &snap);
        }
    }
    let peer_has_mine = match &ours {
        // （仅当自该快照以来本机没有任何改动时才成立。）
        Some((state, commit)) => *state == mine && git.is_ancestor(commit, &snap)?,
        None => false,
    };

    let recorded = git.rev(&base_ref(peer))?;
    // 两台机器是否曾经同步一致过。如果没有，就谈不上谁“切换”了分支：
    // 它们只是一开始就在不同分支上，若双方都去跟随，就会无休止地互换分支。
    let met_before = peer_has_mine || recorded.is_some();
    let both_changed = !peer_has_mine && {
        // 退回到双方最后一次共有的状态。没有记录时，把当前 HEAD 的
        // 干净检出视为共同起点。
        let base = match recorded {
            Some(commit) => read_state(git, &commit)?,
            None => match &head {
                Some(head) => State {
                    branch: mine.branch.clone(),
                    head: Some(head.clone()),
                    tree: git.run(&["rev-parse", &format!("{head}^{{tree}}")])?,
                },
                None => return Ok(Plan::Blocked("本仓库还没有提交".into())),
            },
        };
        if mine != base && theirs == base {
            let ours = ours.as_ref().map(|(_, commit)| commit.as_str());
            return ours_newer(git, &mine, ours, &theirs, &snap);
        }
        mine != base
    };

    // 检查采用对端的改动是否安全。
    let Some(branch) = mine.branch.clone() else {
        return Ok(Plan::Blocked("HEAD 处于游离状态".into()));
    };
    if theirs.branch != mine.branch {
        // 只有对端确实切换了分支，并且本机的所有内容对端都已知晓时，才跟随。
        return match &theirs.branch {
            Some(target) if met_before && !both_changed && Config::load(git)?.follow_branch => {
                plan_switch(git, snap, target.clone(), mine, theirs)
            }
            _ => Ok(Plan::OtherBranch {
                ours: branch,
                theirs: theirs.branch.unwrap_or_else(|| DETACHED.to_string()),
            }),
        };
    }
    let (Some(our_head), Some(their_head)) = (&mine.head, &theirs.head) else {
        return Ok(not_fast_forward(&mine, &theirs));
    };
    // 结果所基于的提交：两个 HEAD 中较新的那个，或者改写之后的那个。
    let new_head = if our_head == their_head || git.is_ancestor(our_head, their_head)? {
        their_head.clone()
    } else if both_changed && git.is_ancestor(their_head, our_head)? {
        our_head.clone()
    } else {
        let ours = ours.as_ref().map(|(_, commit)| commit.as_str());
        match rewritten_by(git, &mine, ours, &theirs, &snap)? {
            Some(Side::Theirs) => their_head.clone(),
            Some(Side::Mine) if both_changed => our_head.clone(),
            _ => return Ok(not_fast_forward(&mine, &theirs)),
        }
    };

    let to = if both_changed {
        // 把本机状态表示为接入快照图的提交：最新快照若仍是当前状态就直接用，
        // 否则在它之上创建一个临时提交。
        let ours_commit = match &ours {
            Some((state, commit)) if *state == mine => commit.clone(),
            _ => {
                let parents: Vec<&str> = ours
                    .iter()
                    .map(|(_, commit)| commit.as_str())
                    .chain(head.as_deref())
                    .collect();
                commit_tree(
                    git,
                    machine_id,
                    &mine.tree,
                    &parents,
                    "gitsync working tree",
                )?
            }
        };
        match merge(git, peer, &ours_commit, &snap, favor)? {
            Merged::Clean(tree) => State {
                branch: Some(branch.clone()),
                head: Some(new_head),
                tree,
            },
            Merged::Conflict(files) => return Ok(Plan::Conflict { files }),
        }
    } else {
        theirs.clone()
    };

    if let Some(reason) = blocked_reason(git, &mine, &to)? {
        return Ok(Plan::Blocked(reason));
    }
    // 如果合并结果恰好等于对端状态（对端已通过第三台机器包含了本机的改动），
    // 就等同于直接采用对端的。
    Ok(if both_changed && to != theirs {
        Plan::Merge {
            snapshot: snap,
            branch,
            from: mine,
            to,
        }
    } else {
        Plan::Apply {
            snapshot: snap,
            branch,
            from: mine,
            to,
        }
    })
}

/// 本机有对方没有的改动，而对方自上次同步后没有改动：等对方来拉取。但两边的提交分叉、
/// 又不是本机改写造成的时候，对方不会采用，等下去没有结果。
///
/// `ours` 和 `snap` 是本机和对方的最新快照。
fn ours_newer(
    git: &Git,
    mine: &State,
    ours: Option<&str>,
    theirs: &State,
    snap: &str,
) -> Result<Plan> {
    if let (Some(our_head), Some(their_head)) = (&mine.head, &theirs.head) {
        let same_branch = mine.branch == theirs.branch;
        if same_branch
            && our_head != their_head
            && !git.is_ancestor(their_head, our_head)?
            && rewritten_by(git, mine, ours, theirs, snap)? != Some(Side::Mine)
        {
            return Ok(not_fast_forward(mine, theirs));
        }
    }
    Ok(Plan::OursNewer)
}

/// 两边在同一分支上、提交却分叉时，是谁改写了提交（amend、rebase，或 reset 之后重新提交）。
///
/// 一台机器如果曾经停在另一台现在的提交上，就是它自己离开了那里，另一台没有它没见过的
/// 提交，可以放心跟随。两边都符合或都不符合（各自有新提交）时无法判断，返回 `None`。
/// 只是退回到较早的提交（reset）也返回 `None`：从结果看不出是有意撤销，还是没有跟上。
fn rewritten_by(
    git: &Git,
    mine: &State,
    ours: Option<&str>,
    theirs: &State,
    snap: &str,
) -> Result<Option<Side>> {
    let (Some(branch), Some(our_head), Some(their_head)) = (&mine.branch, &mine.head, &theirs.head)
    else {
        return Ok(None);
    };
    if git.is_ancestor(our_head, their_head)? || git.is_ancestor(their_head, our_head)? {
        return Ok(None);
    }
    let heads = [our_head.as_str(), their_head.as_str()];
    let they_left = was_at(git, snap, branch, our_head, &heads)?;
    let we_left = match ours {
        Some(ours) => was_at(git, ours, branch, their_head, &heads)?,
        None => false,
    };
    Ok(match (they_left, we_left) {
        (true, false) => Some(Side::Theirs),
        (false, true) => Some(Side::Mine),
        _ => None,
    })
}

/// `snapshot` 所在的机器是否曾在 `branch` 上停在提交 `head`，根据它自己的历次快照
/// （第一父提交）判断。`known` 是不必查找的普通提交，它们的历史中没有快照。
fn was_at(git: &Git, snapshot: &str, branch: &str, head: &str, known: &[&str]) -> Result<bool> {
    let grep = format!("--grep=gitsync-head: {head}");
    let mut args = vec!["log", "--first-parent", "--fixed-strings", &grep];
    args.extend([
        "--format=%(trailers:key=gitsync-head,valueonly,separator=)\
         %x00%(trailers:key=gitsync-branch,valueonly,separator=)",
        snapshot,
        "--not",
    ]);
    args.extend(known);
    let found = git.fact(&format!("was at {snapshot} {head}"), || git.run(&args))?;
    let at = format!("{head}\0{branch}");
    Ok(found.lines().any(|line| line.trim() == at))
}

fn not_fast_forward(mine: &State, theirs: &State) -> Plan {
    Plan::NotFastForward {
        same_files: mine.tree == theirs.tree,
    }
}

/// 在本仓库的各个工作树中检出的分支（完整的 ref 名称）。
fn checked_out(git: &Git) -> Result<HashSet<String>> {
    let worktrees = git.run(&["worktree", "list", "--porcelain"])?;
    let branches = worktrees.lines().filter_map(|l| l.strip_prefix("branch "));
    Ok(branches.map(str::to_string).collect())
}

/// 生成从本机当前分支跟随对端切换到 `target` 的计划。如果本机已有
/// `target` 分支，它不能含有对端没有的提交。
fn plan_switch(git: &Git, snap: String, target: String, from: State, to: State) -> Result<Plan> {
    let Some(their_head) = &to.head else {
        return Ok(not_fast_forward(&from, &to));
    };
    let refname = format!("refs/heads/{target}");
    if git.try_run(&["check-ref-format", &refname])?.is_none() {
        return Ok(Plan::Blocked(format!(
            "对方所在分支的名称无效（{target:?}）"
        )));
    }
    if let Some(ours) = git.rev(&refname)? {
        if !git.is_ancestor(&ours, their_head)? {
            return Ok(Plan::Blocked(format!(
                "对方已切换到 {target}，但本机的 {target} 有对方没有的提交"
            )));
        }
    }
    // git 只允许一个分支在一个 worktree 中检出（而当前 worktree 不在该分支上）。
    if checked_out(git)?.contains(&refname) {
        return Ok(Plan::Blocked(format!(
            "对方已切换到 {target}，但该分支已在本机的另一个工作树中检出"
        )));
    }
    if let Some(reason) = blocked_reason(git, &from, &to)? {
        return Ok(Plan::Blocked(reason));
    }
    Ok(Plan::Apply {
        snapshot: snap,
        branch: target,
        from,
        to,
    })
}

/// 处理与 `peer` 的冲突：重新合并，两边改了相同行的地方采用 `side` 的版本
/// （一边删除、另一边修改的文件则整个采用该版本），然后像普通合并一样应用。
/// 无论选哪边，只有单边做出的改动都会保留。
pub fn resolve(git: &Git, machine_id: &str, peer: &str, side: Side) -> Result<SyncReport> {
    let git = &git.remembering();
    finish_reset(git)?;
    let current = plan(git, machine_id, peer)?;
    if !matches!(current, Plan::Conflict { .. }) {
        bail!("与 {peer} 没有需要解决的冲突（{current}）");
    }
    let resolved = make_plan(git, machine_id, peer, Some(side))?;
    // （如果本机没有改动别的内容，采用对端版本就等同于直接应用对端快照。）
    if !matches!(resolved, Plan::Merge { .. } | Plan::Apply { .. }) {
        bail!("现在无法解决与 {peer} 的冲突：{resolved}");
    }
    execute(git, machine_id, peer, resolved)
}

enum Merged {
    Clean(String),
    Conflict(Vec<String>),
}

/// 用 `git merge-tree` 对两个快照提交做三方合并。基准是它们在快照图中的
/// 共同祖先；如果与 `peer` 上次同步一致的状态更新，则用后者（双方各自独立达到
/// 的相同状态，例如做了同样的修改，在快照图中没有关联）。
fn merge(git: &Git, peer: &str, ours: &str, theirs: &str, favor: Option<Side>) -> Result<Merged> {
    // 在子目录中运行时，merge-tree 输出的路径相对于那个子目录。
    let git = &git.top()?;
    let mut args = vec![
        "merge-tree",
        "--write-tree",
        "-z",
        "--name-only",
        "--no-messages",
    ];
    let base_arg;
    if let Some(base) = recorded_base(git, peer, ours, theirs)? {
        base_arg = format!("--merge-base={base}");
        args.push(&base_arg);
    }
    match favor {
        Some(Side::Mine) => args.extend(["-X", "ours"]),
        Some(Side::Theirs) => args.extend(["-X", "theirs"]),
        None => {}
    }
    args.extend([ours, theirs]);
    let (clean, out) = git.run_ok_or_1(&args).map_err(|err| {
        // `-X` 是 git 2.43 新增的，更早的版本会输出一大段用法说明。
        match format!("{err:#}").contains("unknown switch") {
            true => anyhow!("解决冲突需要 git 2.43 或更新，请先升级 git"),
            false => err,
        }
    })?;
    // 输出格式：先是 tree，然后是冲突的路径，以 NUL 分隔。
    let mut fields = out.split('\0');
    let tree = fields.next().unwrap_or_default().trim().to_string();
    if clean {
        return Ok(Merged::Clean(tree));
    }
    let mut files: Vec<String> = fields
        .take_while(|field| !field.is_empty())
        .map(String::from)
        .collect();
    files.dedup();
    // 一边是文件、另一边是同名目录时，git 给文件临时改名：换回原来的名字。
    let renamed: Vec<String> = files
        .iter()
        .filter(|path| original_name(path, &[ours, theirs]).is_some())
        .cloned()
        .collect();
    for path in &mut files {
        if let Some(original) = original_name(path, &[ours, theirs]) {
            *path = original.to_string();
        }
    }
    files.dedup();
    Ok(match favor {
        None => Merged::Conflict(files),
        // `-X` 无法解决的情况（一边删除而另一边修改的文件、文件与目录冲突）：
        // 采用所选一边的版本。
        Some(side) => {
            let winner = if side == Side::Mine { ours } else { theirs };
            files.extend(renamed); // 临时名字在两边都不存在，因此会被删除
            Merged::Clean(take_versions(git, &tree, &files, winner)?)
        }
    })
}

/// `git merge-tree` 临时改名为 `<路径>~<提交>`（重名时再加 `_<数字>`）的文件原来的路径。
fn original_name<'a>(path: &'a str, commits: &[&str]) -> Option<&'a str> {
    commits.iter().find_map(|commit| {
        let label = format!("~{}", commit.replace('/', "_"));
        let (original, rest) = path.rsplit_once(&label)?;
        let number = rest.strip_prefix('_').unwrap_or(rest);
        let plain = number.chars().all(|c| c.is_ascii_digit());
        (plain && !original.is_empty()).then_some(original)
    })
}

/// 与 `peer` 的已记录基准；仅当 `ours` 和 `theirs` 在快照图中的所有共同祖先
/// 也都是它的祖先时才返回。
fn recorded_base(git: &Git, peer: &str, ours: &str, theirs: &str) -> Result<Option<String>> {
    let Some(base) = git.rev(&base_ref(peer))? else {
        return Ok(None);
    };
    if let Some(found) = git.try_run(&["merge-base", "--all", ours, theirs])? {
        for ancestor in found.lines() {
            if !git.is_ancestor(ancestor, &base)? {
                return Ok(None);
            }
        }
    }
    Ok(Some(base))
}

/// 将 `tree` 中的每个 `paths` 替换为提交 `source` 中的版本
/// （`source` 中不存在则删除）。
fn take_versions(git: &Git, tree: &str, paths: &[String], source: &str) -> Result<String> {
    let git = &git.top()?;
    let temp_index = TempIndex::new(&git.git_dir()?);
    let env = [
        ("GIT_INDEX_FILE", temp_index.path_str()?),
        ("GIT_LITERAL_PATHSPECS", "1"),
    ];
    git.run_env(&["read-tree", tree], &env)?;
    for path in paths {
        git.run_env(
            &[
                "rm",
                "--cached",
                "-r",
                "-f",
                "-q",
                "--ignore-unmatch",
                "--",
                path,
            ],
            &env,
        )?;
        let entries = git.run_env(&["ls-tree", "-r", "-z", source, "--", path], &env)?;
        for entry in entries.split('\0').filter(|e| !e.is_empty()) {
            // "<mode> <type> <oid>\t<path>"
            let Some((info, name)) = entry.split_once('\t') else {
                continue;
            };
            let info: Vec<&str> = info.split(' ').collect();
            let [mode, _, oid] = info[..] else {
                continue;
            };
            git.run_env(
                &[
                    "update-index",
                    "--add",
                    "--replace",
                    "--cacheinfo",
                    mode,
                    oid,
                    name,
                ],
                &env,
            )?;
        }
    }
    git.run_env(&["write-tree"], &env)
}

/// 让本仓库与从 `peer` 拉取到的内容保持一致：若 [`plan`] 允许则应用其快照，
/// 然后快进分支。应用前后都会给本机状态做快照，因此不会有内容只存在于磁盘上。
pub fn sync_peer(git: &Git, machine_id: &str, peer: &str) -> Result<SyncReport> {
    let git = &git.remembering();
    finish_reset(git)?;
    let plan = plan(git, machine_id, peer)?;
    execute(git, machine_id, peer, plan)
}

/// 执行先前生成的 [`plan`]。如果生成计划之后文件又有变化，应用会失败，
/// 并且不会覆盖任何内容。
pub fn execute(git: &Git, machine_id: &str, peer: &str, plan: Plan) -> Result<SyncReport> {
    let git = &git.remembering();
    let mut report = SyncReport::default();
    match &plan {
        Plan::InSync => {
            // 把它记为新的共同状态。
            let snap = git.rev(&wip_ref(peer))?.context("对方的快照不见了")?;
            if git.rev(&base_ref(peer))?.as_deref() != Some(snap.as_str()) {
                git.set_own_ref(&base_ref(peer), &snap, None)?;
            }
        }
        Plan::Apply {
            snapshot: snap,
            branch,
            from,
            to,
        }
        | Plan::Merge {
            snapshot: snap,
            branch,
            from,
            to,
        } => {
            let verb = if matches!(plan, Plan::Merge { .. }) {
                "merge"
            } else {
                "apply"
            };
            // 为即将被替换的内容留一份安全副本。不必再扫描一遍：接下来只有当磁盘上的文件
            // 仍与 `from` 一致时才会覆盖它们。
            check_unmoved(git, from)?;
            snapshot_known(git, machine_id, &[], &from.tree)?;
            let changes = differences(git, &from.tree, &to.tree)?.into_iter();
            report.applied_files = changes
                .map(|(kind, path)| format!("{kind} {path}"))
                .collect();
            apply_state(git, from, to, &format!("gitsync: {verb} {peer}"))?;
            if from.branch != to.branch {
                let old = from.branch.clone().unwrap_or_default();
                report.switched = Some((old, branch.clone()));
            } else if let (Some(old), Some(new)) = (&from.head, &to.head) {
                if old != new {
                    report
                        .branches
                        .push((branch.clone(), old.clone(), new.clone()));
                }
            }
            git.set_own_ref(&base_ref(peer), snap, None)?;
            // 记录对端的改动现已包含在本机中。
            snapshot_known(git, machine_id, &[snap.as_str()], &to.tree)?;
        }
        _ => {}
    }
    report.plan = Some(plan);
    report
        .branches
        .extend(fast_forward_branches(git, machine_id, peer)?);
    Ok(report)
}

/// 当本机分支严格落后时，将其快进到对端的位置。
/// 当前检出的分支只有在没有任何未提交内容时才会移动（工作区随之更新）；
/// 否则按快照规则处理。
pub(crate) fn fast_forward_branches(
    git: &Git,
    machine_id: &str,
    peer: &str,
) -> Result<Vec<(String, String, String)>> {
    // 绝大多数时候没有不同的分支，不必再查询别的。
    let differing: Vec<_> = peer_heads(git, peer)?
        .into_iter()
        .filter_map(|head| Some((head.name, head.ours?, head.theirs)))
        .filter(|(_, ours, theirs)| ours != theirs)
        .collect();
    if differing.is_empty() {
        return Ok(Vec::new());
    }
    let current = git.branch()?;
    let checked_out = checked_out(git)?;
    let mut moved = Vec::new();
    for (name, ours, theirs) in &differing {
        let (name, theirs) = (name.as_str(), theirs.as_str());
        if !git.is_ancestor(ours, theirs)? {
            continue;
        }
        if current.as_deref() == Some(name) {
            if !is_clean(git, machine_id, ours)? {
                continue;
            }
            let tree = |c: &str| git.run(&["rev-parse", &format!("{c}^{{tree}}")]);
            let from = State {
                branch: current.clone(),
                head: Some(ours.clone()),
                tree: tree(ours)?,
            };
            let to = State {
                branch: current.clone(),
                head: Some(theirs.to_string()),
                tree: tree(theirs)?,
            };
            if blocked_reason(git, &from, &to)?.is_some() {
                continue;
            }
            apply_state(
                git,
                &from,
                &to,
                &format!("gitsync: fast-forward from {peer}"),
            )?;
        } else if checked_out.contains(&format!("refs/heads/{name}")) {
            // 移动另一个工作树正在使用的分支，会让那里的文件显示成撤销了对方的提交。
            continue;
        } else {
            git.run(&[
                "update-ref",
                "-m",
                &format!("gitsync: fast-forward from {peer}"),
                &format!("refs/heads/{name}"),
                theirs,
                ours,
            ])?;
        }
        moved.push((name.to_string(), ours.clone(), theirs.to_string()));
    }
    Ok(moved)
}

/// 把工作区从 `from` 变为 `to`（只改动有差异的文件）。随后，如果 `to` 基于更新的
/// 提交，则前移 HEAD 所在分支；如果 `to` 在另一个分支上，则检出那个分支。
///
/// 即使用户同时在编辑也是安全的：先用 `from.tree` 的私有索引与磁盘文件核对，
/// 凡是内容已不一致的文件，或挡在路径上的未跟踪文件，git 都会拒绝覆盖。
/// 用户只在本机忽略、又与对方不同的文件（见 [`own_versions`]）保持原样。
fn apply_state(git: &Git, from: &State, to: &State, reason: &str) -> Result<()> {
    git.forget();
    check_unmoved(git, from)?;
    let switch_to = match &to.branch {
        Some(branch) if to.branch != from.branch => Some(format!("refs/heads/{branch}")),
        _ => None,
    };
    if let (Some(refname), Some(new)) = (&switch_to, &to.head) {
        // 先创建或快进分支：这一步若失败，还没有动过任何文件。
        // 使用“比较并交换”（空值表示该 ref 必须尚不存在）；计划可能已略微过时，
        // 所以这里再检查一次。
        let old = git.rev(refname)?;
        if let Some(old) = &old {
            if !git.is_ancestor(old, new)? {
                bail!("应用时 {refname} 发生了变化");
            }
        }
        if old.as_ref() != Some(new) {
            let old = old.as_deref().unwrap_or("");
            git.run(&["update-ref", "-m", reason, refname, new, old])?;
        }
    }

    let top = git.top()?;
    let git_dir = git.git_dir()?;
    let temp_index = TempIndex::new(&git_dir);
    let env = [("GIT_INDEX_FILE", temp_index.path_str()?)];
    top.run_env(&["read-tree", &from.tree], &env)?;
    let own = own_versions(&top, from, to, &env)?;
    remove_from_index(&top, &own, &env)?;
    let old = without(&top, &from.tree, &own)?;
    let new = without(&top, &to.tree, &own)?;

    // 对方开始忽略的文件会从快照中消失，但它在对方的磁盘上还在，因此本机也要留下。
    let rules = changed_paths(&top, &old, &new, "AMD")?;
    let deleted = match rules.iter().any(|path| path.ends_with(".gitignore")) {
        true => changed_paths(&top, &old, &new, "D")?,
        false => Vec::new(),
    };
    let ignored_before = ignored(&top, &deleted, IgnoredBy::Repository)?;

    change_files(&top, &old, &new, &env)?;

    let finish = || -> Result<()> {
        let now_ignored = ignored(&top, &deleted, IgnoredBy::Repository)?;
        let keep: Vec<String> = now_ignored.difference(&ignored_before).cloned().collect();
        write_files(&top, &old, &keep)?;
        move_head(git, from, to, switch_to.as_deref(), reason)
    };
    if let Err(err) = finish() {
        // 例如用户恰好在此时提交。文件必须退回，否则会被当成用户撤销了自己的提交。
        let refresh = ["update-index", "-q", "--refresh", "--ignore-submodules"];
        let back = top
            .run_env(&refresh, &env)
            .and_then(|_| change_files(&top, &new, &old, &env));
        return Err(match back {
            Ok(_) => err.context("应用没有完成，文件已退回"),
            Err(back) => err.context(format!("应用没有完成，文件也没能退回（{back:#}）")),
        });
    }
    finish_reset(git)
}

/// 用户在此期间提交或切换了分支时返回错误。
fn check_unmoved(git: &Git, from: &State) -> Result<()> {
    if git.branch()? != from.branch || git.rev("HEAD")? != from.head {
        bail!("应用时分支发生了变化");
    }
    Ok(())
}

/// 应用时保持原样的文件：被本机的规则（全局忽略文件或 `.git/info/exclude`）忽略，内容又与
/// 对方不同。两边各用各的，既不覆盖，也不会因为它们让整个仓库停止同步。
///
/// `env` 指向内容为 `from.tree` 的私有索引。其他文件如果与它不一致，说明用户正在编辑，
/// 这时返回错误。
fn own_versions(top: &Git, from: &State, to: &State, env: &[(&str, &str)]) -> Result<Vec<String>> {
    let refresh = ["update-index", "-q", "--refresh", "--ignore-submodules"];
    top.run_env(&refresh, env)?;
    let args = ["diff-files", "-z", "--name-only", "--ignore-submodules=all"];
    let changed = top.run_env(&args, env)?;
    let changed: Vec<String> = changed
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(String::from)
        .collect();
    let local = ignored(top, &changed, IgnoredBy::ThisMachine)?;
    let exists = |path: &str| fs::symlink_metadata(top.workdir().join(path)).is_ok();
    if let Some(path) = changed
        .iter()
        .find(|path| !local.contains(*path) || !exists(path))
    {
        bail!("应用时文件发生了变化（{path}），稍后重试");
    }
    for path in &changed {
        // 已提交的文件不受忽略规则影响：本机的内容会被当成对它的修改。
        if is_committed(top, from, path)? {
            bail!("应用时文件发生了变化（{path}），稍后重试");
        }
        if is_committed(top, to, path)? {
            bail!(in_the_way(path));
        }
    }
    let mut own = changed;
    for file in ignored_in_the_way(top, from, to)? {
        if !file.keep {
            bail!(in_the_way(&file.path));
        }
        own.push(file.path);
    }
    Ok(own)
}

/// 从 `env` 指向的索引中删除 `paths`。
fn remove_from_index(top: &Git, paths: &[String], env: &[(&str, &str)]) -> Result<()> {
    for some in paths.chunks(CHUNK) {
        let mut args = vec!["update-index", "--force-remove", "--"];
        args.extend(some.iter().map(String::as_str));
        top.run_env(&args, env)?;
    }
    Ok(())
}

/// 去掉 `paths` 之后的 `tree`。
fn without(top: &Git, tree: &str, paths: &[String]) -> Result<String> {
    if paths.is_empty() {
        return Ok(tree.to_string());
    }
    let temp_index = TempIndex::new(&top.git_dir()?);
    let env = [("GIT_INDEX_FILE", temp_index.path_str()?)];
    top.run_env(&["read-tree", tree], &env)?;
    remove_from_index(top, paths, &env)?;
    top.run_env(&["write-tree"], &env)
}

/// 把工作区和 `env` 指向的索引从 `old` 变为 `new`，只改动有差异的文件。
fn change_files(top: &Git, old: &str, new: &str, env: &[(&str, &str)]) -> Result<()> {
    let mut env = env.to_vec();
    if lacks_lfs_content(top, old, new)? {
        // 否则 git 会先删除旧文件，再因为下载不到新内容而失败。
        env.push(("GIT_LFS_SKIP_SMUDGE", "1"));
        warn!("部分 Git LFS 文件的内容不在本机，只写入了指针；对方推送后请运行 git lfs pull");
    }
    let args = ["read-tree", "-m", "-u", "--no-recurse-submodules", old, new];
    let Err(err) = top.run_env(&args, &env) else {
        return Ok(());
    };
    // 中途失败（磁盘已满、过滤器出错）时，正在替换的文件可能已被删除。必须放回去，
    // 否则会被当成用户删除了它，对方的文件也跟着被删除。
    let mut lost = changed_paths(top, old, new, "MT")?;
    lost.retain(|path| fs::symlink_metadata(top.workdir().join(path)).is_err());
    Err(match write_files(top, old, &lost) {
        Ok(()) => err,
        Err(back) => err.context(format!("有文件没能恢复（{back:#}）：{}", lost.join("、"))),
    })
}

/// 按 `tree` 中的内容写出 `paths`；已经存在的文件保持不变。
fn write_files(top: &Git, tree: &str, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let temp_index = TempIndex::new(&top.git_dir()?);
    let env = [("GIT_INDEX_FILE", temp_index.path_str()?)];
    top.run_env(&["read-tree", tree], &env)?;
    for some in paths.chunks(CHUNK) {
        let mut args = vec!["checkout-index", "-q", "--"];
        args.extend(some.iter().map(String::as_str));
        top.run_env(&args, &env)?;
    }
    Ok(())
}

/// 从 `old` 变为 `new` 需要写出的 Git LFS 文件中，有没有内容不在本机的。git 只传输指针，
/// 内容在对方执行 `git push` 之后才能从 LFS 服务器下载。
fn lacks_lfs_content(top: &Git, old: &str, new: &str) -> Result<bool> {
    let filters = ["config", "--get-regexp", r"^filter\.lfs\.(smudge|process)$"];
    if top.try_run(&filters)?.is_none() {
        return Ok(false); // 没有安装 LFS：指针就是普通文件
    }
    let common = top.run(&["rev-parse", "--git-common-dir"])?;
    let objects = top.workdir().join(common).join("lfs").join("objects");
    let literal = [("GIT_LITERAL_PATHSPECS", "1")];
    for some in changed_paths(top, old, new, "AMT")?.chunks(CHUNK) {
        let mut args = vec!["grep", "-h", "-o", "-I", "-E", "--no-color"];
        args.extend(["-e", "^oid sha256:[0-9a-f]{64}", new, "--"]);
        args.extend(some.iter().map(String::as_str));
        let found = top.try_run_env(&args, &literal)?.unwrap_or_default();
        for line in found.lines() {
            let Some((_, oid)) = line.split_once("sha256:") else {
                continue;
            };
            if !objects.join(&oid[..2]).join(&oid[2..4]).join(oid).exists() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// 工作区已变为 `to` 之后，让 HEAD 也指向它。
fn move_head(
    git: &Git,
    from: &State,
    to: &State,
    switch_to: Option<&str>,
    reason: &str,
) -> Result<()> {
    if switch_to.is_none() && to.head == from.head {
        return Ok(());
    }
    let (Some(new), Some(old)) = (&to.head, &from.head) else {
        bail!("不能移动没有提交的分支");
    };
    git.forget();
    check_unmoved(git, from)?;
    // 先记下来：如果接下来没能更新暂存区就中断了，下次由 finish_reset 完成。
    let pending = git.git_dir()?.join(PENDING_RESET);
    fs::write(&pending, new).context("写入 .git 失败")?;
    let moved = match switch_to {
        Some(refname) => git.run(&["symbolic-ref", "-m", reason, "HEAD", refname]),
        // 通过 HEAD 更新，使分支和 HEAD 的 reflog 都有记录；使用“比较并交换”，
        // 确保期间产生的提交不会丢失。
        None => git.run(&["update-ref", "-m", reason, "HEAD", new, old]),
    };
    if moved.is_err() {
        let _ = fs::remove_file(&pending);
    }
    moved.map(|_| ())
}

/// HEAD 已经移动、暂存区还没有跟上时存在，内容是新的 HEAD。
const PENDING_RESET: &str = "gitsync-reset";

/// 让暂存区指向新的 HEAD，文件保持不变；没有待完成的则什么也不做。会重试：文件变化时
/// 编辑器会运行 `git status`，短暂锁住索引；如果就此放弃，所有差异都会显示成已暂存。
fn finish_reset(git: &Git) -> Result<()> {
    const TRIES: u32 = 10;
    let pending = git.git_dir()?.join(PENDING_RESET);
    let Ok(head) = fs::read_to_string(&pending) else {
        return Ok(());
    };
    // 不相等说明用户之后又提交或切换过，暂存区由用户自己的操作决定。
    if git.rev("HEAD")?.as_deref() == Some(head.as_str()) {
        for _ in 1..TRIES {
            if git.run(&["reset", "-q"]).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if git.try_run(&["diff", "--cached", "--quiet"])?.is_none() {
            git.run(&["reset", "-q"])?;
        }
    }
    fs::remove_file(&pending).context("写入 .git 失败")
}

/// 如果暂时不能修改工作区，返回原因。
fn blocked_reason(git: &Git, from: &State, to: &State) -> Result<Option<String>> {
    let git_dir = git.git_dir()?;
    let busy = [
        ("index.lock", "另一个 git 命令正在运行"),
        ("MERGE_HEAD", "正在进行合并（merge）"),
        ("rebase-merge", "正在进行变基（rebase）"),
        ("rebase-apply", "正在进行变基（rebase）或 am"),
        ("CHERRY_PICK_HEAD", "正在进行 cherry-pick"),
        ("REVERT_HEAD", "正在进行 revert"),
        ("BISECT_LOG", "正在进行 bisect"),
    ];
    for (file, reason) in busy {
        if git_dir.join(file).exists() {
            return Ok(Some(reason.to_string()));
        }
    }
    // 上次应用没来得及更新暂存区，看起来就像用户暂存了改动。
    let pending = fs::read_to_string(git_dir.join(PENDING_RESET)).ok();
    if pending.is_some() && pending == git.rev("HEAD")? {
        return Ok(Some("上次同步还没有收尾，会自动完成".to_string()));
    }
    if git.try_run(&["diff", "--cached", "--quiet"])?.is_none() {
        return Ok(Some("本机有已暂存的改动".to_string()));
    }
    let hidden = ignored_in_the_way(&git.top()?, from, to)?;
    let blocking = hidden.into_iter().find(|file| !file.keep);
    Ok(blocking.map(|file| in_the_way(&file.path)))
}

fn in_the_way(file: &str) -> String {
    format!("对方新增了 {file}，会覆盖本机被忽略的同名文件：请移走本机的文件，或让对方也忽略它")
}

/// 对方新增、而本机磁盘上已有的一个被忽略的文件。
struct Hidden {
    path: String,
    /// 只被本机的规则忽略：两边可以各用各的（见 [`own_versions`]）。
    keep: bool,
}

/// 从 `from` 变为 `to` 会覆盖的、本机被忽略的文件。git 会直接覆盖它们，而它们从来没有
/// 进过快照，覆盖后就找不回来。内容相同的不算。`top` 是仓库的顶层目录。
fn ignored_in_the_way(top: &Git, from: &State, to: &State) -> Result<Vec<Hidden>> {
    // 磁盘上已有同名文件，或上级目录的位置是一个文件：磁盘上的路径，以及 `to` 中的路径。
    let mut taken = HashMap::new();
    for path in changed_paths(top, &from.tree, &to.tree, "A")? {
        for (n, place) in Path::new(&path).ancestors().enumerate() {
            let Ok(meta) = fs::symlink_metadata(top.workdir().join(place)) else {
                continue;
            };
            if n == 0 || !meta.is_dir() {
                let place = place.to_string_lossy().replace('\\', "/");
                taken.insert(name_on_disk(top.workdir(), &place), place);
            }
            break;
        }
    }
    if taken.is_empty() {
        return Ok(Vec::new());
    }
    let temp_index = TempIndex::new(&top.git_dir()?);
    let env = [
        ("GIT_INDEX_FILE", temp_index.path_str()?),
        ("GIT_LITERAL_PATHSPECS", "1"),
    ];
    top.run_env(&["read-tree", &from.tree], &env)?;
    let mut hidden = Vec::new();
    let on_disk: Vec<&str> = taken.keys().map(String::as_str).collect();
    for some in on_disk.chunks(CHUNK) {
        let mut args = vec!["ls-files", "-z", "--others", "--ignored"];
        args.extend(["--exclude-standard", "--"]);
        args.extend(some);
        let found = top.run_env(&args, &env)?;
        for file in found.split('\0').filter(|file| !file.is_empty()) {
            let theirs = taken.get(file).map_or(file, String::as_str);
            if !same_content(top, file, &to.tree, theirs)? {
                hidden.push((file.to_string(), theirs == file));
            }
        }
    }
    let paths: Vec<String> = hidden.iter().map(|(path, _)| path.clone()).collect();
    let local = ignored(top, &paths, IgnoredBy::ThisMachine)?;
    let mut result = Vec::new();
    for (path, same_name) in hidden {
        // 在 `to` 中的同一位置也得是文件，并且没有提交，才能各用各的。
        let keep = same_name
            && local.contains(&path)
            && entry(top, &to.tree, &path)?.is_some_and(|(mode, _)| mode != "040000")
            && !is_committed(top, to, &path)?;
        result.push(Hidden { path, keep });
    }
    Ok(result)
}

/// `state` 的 HEAD 中是否有 `path`。
fn is_committed(top: &Git, state: &State, path: &str) -> Result<bool> {
    match &state.head {
        Some(head) => Ok(entry(top, head, path)?.is_some()),
        None => Ok(false),
    }
}

/// 磁盘上的 `file` 是否与 `tree` 中的 `path` 相同。
fn same_content(top: &Git, file: &str, tree: &str, path: &str) -> Result<bool> {
    let Some((mode, oid)) = entry(top, tree, path)? else {
        return Ok(false);
    };
    let place = top.workdir().join(file);
    let is_link = fs::symlink_metadata(&place).is_ok_and(|meta| meta.is_symlink());
    // `hash-object` 会跟随符号链接，因此链接与内容相同的文件要分开判断。
    if is_link || mode == "120000" {
        let target = fs::read_link(&place).ok();
        let target = target.map(|target| target.to_string_lossy().into_owned());
        return Ok(mode == "120000" && target == Some(top.run(&["cat-file", "blob", &oid])?));
    }
    Ok(top.run(&["hash-object", "--", file]).ok() == Some(oid))
}

/// `tree` 中 `path` 的类型和 oid。
fn entry(top: &Git, tree: &str, path: &str) -> Result<Option<(String, String)>> {
    let literal = [("GIT_LITERAL_PATHSPECS", "1")];
    let found = top.run_env(&["ls-tree", "-z", tree, "--", path], &literal)?;
    // "<类型> <种类> <oid>\t<路径>"
    let info = found.split('\t').next().unwrap_or_default();
    let info: Vec<&str> = info.split(' ').collect();
    Ok(match info[..] {
        [mode, _, oid] => Some((mode.to_string(), oid.to_string())),
        _ => None,
    })
}

/// `path` 在磁盘上的实际写法。macOS 和 Windows 不区分大小写，磁盘上的 `Secret.env` 也会以
/// `secret.env` 找到并被覆盖，而 git 查找文件时区分大小写。
fn name_on_disk(top: &Path, path: &str) -> String {
    let mut dir = top.to_path_buf();
    let mut names = Vec::new();
    for name in path.split('/') {
        let listed: Vec<String> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        let found = match listed.iter().any(|other| other == name) {
            true => None,
            false => {
                let lower = name.to_lowercase();
                listed.into_iter().find(|o| o.to_lowercase() == lower)
            }
        };
        let found = found.unwrap_or_else(|| name.to_string());
        dir.push(&found);
        names.push(found);
    }
    names.join("/")
}

/// 一条 git 命令中最多写多少个路径（Windows 的命令行长度有限）。
const CHUNK: usize = 100;

/// 两个 tree 之间变化类型在 `kinds` 中的路径。
fn changed_paths(git: &Git, from: &str, to: &str, kinds: &str) -> Result<Vec<String>> {
    let found = differences(git, from, to)?.into_iter();
    Ok(found
        .filter(|(kind, _)| kinds.contains(kind.as_str()))
        .map(|(_, path)| path)
        .collect())
}

/// `paths` 中按磁盘上现在的规则、被 `by` 处的规则忽略的。
fn ignored(top: &Git, paths: &[String], by: IgnoredBy) -> Result<HashSet<String>> {
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    let found = top.ignored(&paths)?.into_iter();
    Ok(found
        .filter(|(_, source)| *source == by)
        .map(|(path, _)| path)
        .collect())
}

/// 没有任何暂存内容且工作区与提交 `head` 一致时返回 true。
fn is_clean(git: &Git, machine_id: &str, head: &str) -> Result<bool> {
    let head_tree = git.run(&["rev-parse", &format!("{head}^{{tree}}")])?;
    Ok(working_tree(git, machine_id)? == head_tree
        && git.try_run(&["diff", "--cached", "--quiet"])?.is_some())
}

fn read_state(git: &Git, snapshot: &str) -> Result<State> {
    let Recorded { tree, head, branch } = git.recorded(snapshot)?;
    Ok(State {
        branch: (branch != DETACHED && !branch.is_empty()).then_some(branch),
        head: (head != "none" && !head.is_empty()).then_some(head),
        tree,
    })
}

/// 两个 tree 之间的差异：每个文件的变化类型（`A`、`M`、`D`、`T`）和路径。
fn differences(git: &Git, from: &str, to: &str) -> Result<Vec<(String, String)>> {
    let args = ["diff-tree", "-r", "-z", "--no-renames", "--name-status"];
    let out = git.fact(&format!("diff {from} {to}"), || {
        git.run(&[&args[..], &[from, to]].concat())
    })?;
    let mut fields = out.split('\0');
    let mut found = Vec::new();
    while let (Some(kind), Some(path)) = (fields.next(), fields.next()) {
        found.push((kind.to_string(), path.to_string()));
    }
    Ok(found)
}
