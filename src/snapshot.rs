//! 把未提交的改动保存为 `refs/gitsync/<machine>/wip` 上的隐藏快照提交，
//! 不触碰用户的暂存区和文件。见 DESIGN.md §2。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{bail, Context, Result};

use crate::git::{Git, IgnoredBy};

/// 没有分支（HEAD 游离）时，快照的 `gitsync-branch` trailer 取值。
pub(crate) const DETACHED: &str = "(detached)";

/// 一次 [`snapshot`] 调用的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 创建了新的快照提交（附其 id）。
    Created(String),
    /// 自上一个快照以来没有变化。
    Unchanged,
}

/// 保存本机最新快照的 ref。
pub fn wip_ref(machine_id: &str) -> String {
    format!("refs/gitsync/{machine_id}/wip")
}

/// 把当前工作区（修改、删除和新增的未忽略文件）保存为快照提交，
/// 除非与上一个快照完全相同。
pub fn snapshot(git: &Git, machine_id: &str) -> Result<Outcome> {
    snapshot_including(git, machine_id, &[])
}

/// 与 [`snapshot`] 相同，并记录工作区现已包含对端快照 `merged`
/// （已采用、已合并，或看过后被否决）：它们成为额外的父提交，使对端能知道
/// 自己的改动已在本机中。即使文件没有变化也会创建快照，
/// 除非上一个快照已经包含全部 `merged`。
pub fn snapshot_including(git: &Git, machine_id: &str, merged: &[&str]) -> Result<Outcome> {
    let git = &git.remembering();
    const TRIES: u32 = 3;
    for _ in 0..TRIES {
        git.forget();
        let before = (git.rev("HEAD")?, git.branch()?);
        let tree = working_tree(git, machine_id)?;
        // 扫描期间用户切换了分支：文件和分支可能对不上。
        git.forget();
        if before == (git.rev("HEAD")?, git.branch()?) {
            return snapshot_known(git, machine_id, merged, &tree);
        }
    }
    bail!("保存快照时分支一直在变化，稍后重试")
}

/// 与 [`snapshot_including`] 相同，但已经知道工作区的内容是 `tree`。
pub(crate) fn snapshot_known(
    git: &Git,
    machine_id: &str,
    merged: &[&str],
    tree: &str,
) -> Result<Outcome> {
    let wip = wip_ref(machine_id);

    // 1 到 3：`tree` 就是以 git tree 对象表示的工作区。

    // 4：如果自上一个快照以来没有变化则跳过。
    let head = git.rev("HEAD")?;
    let head_trailer = head.as_deref().unwrap_or("none");
    let branch = branch_trailer(git)?;
    let prev = git.rev(&wip)?;
    if let Some(prev) = &prev {
        let mut known = true;
        for commit in merged {
            known &= git.is_ancestor(commit, prev)?;
        }
        if known && is_same_snapshot(git, prev, tree, head_trailer, &branch)? {
            return Ok(Outcome::Unchanged);
        }
    }

    // 5：创建快照提交。父提交依次为：上一个快照、HEAD、
    //    所包含的对端快照。
    let mut message = format!(
        "gitsync snapshot\n\n\
         gitsync-machine: {machine_id}\n\
         gitsync-branch: {branch}\n\
         gitsync-head: {head_trailer}\n"
    );
    for commit in merged {
        message.push_str(&format!("gitsync-merged: {commit}\n"));
    }
    let parents: Vec<&str> = prev
        .iter()
        .chain(head.iter())
        .map(String::as_str)
        .chain(merged.iter().copied())
        .collect();
    let commit = commit_tree(git, machine_id, tree, &parents, &message)?;

    // 6：用“比较并交换”移动 ref：如果另一个快照抢先完成，这里会失败，
    //    而不是悄悄丢掉那个快照。旧值为空表示“该 ref 必须尚不存在”。
    git.set_own_ref(&wip, &commit, Some(prev.as_deref().unwrap_or("")))?;

    Ok(Outcome::Created(commit))
}

/// 以 gitsync 自己的身份创建提交对象（不移动任何 ref），
/// 因此在没有配置 `user.name` 的机器上也能工作。
pub(crate) fn commit_tree(
    git: &Git,
    machine_id: &str,
    tree: &str,
    parents: &[&str],
    message: &str,
) -> Result<String> {
    let mut args = vec!["commit-tree", tree, "-m", message];
    for parent in parents {
        args.extend(["-p", parent]);
    }
    let email = format!("gitsync@{machine_id}");
    let identity = [
        ("GIT_AUTHOR_NAME", "gitsync"),
        ("GIT_AUTHOR_EMAIL", email.as_str()),
        ("GIT_COMMITTER_NAME", "gitsync"),
        ("GIT_COMMITTER_EMAIL", email.as_str()),
    ];
    git.run_env(&args, &identity)
}

/// 当前检出的分支，按 `gitsync-branch` trailer 的写法。
fn branch_trailer(git: &Git) -> Result<String> {
    Ok(git.branch()?.unwrap_or_else(|| DETACHED.to_string()))
}

/// 如果现在调用 [`snapshot`] 会创建新快照则返回 true：自最新快照以来
/// 工作区、HEAD 或检出的分支有变化，或者还没有快照。
/// 本函数不会创建快照。
pub fn has_unsaved_changes(git: &Git, machine_id: &str) -> Result<bool> {
    let Some(prev) = git.rev(&wip_ref(machine_id))? else {
        return Ok(true);
    };
    let tree = working_tree(git, machine_id)?;
    let head = git.rev("HEAD")?;
    let same = is_same_snapshot(
        git,
        &prev,
        &tree,
        head.as_deref().unwrap_or("none"),
        &branch_trailer(git)?,
    )?;
    Ok(!same)
}

/// 把工作区（遵循 `.gitignore`）写成 tree 对象并返回其 id，
/// 不触碰用户的索引。
pub fn working_tree(git: &Git, machine_id: &str) -> Result<String> {
    git.once("working-tree", || write_working_tree(git, machine_id))
}

fn write_working_tree(git: &Git, machine_id: &str) -> Result<String> {
    let Some(last) = git.rev(&wip_ref(machine_id))? else {
        return working_tree_like(git, None, false, None);
    };
    let head = git.rev("HEAD")?;
    let recorded = git.recorded(&last)?;
    // HEAD 变过之后，旧快照中已提交文件的类型不再可靠，以索引为准。
    let head_moved = recorded.head != head.as_deref().unwrap_or("none");
    let unchanged_head = (!head_moved).then_some(recorded.tree.as_str());
    working_tree_like(git, Some(&last), head_moved, unchanged_head)
}

/// [`working_tree`]；本机文件系统无法表示的文件类型取自 `reference`（见 [`keep_modes`]），
/// `only_new` 时只用于还没有提交的文件。`last` 是在当前 HEAD 上做的上一个快照的内容。
fn working_tree_like(
    git: &Git,
    reference: Option<&str>,
    only_new: bool,
    last: Option<&str>,
) -> Result<String> {
    let git = &git.top()?;
    let git_dir = git.git_dir()?;

    // 索引的私有副本。复制可以保留 git 的文件 stat 缓存，
    // 因此下面的 `git add -A` 只会重新读取真正变化的文件。
    let temp_index = TempIndex::new(&git_dir);
    let real_index = git_dir.join("index");
    if let Ok(meta) = fs::metadata(&real_index) {
        fs::copy(&real_index, temp_index.path()).context("复制 .git/index 失败")?;
        // git 会重新读取不早于索引的文件：索引写入后同一时刻的改动，大小和时间都可能不变。
        // 副本的时间如果更晚，这些改动就会漏掉。
        fs::File::options()
            .write(true)
            .open(temp_index.path())
            .and_then(|copy| copy.set_modified(meta.modified()?))
            .context("复制 .git/index 失败")?;
    }
    // （新仓库还没有暂存过任何内容时：git 从空索引开始。）

    // 把所有内容暂存到私有索引，再转成 tree。
    let index_env = [("GIT_INDEX_FILE", temp_index.path_str()?)];
    git.run_env(&["add", "-A"], &index_env)?;
    if let Some(last) = last {
        let tree = git.run_env(&["write-tree"], &index_env)?;
        if tree == last || !needs_care(git, last, &tree)? {
            return Ok(tree);
        }
    }
    commit_only_submodules(git, &index_env)?;
    if let Some(reference) = reference {
        keep_locally_ignored(git, reference, &index_env)?;
        keep_modes(git, reference, only_new, &index_env)?;
    }
    git.run_env(&["write-tree"], &index_env)
}

/// 从 `last` 到 `tree` 的变化中，有没有需要下面几个函数修正的。绝大多数改动都不需要。
fn needs_care(git: &Git, last: &str, tree: &str) -> Result<bool> {
    let args = ["diff-tree", "-r", "-z", "--raw", "--no-renames"];
    let args = [&args[..], &["--no-abbrev", last, tree]].concat();
    Ok(parse_raw(&git.run(&args)?).iter().any(|change| {
        let on_disk = || fs::symlink_metadata(git.workdir().join(&change.path)).is_ok();
        match (change.old.as_str(), change.new.as_str()) {
            (LINK, _) | (_, LINK) => true,
            (ABSENT, _) => false,
            (_, ABSENT) => on_disk(),
            (old, new) => old != new,
        }
    }))
}

/// 子模块的类型。
const LINK: &str = "160000";

/// 子模块（以及仓库中嵌套的其他仓库）只以 HEAD 中的记录为准。应用对端的快照不会改变
/// 子模块自己检出的提交，如果按磁盘上的状态记录，两边就会不停地互相改回去。
fn commit_only_submodules(git: &Git, index_env: &[(&str, &str)]) -> Result<()> {
    let head = git.try_run(&["rev-parse", "--verify", "-q", "HEAD^{tree}"])?;
    let head = match head {
        Some(tree) => tree,
        None => git.run(&["mktree"])?, // 还没有提交：空的 tree
    };
    let changes = raw_changes(git, &head, &[], index_env)?;
    for change in &changes {
        let path = change.path.as_str();
        if change.old == LINK {
            // 改成了普通文件或目录的，是用户的改动。
            let inside = format!("{path}/");
            let replaced = changes.iter().any(|other| other.path.starts_with(&inside));
            if change.new == LINK || (change.new == ABSENT && !replaced) {
                let args = ["update-index", "--add", "--cacheinfo", LINK, &change.oid];
                git.run_env(&[&args[..], &[path]].concat(), index_env)?;
            }
        } else if change.new == LINK {
            git.run_env(&["update-index", "--force-remove", "--", path], index_env)?;
        }
    }
    Ok(())
}

/// 不存在的文件的类型。
const ABSENT: &str = "000000";

/// 索引相对于某个 tree 的一处变化。
struct Change {
    old: String,
    new: String,
    /// 原来的内容。
    oid: String,
    new_oid: String,
    path: String,
}

/// 私有索引相对于 `reference` 的变化；`options` 附加到 `git diff-index`。
fn raw_changes(
    git: &Git,
    reference: &str,
    options: &[&str],
    index_env: &[(&str, &str)],
) -> Result<Vec<Change>> {
    let mut args = vec!["diff-index", "--cached", "--raw", "--no-renames"];
    args.extend(["--no-abbrev", "-z"]);
    args.extend(options);
    args.push(reference);
    Ok(parse_raw(&git.run_env(&args, index_env)?))
}

/// `--raw -z` 的输出。
fn parse_raw(output: &str) -> Vec<Change> {
    // 格式：":<旧类型> <新类型> <旧 oid> <新 oid> <状态>" NUL "<路径>" NUL ...
    let mut fields = output.split('\0');
    let mut changes = Vec::new();
    while let (Some(info), Some(path)) = (fields.next(), fields.next()) {
        let info: Vec<&str> = info.trim_start_matches(':').split(' ').collect();
        let [old, new, oid, new_oid, _] = info[..] else {
            continue;
        };
        changes.push(Change {
            old: old.to_string(),
            new: new.to_string(),
            oid: oid.to_string(),
            new_oid: new_oid.to_string(),
            path: path.to_string(),
        });
    }
    changes
}

/// `reference` 中有、磁盘上也有，但只被本机的规则（全局忽略文件或 `.git/info/exclude`）忽略的
/// 文件，在快照中保持 `reference` 的记录：对方没有这些规则，少了它们会被当成本机删除了文件；
/// 而用户既然在本机忽略了它们，本机的改动就不应该发给对方。
/// 被 `.gitignore` 忽略的文件则不再同步，因为两边的规则相同。
fn keep_locally_ignored(git: &Git, reference: &str, index_env: &[(&str, &str)]) -> Result<()> {
    let missing = raw_changes(git, reference, &["--diff-filter=D"], index_env)?;
    let on_disk = |change: &&Change| {
        fs::symlink_metadata(git.workdir().join(&change.path)).is_ok_and(|meta| !meta.is_dir())
    };
    let present: Vec<&Change> = missing.iter().filter(on_disk).collect();
    let paths: Vec<&str> = present.iter().map(|change| change.path.as_str()).collect();
    let local: HashSet<String> = git
        .ignored(&paths)?
        .into_iter()
        .filter(|(_, by)| *by == IgnoredBy::ThisMachine)
        .map(|(path, _)| path)
        .collect();
    let keep: Vec<&Change> = present
        .into_iter()
        .filter(|change| local.contains(&change.path))
        .collect();
    let entries: Vec<_> = keep
        .iter()
        .map(|change| [&change.old[..], &change.oid, &change.path])
        .collect();
    set_entries(git, &entries, index_env)
}

/// 在私有索引中写入若干项：类型、对象、路径。
fn set_entries(git: &Git, entries: &[[&str; 3]], index_env: &[(&str, &str)]) -> Result<()> {
    // 分批，以免超过命令行的长度限制。
    for some in entries.chunks(50) {
        let mut args = vec!["update-index", "--add"];
        for entry in some {
            args.push("--cacheinfo");
            args.extend(entry);
        }
        git.run_env(&args, index_env)?;
    }
    Ok(())
}

/// Windows 的文件系统没有可执行权限，通常也不支持符号链接，因此 `git add` 会把对端
/// 新增的脚本和链接记录成普通文件，再同步回去就会破坏对端的文件。这里对 git 声明
/// 不支持的类型（`core.fileMode`、`core.symlinks`）沿用 `reference` 中的记录。
fn keep_modes(
    git: &Git,
    reference: &str,
    only_new: bool,
    index_env: &[(&str, &str)],
) -> Result<()> {
    let settings = git
        .try_run(&[
            "config",
            "--type=bool",
            "--get-regexp",
            r"^core\.(filemode|symlinks)$",
        ])?
        .unwrap_or_default();
    // 同一设置出现多次时，以最后一个为准。
    let unsupported = |key: &str| {
        settings
            .lines()
            .filter_map(|line| line.split_once(' '))
            .rfind(|(name, _)| name.eq_ignore_ascii_case(key))
            .is_some_and(|(_, value)| value == "false")
    };
    let (no_exec, no_links) = (unsupported("core.filemode"), unsupported("core.symlinks"));
    if !no_exec && !no_links {
        return Ok(());
    }
    let committed = match only_new {
        true => git.run(&["ls-tree", "-r", "-z", "--name-only", "--full-tree", "HEAD"])?,
        false => String::new(),
    };
    let committed: HashSet<&str> = committed.split('\0').collect();
    let changes = raw_changes(git, reference, &[], index_env)?;
    let mut entries = Vec::new();
    for change in &changes {
        let (old, path) = (change.old.as_str(), change.path.as_str());
        let keep = match (old, change.new.as_str()) {
            ("100755", "100644") | ("100644", "100755") => no_exec,
            ("120000", "100644") => no_links,
            _ => false,
        };
        if keep && !committed.contains(path) {
            entries.push([old, &change.new_oid, path]);
        }
    }
    set_entries(git, &entries, index_env)
}

/// 如果快照提交 `snapshot` 的 tree 相同，并且是在同一 HEAD 和同一分支上创建的，
/// 则返回 true。（分支需要单独比较：`git switch -c new` 既不改变文件也不改变提交，
/// 但对端需要跟随。）
fn is_same_snapshot(
    git: &Git,
    snapshot: &str,
    tree: &str,
    head_trailer: &str,
    branch: &str,
) -> Result<bool> {
    let recorded = git.recorded(snapshot)?;
    Ok(recorded.tree == tree && recorded.head == head_trailer && recorded.branch == branch)
}

/// 未指定机器 id 时使用的值：主机名，并处理成可安全用于 git ref 名称的形式。
pub fn default_machine_id() -> Result<String> {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let id = sanitize_machine_id(&host);
    validate_machine_id(&id)?;
    Ok(id)
}

/// 机器名的最大字节数。要能放进一个文件名（ref）和一条 mDNS TXT 记录（都是 255 字节）；
/// 主机名超过 64 个字符并不少见。
const MAX_ID: usize = 200;

/// 如果 `id` 不能用作机器名则失败。机器名会来自局域网中任何人的公布信息，并用在 git ref
/// 名称和 ssh 命令中，因此只允许字母、数字和 `.`、`_`、`-`：git 本身允许 `;`、`$` 等
/// shell 会解释的字符。
pub fn validate_machine_id(id: &str) -> Result<()> {
    let safe = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-');
    let ok = (1..=MAX_ID).contains(&id.len())
        && id.chars().all(safe)
        && !id.starts_with(['-', '.'])
        // 其余字符都合法时，git 对 ref 名只剩这两条限制。
        && !id.contains("..")
        && !id.ends_with(".lock");
    if !ok {
        bail!("机器名 {id:?} 无效：只能使用字母、数字和 . _ -，最多 {MAX_ID} 字节");
    }
    Ok(())
}

fn sanitize_machine_id(host: &str) -> String {
    let id: String = host
        .chars()
        .take(MAX_ID)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let id = id.trim_matches(|c| c == '.' || c == '-').replace("..", "-");
    let id = id.strip_suffix(".lock").unwrap_or(&id).to_string();
    if id.is_empty() {
        "machine".to_string()
    } else {
        id
    }
}

/// `.git/` 中的私有索引文件，让 gitsync 可以暂存内容而不触碰用户的暂存区。
/// 释放时删除，出错时也不例外。
pub(crate) struct TempIndex(PathBuf);

impl TempIndex {
    /// 一个全新的唯一路径（每个进程、每次调用都唯一，因此线程之间不会互相
    /// 破坏索引）。此时文件尚不存在。
    pub(crate) fn new(git_dir: &Path) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        Self(git_dir.join(format!("gitsync-index.{}.{n}", std::process::id())))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn path_str(&self) -> Result<&str> {
        self.0.to_str().context(".git 的路径不是 UTF-8")
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_ids_are_valid_ref_names() {
        for id in [
            "a", "M4Pro", "a.b", "a..b", "a.", "a.lock", "a.lock.b", "a.LOCK", ".a", "-a", "机器",
            "a_b-c", "lock", "a...",
        ] {
            let git = Git::new(".").try_run(&["check-ref-format", &wip_ref(id)]);
            let expected = git.unwrap().is_some() && !id.starts_with('-');
            assert_eq!(validate_machine_id(id).is_ok(), expected, "{id}");
        }
    }

    #[test]
    fn sanitizes_hostnames() {
        assert_eq!(sanitize_machine_id("laptop"), "laptop");
        assert_eq!(sanitize_machine_id("My Laptop"), "My-Laptop");
        assert_eq!(sanitize_machine_id("a..b"), "a-b");
        assert_eq!(sanitize_machine_id("box.lock"), "box");
        assert_eq!(sanitize_machine_id("~~"), "machine");
        // 主机名总能直接用作机器名，再长也不例外。
        let runner = "iad20-fs998_b3f9ba47-ef6b-4a80-b56c-5041a9b84ffc-8FDFAAD0B9BD.local";
        assert_eq!(sanitize_machine_id(runner), runner);
        for host in [runner, &"long-name.".repeat(30), "台式机", "-a;b c"] {
            super::validate_machine_id(&sanitize_machine_id(host)).unwrap();
        }
    }
}

#[cfg(test)]
mod name_tests {
    use super::validate_machine_id;

    #[test]
    fn machine_names_cannot_carry_shell_commands() {
        for good in ["pc1", "xxb-kf-win10004", "My_Mac.local", "台式机", "42"] {
            assert!(validate_machine_id(good).is_ok(), "{good}");
        }
        let long = "a".repeat(201);
        for bad in [
            "",
            "a;id",
            "$(id)",
            "`id`",
            "a|b",
            "a&b",
            "a b",
            "a/b",
            "a'b",
            "a\"b",
            "a>b",
            "a\nb",
            "-oProxyCommand",
            ".a",
            "a..b",
            "a.lock",
            &long,
        ] {
            assert!(validate_machine_id(bad).is_err(), "{bad:?}");
        }
    }
}
