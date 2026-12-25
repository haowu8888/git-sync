//! 应用对端的快照和分支（DESIGN.md §6）。磁盘上的两个仓库分别扮演
//! "laptop"（应用方）和 "desktop"（对端）。

mod common;

use std::fs;
use std::path::Path;

use common::{clone_of, commit, repo, write, write_config};
use gitsync::apply::{base_ref, execute, plan, resolve, sync_peer, Plan, Side};
use gitsync::config::Peer;
use gitsync::fetch::fetch_peer;
use gitsync::git::Git;
use gitsync::snapshot::{snapshot, wip_ref, working_tree};
use tempfile::TempDir;

struct Machine {
    dir: TempDir,
    git: Git,
    id: &'static str,
}

impl Machine {
    fn path(&self) -> &Path {
        self.dir.path()
    }
    /// 文件内容，把 Windows 换行转换为 `\n`（启用 `core.autocrlf` 时，
    /// git 会像检出那样写入 `\r\n`）。
    fn read(&self, file: &str) -> Option<String> {
        let text = fs::read_to_string(self.path().join(file)).ok()?;
        Some(text.replace("\r\n", "\n"))
    }
    fn write(&self, file: &str, contents: &str) {
        write(self.path(), file, contents);
    }
    fn snap(&self) {
        snapshot(&self.git, self.id).unwrap();
    }
    /// 拉取 `other` 并应用安全的部分，相当于 `watch` 的一轮。
    fn sync_from(&self, other: &Machine) -> gitsync::apply::SyncReport {
        self.fetch(other);
        sync_peer(&self.git, self.id, other.id).unwrap()
    }
    fn fetch(&self, other: &Machine) {
        let peer = Peer::new(other.id, other.path().to_str().unwrap());
        fetch_peer(&self.git, &peer).unwrap();
    }
    fn rev(&self, name: &str) -> Option<String> {
        self.git
            .try_run(&["rev-parse", "--verify", "-q", name])
            .unwrap()
    }
    fn staged(&self) -> String {
        self.git.run(&["diff", "--cached", "--name-only"]).unwrap()
    }
}

/// "laptop" 有一个提交（a.txt、b.txt），"desktop" 从它克隆而来。
fn pair() -> (Machine, Machine) {
    let (dir, git) = repo();
    let (desk_dir, desk_git) = clone_of(dir.path());
    let laptop = Machine {
        dir,
        git,
        id: "laptop",
    };
    let desktop = Machine {
        dir: desk_dir,
        git: desk_git,
        id: "desktop",
    };
    laptop.snap();
    desktop.snap();
    (laptop, desktop)
}

#[test]
fn clean_machine_takes_peer_work() {
    let (laptop, desktop) = pair();
    desktop.write("a.txt", "desktop edit\n");
    desktop.write("new.txt", "new\n");
    fs::remove_file(desktop.path().join("b.txt")).unwrap();
    desktop.snap();

    let report = laptop.sync_from(&desktop);

    assert!(
        matches!(report.plan, Some(Plan::Apply { .. })),
        "{report:?}"
    );
    assert_eq!(laptop.read("a.txt").as_deref(), Some("desktop edit\n"));
    assert_eq!(laptop.read("new.txt").as_deref(), Some("new\n"));
    assert_eq!(laptop.read("b.txt"), None);
    assert_eq!(report.applied_files, ["M a.txt", "D b.txt", "A new.txt"]);
    // 暂存区未被触碰，HEAD 也没有移动。
    assert_eq!(laptop.staged(), "");
    assert_eq!(laptop.rev("HEAD"), desktop.rev("HEAD"));
    // 本机快照现在与对端一致，并记录了同步点。
    let tree = |m: &Machine, r: &str| m.rev(&format!("{r}^{{tree}}"));
    assert_eq!(
        tree(&laptop, &wip_ref("laptop")),
        tree(&desktop, &wip_ref("desktop"))
    );
    assert_eq!(
        laptop.rev(&base_ref("desktop")),
        desktop.rev(&wip_ref("desktop"))
    );
}

#[test]
fn applied_work_does_not_echo_back() {
    let (laptop, desktop) = pair();
    desktop.write("a.txt", "desktop edit\n");
    desktop.snap();
    laptop.sync_from(&desktop);

    let report = desktop.sync_from(&laptop);

    assert_eq!(report.plan, Some(Plan::InSync));
    assert!(report.applied_files.is_empty());
}

#[test]
fn keeps_syncing_back_and_forth() {
    let (laptop, desktop) = pair();
    desktop.write("a.txt", "one\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    desktop.sync_from(&laptop);

    laptop.write("a.txt", "two\n");
    laptop.snap();
    let report = desktop.sync_from(&laptop);
    assert!(
        matches!(report.plan, Some(Plan::Apply { .. })),
        "{report:?}"
    );
    assert_eq!(desktop.read("a.txt").as_deref(), Some("two\n"));

    desktop.write("a.txt", "three\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read("a.txt").as_deref(), Some("three\n"));
}

#[test]
fn ours_newer_when_only_we_changed() {
    let (laptop, desktop) = pair();
    laptop.write("a.txt", "laptop edit\n");
    laptop.snap();

    let report = laptop.sync_from(&desktop);
    assert_eq!(report.plan, Some(Plan::OursNewer));
    assert_eq!(laptop.read("a.txt").as_deref(), Some("laptop edit\n"));
}

#[test]
fn changes_to_different_files_are_merged() {
    let (laptop, desktop) = pair();
    laptop.write("a.txt", "laptop edit\n");
    laptop.snap();
    desktop.write("b.txt", "desktop edit\n");
    desktop.write("new.txt", "new\n");
    desktop.snap();

    let report = laptop.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::Merge { .. })),
        "{report:?}"
    );
    assert_eq!(report.applied_files, ["M b.txt", "A new.txt"]);
    assert_eq!(laptop.read("a.txt").as_deref(), Some("laptop edit\n"));
    assert_eq!(laptop.read("b.txt").as_deref(), Some("desktop edit\n"));
    assert_eq!(laptop.staged(), "");

    // desktop 发现合并结果中已包含自己的改动，直接采用。
    let report = desktop.sync_from(&laptop);
    assert!(
        matches!(report.plan, Some(Plan::Apply { .. })),
        "{report:?}"
    );
    assert_eq!(desktop.read("a.txt").as_deref(), Some("laptop edit\n"));
    assert_eq!(desktop.read("new.txt").as_deref(), Some("new\n"));
    assert_eq!(laptop.sync_from(&desktop).plan, Some(Plan::InSync));
}

#[test]
fn different_lines_of_one_file_are_merged() {
    let (laptop, desktop) = pair();
    let text = "1\n2\n3\n4\n5\n6\n7\n8\n";
    laptop.write("a.txt", text);
    laptop.snap();
    desktop.sync_from(&laptop);

    laptop.write("a.txt", &text.replace("1\n", "one\n"));
    laptop.snap();
    desktop.write("a.txt", &text.replace("8\n", "eight\n"));
    desktop.snap();

    let report = laptop.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::Merge { .. })),
        "{report:?}"
    );
    let both = "one\n2\n3\n4\n5\n6\n7\neight\n";
    assert_eq!(laptop.read("a.txt").as_deref(), Some(both));
    desktop.sync_from(&laptop);
    assert_eq!(desktop.read("a.txt").as_deref(), Some(both));
}

#[test]
fn later_edits_merge_on_top_of_the_last_merge() {
    let (laptop, desktop) = pair();
    let text = "1\n2\n3\n4\n5\n6\n7\n8\n";
    laptop.write("a.txt", text);
    laptop.snap();
    desktop.sync_from(&laptop);

    laptop.write("a.txt", &text.replace("1\n", "one\n"));
    laptop.snap();
    desktop.write("b.txt", "desktop\n");
    desktop.snap();
    laptop.sync_from(&desktop); // 合并
    desktop.sync_from(&laptop); // 采用合并结果

    // desktop 修改 laptop 之前改过的那一行；laptop 修改另一个文件。
    // 基准是合并后的状态，因此没有冲突。
    let merged = text.replace("1\n", "one\n");
    desktop.write("a.txt", &merged.replace("one\n", "ONE\n"));
    desktop.snap();
    laptop.write("b.txt", "laptop\n");
    laptop.snap();

    let report = laptop.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::Merge { .. })),
        "{report:?}"
    );
    assert_eq!(
        laptop.read("a.txt").as_deref(),
        Some(merged.replace("one\n", "ONE\n").as_str())
    );
    assert_eq!(laptop.read("b.txt").as_deref(), Some("laptop\n"));
}

#[test]
fn merging_at_the_same_time_on_both_sides_converges() {
    let (laptop, desktop) = pair();
    laptop.write("a.txt", "laptop\n");
    laptop.snap();
    desktop.write("b.txt", "desktop\n");
    desktop.snap();
    laptop.fetch(&desktop);
    desktop.fetch(&laptop);

    // 双方在得知对方的合并之前，各自合并了对方的改动。
    let mut plans = Vec::new();
    for (me, peer) in [(&laptop, &desktop), (&desktop, &laptop)] {
        plans.push(sync_peer(&me.git, me.id, peer.id).unwrap().plan);
    }
    assert!(
        plans.iter().all(|p| matches!(p, Some(Plan::Merge { .. }))),
        "{plans:?}"
    );

    assert_eq!(laptop.sync_from(&desktop).plan, Some(Plan::InSync));
    assert_eq!(desktop.sync_from(&laptop).plan, Some(Plan::InSync));
    for machine in [&laptop, &desktop] {
        assert_eq!(machine.read("a.txt").as_deref(), Some("laptop\n"));
        assert_eq!(machine.read("b.txt").as_deref(), Some("desktop\n"));
    }
}

#[test]
fn unsnapshotted_local_edit_is_kept_in_the_merge() {
    let (laptop, desktop) = pair();
    desktop.write("a.txt", "desktop\n");
    desktop.snap();
    laptop.write("b.txt", "typed but not snapshotted yet\n");

    let report = laptop.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::Merge { .. })),
        "{report:?}"
    );
    assert_eq!(laptop.read("a.txt").as_deref(), Some("desktop\n"));
    assert_eq!(
        laptop.read("b.txt").as_deref(),
        Some("typed but not snapshotted yet\n")
    );
}

/// 两台机器都修改 a.txt 的第 1 行；laptop 还修改了 b.txt，
/// desktop 还修改了 c.txt。
fn conflicting_pair() -> (Machine, Machine) {
    let (laptop, desktop) = pair();
    laptop.write("a.txt", "laptop\n");
    laptop.write("b.txt", "laptop b\n");
    laptop.snap();
    desktop.write("a.txt", "desktop\n");
    desktop.write("c.txt", "desktop c\n");
    desktop.snap();
    (laptop, desktop)
}

#[test]
fn same_lines_changed_on_both_sides_is_a_conflict() {
    let (laptop, desktop) = conflicting_pair();

    let conflict = Plan::Conflict {
        files: vec!["a.txt".to_string()],
    };
    assert!(conflict.is_waiting());
    assert_eq!(laptop.sync_from(&desktop).plan.as_ref(), Some(&conflict));
    assert_eq!(desktop.sync_from(&laptop).plan.as_ref(), Some(&conflict));
    // 两边都没有任何改动。
    assert_eq!(laptop.read("a.txt").as_deref(), Some("laptop\n"));
    assert_eq!(laptop.read("c.txt"), None);
    assert_eq!(desktop.read("a.txt").as_deref(), Some("desktop\n"));
    assert_eq!(desktop.read("b.txt").as_deref(), Some("b\n"));
}

#[test]
fn resolve_taking_theirs() {
    let (laptop, desktop) = conflicting_pair();
    laptop.fetch(&desktop);

    let report = resolve(&laptop.git, "laptop", "desktop", Side::Theirs).unwrap();
    assert!(
        matches!(report.plan, Some(Plan::Merge { .. })),
        "{report:?}"
    );
    assert_eq!(laptop.read("a.txt").as_deref(), Some("desktop\n"));
    // 只有单边做出的改动会保留。
    assert_eq!(laptop.read("b.txt").as_deref(), Some("laptop b\n"));
    assert_eq!(laptop.read("c.txt").as_deref(), Some("desktop c\n"));

    // desktop 原样采用结果：它那边也没有冲突。
    let report = desktop.sync_from(&laptop);
    assert!(
        matches!(report.plan, Some(Plan::Apply { .. })),
        "{report:?}"
    );
    assert_eq!(desktop.read("a.txt").as_deref(), Some("desktop\n"));
    assert_eq!(desktop.read("b.txt").as_deref(), Some("laptop b\n"));
}

#[test]
fn resolve_keeping_mine() {
    let (laptop, desktop) = conflicting_pair();
    laptop.fetch(&desktop);

    resolve(&laptop.git, "laptop", "desktop", Side::Mine).unwrap();
    assert_eq!(laptop.read("a.txt").as_deref(), Some("laptop\n"));
    assert_eq!(laptop.read("c.txt").as_deref(), Some("desktop c\n"));
    assert_eq!(laptop.sync_from(&desktop).plan, Some(Plan::OursNewer));

    desktop.sync_from(&laptop);
    assert_eq!(desktop.read("a.txt").as_deref(), Some("laptop\n"));
    assert_eq!(desktop.read("b.txt").as_deref(), Some("laptop b\n"));
    assert_eq!(desktop.read("c.txt").as_deref(), Some("desktop c\n"));
}

#[test]
fn resolve_when_one_side_deleted_the_file() {
    for (side, expected) in [(Side::Mine, None), (Side::Theirs, Some("desktop\n"))] {
        let (laptop, desktop) = pair();
        fs::remove_file(laptop.path().join("a.txt")).unwrap();
        laptop.snap();
        desktop.write("a.txt", "desktop\n");
        desktop.snap();

        let report = laptop.sync_from(&desktop);
        assert_eq!(
            report.plan,
            Some(Plan::Conflict {
                files: vec!["a.txt".to_string()]
            })
        );
        resolve(&laptop.git, "laptop", "desktop", side).unwrap();
        assert_eq!(laptop.read("a.txt").as_deref(), expected, "{side:?}");
    }
}

#[test]
fn resolve_needs_a_conflict_and_waits_for_staged_changes() {
    let (laptop, desktop) = pair();
    let err = resolve(&laptop.git, "laptop", "desktop", Side::Mine).unwrap_err();
    assert!(err.to_string().contains("没有需要解决的冲突"), "{err}");

    let (laptop, desktop2) = conflicting_pair();
    drop(desktop);
    laptop.fetch(&desktop2);
    laptop.git.run(&["add", "b.txt"]).unwrap();
    let err = resolve(&laptop.git, "laptop", "desktop", Side::Theirs).unwrap_err();
    assert!(err.to_string().contains("已暂存"), "{err}");
    assert_eq!(laptop.read("a.txt").as_deref(), Some("laptop\n"));
}

#[test]
fn going_back_to_an_earlier_state_still_syncs() {
    let (laptop, desktop) = pair();
    desktop.write("a.txt", "edit\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    desktop.sync_from(&laptop);

    // desktop 撤销了自己的修改：回到 laptop 曾经有过的状态。
    desktop.write("a.txt", "a\n");
    desktop.snap();
    let report = laptop.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::Apply { .. })),
        "{report:?}"
    );
    assert_eq!(laptop.read("a.txt").as_deref(), Some("a\n"));
    assert_eq!(desktop.sync_from(&laptop).plan, Some(Plan::InSync));
}

#[test]
fn merge_follows_a_peer_commit() {
    let (laptop, desktop) = pair();
    laptop.write("a.txt", "laptop, not committed\n");
    laptop.snap();
    let new_head = commit(
        desktop.path(),
        &desktop.git,
        "b.txt",
        "committed on desktop\n",
    );
    desktop.write("c.txt", "desktop, not committed\n");
    desktop.snap();

    let report = laptop.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::Merge { .. })),
        "{report:?}"
    );
    assert_eq!(laptop.rev("HEAD"), Some(new_head));
    assert_eq!(
        laptop.read("a.txt").as_deref(),
        Some("laptop, not committed\n")
    );
    assert_eq!(
        laptop.read("b.txt").as_deref(),
        Some("committed on desktop\n")
    );
    assert_eq!(
        laptop.read("c.txt").as_deref(),
        Some("desktop, not committed\n")
    );
    // 只有本机自己的修改（和对端未提交的文件）显示为改动。
    assert_eq!(laptop.staged(), "");
    assert_eq!(
        laptop.git.run(&["status", "--porcelain"]).unwrap(),
        "M a.txt\n?? c.txt" // (output is trimmed)
    );
}

#[test]
fn edit_after_planning_makes_apply_fail_safely() {
    let (laptop, desktop) = pair();
    desktop.write("a.txt", "desktop\n");
    desktop.snap();
    laptop.fetch(&desktop);
    let planned = plan(&laptop.git, "laptop", "desktop").unwrap();
    assert!(matches!(planned, Plan::Apply { .. }));

    laptop.write("a.txt", "user typed this just now\n");
    let result = execute(&laptop.git, "laptop", "desktop", planned);

    assert!(result.is_err());
    assert_eq!(
        laptop.read("a.txt").as_deref(),
        Some("user typed this just now\n")
    );
}

#[test]
fn peer_commits_fast_forward_our_branch_with_their_work() {
    let (laptop, desktop) = pair();
    let new_head = commit(desktop.path(), &desktop.git, "a.txt", "committed\n");
    desktop.write("b.txt", "uncommitted on top\n");
    desktop.snap();

    let report = laptop.sync_from(&desktop);

    assert!(
        matches!(report.plan, Some(Plan::Apply { .. })),
        "{report:?}"
    );
    assert_eq!(report.branches.len(), 1, "the branch move is reported");
    assert_eq!(laptop.rev("refs/heads/main"), Some(new_head));
    assert_eq!(laptop.read("a.txt").as_deref(), Some("committed\n"));
    assert_eq!(
        laptop.read("b.txt").as_deref(),
        Some("uncommitted on top\n")
    );
    // 没有暂存任何内容；对端未提交的修改在这里也是未提交的。
    assert_eq!(laptop.staged(), "");
    let status = laptop.git.run(&["status", "--porcelain"]).unwrap();
    assert_eq!(status, "M b.txt");
    let reflog = laptop
        .git
        .run(&["reflog", "-1", "--format=%gs", "main"])
        .unwrap();
    assert!(reflog.contains("gitsync"), "{reflog}");
}

/// 改写提交（amend）后对方不会采用：两边都要如实显示，而不是让改写的一边一直等待。
/// 两边都同步到 desktop 刚做的提交。
fn pair_on_new_commit() -> (Machine, Machine) {
    let (laptop, desktop) = pair();
    commit(desktop.path(), &desktop.git, "a.txt", "committed\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(desktop.sync_from(&laptop).plan, Some(Plan::InSync));
    (laptop, desktop)
}

fn amend(machine: &Machine) {
    let amend = ["commit", "-q", "-a", "--amend", "-m", "another message"];
    machine.git.run(&amend).unwrap();
    machine.snap();
}

/// 两边一致，再同步也不会有变化。
fn assert_settled(laptop: &Machine, desktop: &Machine) {
    for _ in 0..2 {
        assert_eq!(laptop.sync_from(desktop).plan, Some(Plan::InSync));
        assert_eq!(desktop.sync_from(laptop).plan, Some(Plan::InSync));
    }
    assert_eq!(laptop.rev("HEAD"), desktop.rev("HEAD"));
}

#[test]
fn a_rewritten_commit_is_followed() {
    let (laptop, desktop) = pair_on_new_commit();
    let old = laptop.rev("HEAD").unwrap();
    amend(&desktop);
    let new = desktop.rev("HEAD").unwrap();

    // 改写的一方等对方来拉取，不会退回去。
    assert_eq!(desktop.sync_from(&laptop).plan, Some(Plan::OursNewer));
    assert_eq!(desktop.rev("HEAD").as_ref(), Some(&new));

    let report = laptop.sync_from(&desktop);
    assert_eq!(report.branches, [("main".to_string(), old.clone(), new)]);
    assert_eq!(laptop.staged(), "");
    assert_eq!(laptop.read("a.txt").as_deref(), Some("committed\n"));
    // 原来的提交还能从 reflog 找回。
    assert_eq!(laptop.rev("main@{1}"), Some(old));
    assert_settled(&laptop, &desktop);
}

#[test]
fn squashed_commits_are_followed() {
    for laptop_first in [true, false] {
        let (laptop, desktop) = pair_on_new_commit();
        commit(desktop.path(), &desktop.git, "b.txt", "second\n");
        desktop.snap();
        laptop.sync_from(&desktop);

        // desktop 还没有看到 laptop 跟上，就把两个提交合成了一个。
        let undo = ["reset", "-q", "--soft", "HEAD~2"];
        desktop.git.run(&undo).unwrap();
        let both = ["commit", "-q", "-m", "both"];
        desktop.git.run(&both).unwrap();
        desktop.snap();
        let squashed = desktop.rev("HEAD");

        if !laptop_first {
            desktop.sync_from(&laptop);
        }
        laptop.sync_from(&desktop);
        assert_eq!(laptop.rev("HEAD"), squashed);
        assert_eq!(laptop.read("b.txt").as_deref(), Some("second\n"));
        desktop.sync_from(&laptop);
        assert_eq!(desktop.rev("HEAD"), squashed);
        assert_settled(&laptop, &desktop);
    }
}

#[test]
fn local_edits_survive_a_rewritten_commit() {
    for laptop_first in [true, false] {
        let (laptop, desktop) = pair_on_new_commit();
        desktop.write("a.txt", "amended\n");
        amend(&desktop);
        laptop.write("b.txt", "laptop edit\n");
        laptop.snap();

        if laptop_first {
            laptop.sync_from(&desktop);
            desktop.sync_from(&laptop);
        } else {
            desktop.sync_from(&laptop);
            laptop.sync_from(&desktop);
        }
        for machine in [&laptop, &desktop] {
            assert_eq!(machine.read("a.txt").as_deref(), Some("amended\n"));
            assert_eq!(machine.read("b.txt").as_deref(), Some("laptop edit\n"));
            assert_eq!(machine.staged(), "");
        }
        assert_settled(&laptop, &desktop);
    }
}

#[test]
fn commits_the_peer_never_had_are_kept() {
    let (laptop, desktop) = pair_on_new_commit();
    commit(laptop.path(), &laptop.git, "b.txt", "laptop commit\n");
    laptop.snap();
    let ours = laptop.rev("HEAD");
    amend(&desktop);
    let theirs = desktop.rev("HEAD");

    let different = Some(Plan::NotFastForward { same_files: false });
    for _ in 0..2 {
        assert_eq!(laptop.sync_from(&desktop).plan, different);
        assert_eq!(desktop.sync_from(&laptop).plan, different);
    }
    assert_eq!(laptop.rev("HEAD"), ours);
    assert_eq!(desktop.rev("HEAD"), theirs);
}

#[test]
fn a_commit_the_peer_had_on_another_branch_is_kept() {
    let (laptop, desktop) = pair_on_new_commit();
    // desktop 在 feature 上有过这个提交，但它的 main 从来没有。
    let feature = ["checkout", "-q", "-b", "feature"];
    desktop.git.run(&feature).unwrap();
    commit(desktop.path(), &desktop.git, "a.txt", "feature\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    laptop.git.run(&["checkout", "-q", "main"]).unwrap();
    let merge = ["merge", "-q", "--ff-only", "feature"];
    laptop.git.run(&merge).unwrap();
    laptop.snap();
    let ours = laptop.rev("main");
    desktop.git.run(&["checkout", "-q", "main"]).unwrap();
    commit(desktop.path(), &desktop.git, "b.txt", "main\n");
    desktop.snap();

    let different = Some(Plan::NotFastForward { same_files: false });
    assert_eq!(laptop.sync_from(&desktop).plan, different);
    assert_eq!(laptop.rev("main"), ours);
}

#[test]
fn an_undone_commit_is_reported() {
    let (laptop, desktop) = pair_on_new_commit();
    desktop.git.run(&["reset", "-q", "HEAD~1"]).unwrap();
    desktop.snap();
    let undone = Some(Plan::NotFastForward { same_files: true });
    assert_eq!(laptop.sync_from(&desktop).plan, undone);

    // README 中的处理方法。
    let theirs = "refs/gitsync-peers/desktop/heads/main";
    laptop.git.run(&["reset", "-q", theirs]).unwrap();
    laptop.snap();
    assert_settled(&laptop, &desktop);
}

#[test]
fn peer_on_another_branch_is_not_applied() {
    let (laptop, desktop) = pair();
    desktop
        .git
        .run(&["checkout", "-q", "-b", "feature"])
        .unwrap();
    desktop.write("a.txt", "on feature\n");
    desktop.snap();

    let report = laptop.sync_from(&desktop);

    assert!(
        matches!(report.plan, Some(Plan::OtherBranch { .. })),
        "{report:?}"
    );
    assert_eq!(laptop.read("a.txt").as_deref(), Some("a\n"));
}

#[test]
fn waits_while_git_is_busy_or_something_is_staged() {
    let (laptop, desktop) = pair();
    // 先带着一处修改同步一致，然后 laptop 用户暂存该修改。
    laptop.write("a.txt", "shared\n");
    laptop.snap();
    desktop.sync_from(&laptop);
    laptop.sync_from(&desktop);
    laptop.git.run(&["add", "a.txt"]).unwrap();
    desktop.write("b.txt", "desktop\n");
    desktop.snap();

    let report = laptop.sync_from(&desktop);
    assert!(matches!(report.plan, Some(Plan::Blocked(_))), "{report:?}");
    assert_eq!(laptop.read("b.txt").as_deref(), Some("b\n"));

    laptop.git.run(&["reset", "-q"]).unwrap();
    fs::write(laptop.path().join(".git/MERGE_HEAD"), "x").unwrap();
    let report = laptop.sync_from(&desktop);
    assert_eq!(
        report.plan,
        Some(Plan::Blocked("正在进行合并（merge）".into()))
    );

    fs::remove_file(laptop.path().join(".git/MERGE_HEAD")).unwrap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read("b.txt").as_deref(), Some("desktop\n"));
}

#[test]
fn branches_fast_forward_only_when_behind() {
    let (laptop, desktop) = pair();
    for branch in ["behind", "diverged", "ahead"] {
        laptop.git.run(&["branch", branch]).unwrap();
        desktop.git.run(&["branch", branch, "origin/main"]).unwrap();
    }
    let on = |m: &Machine, branch: &str, file: &str| {
        m.git.run(&["checkout", "-q", branch]).unwrap();
        let c = commit(m.path(), &m.git, file, branch);
        m.git.run(&["checkout", "-q", "main"]).unwrap();
        c
    };
    let desk_behind = on(&desktop, "behind", "x.txt");
    on(&desktop, "diverged", "x.txt");
    let ours_diverged = on(&laptop, "diverged", "y.txt");
    let ours_ahead = on(&laptop, "ahead", "y.txt");
    desktop.git.run(&["branch", "only-there"]).unwrap();

    let report = laptop.sync_from(&desktop);

    assert_eq!(report.branches.len(), 1, "{:?}", report.branches);
    assert_eq!(laptop.rev("refs/heads/behind"), Some(desk_behind));
    assert_eq!(laptop.rev("refs/heads/diverged"), Some(ours_diverged));
    assert_eq!(laptop.rev("refs/heads/ahead"), Some(ours_ahead));
    assert_eq!(laptop.rev("refs/heads/only-there"), None);
}

#[test]
fn checked_out_branch_follows_peer_only_when_clean() {
    let (laptop, desktop) = pair();
    // desktop 推进了 main，但现在在另一个分支上工作，
    // 因此只有它的分支（而不是快照）能说明 main 的位置。
    let new_main = commit(desktop.path(), &desktop.git, "a.txt", "newer\n");
    desktop.git.run(&["checkout", "-q", "-b", "other"]).unwrap();
    desktop.snap();

    laptop.write("b.txt", "dirty\n");
    laptop.sync_from(&desktop);
    assert_ne!(laptop.rev("refs/heads/main"), Some(new_main.clone()));
    assert_eq!(laptop.read("a.txt").as_deref(), Some("a\n"));

    laptop.write("b.txt", "b\n");
    let report = laptop.sync_from(&desktop);
    assert_eq!(laptop.rev("refs/heads/main"), Some(new_main));
    assert_eq!(laptop.read("a.txt").as_deref(), Some("newer\n"));
    assert_eq!(report.branches.len(), 1);
    assert_eq!(laptop.git.run(&["status", "--porcelain"]).unwrap(), "");
}

#[test]
fn work_travels_through_a_third_machine() {
    let (laptop, desktop) = pair();
    let (phone_dir, phone_git) = clone_of(laptop.path());
    let phone = Machine {
        dir: phone_dir,
        git: phone_git,
        id: "phone",
    };
    phone.snap();

    // laptop → desktop → phone；phone 从不直接与 laptop 通信。
    laptop.write("a.txt", "from laptop\n");
    laptop.snap();
    desktop.sync_from(&laptop);
    phone.sync_from(&desktop);
    assert_eq!(phone.read("a.txt").as_deref(), Some("from laptop\n"));

    // phone 做了修改；laptop 直接从 phone 获取。
    phone.write("b.txt", "from phone\n");
    phone.snap();
    let report = laptop.sync_from(&phone);
    assert!(
        matches!(report.plan, Some(Plan::Apply { .. })),
        "{report:?}"
    );
    assert_eq!(laptop.read("b.txt").as_deref(), Some("from phone\n"));
    assert_eq!(laptop.read("a.txt").as_deref(), Some("from laptop\n"));

    // 而只见过 laptop 第一次修改的 desktop 也能跟上。
    desktop.sync_from(&laptop);
    assert_eq!(desktop.read("b.txt").as_deref(), Some("from phone\n"));
}

#[test]
fn merge_already_made_elsewhere_is_taken_as_is() {
    let (laptop, desktop) = pair();
    let (phone_dir, phone_git) = clone_of(laptop.path());
    let phone = Machine {
        dir: phone_dir,
        git: phone_git,
        id: "phone",
    };
    phone.snap();

    // desktop 把 laptop 的修改与自己的合并；phone 目前只有 laptop 的修改。
    laptop.write("a.txt", "laptop\n");
    laptop.snap();
    desktop.write("b.txt", "desktop\n");
    desktop.snap();
    desktop.sync_from(&laptop);
    phone.sync_from(&laptop);

    // desktop 的合并结果包含 phone 的全部内容：原样采用。
    let report = phone.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::Apply { .. })),
        "{report:?}"
    );
    assert_eq!(phone.read("a.txt").as_deref(), Some("laptop\n"));
    assert_eq!(phone.read("b.txt").as_deref(), Some("desktop\n"));
}

/// [`pair`] 之后再双向各同步一轮。
fn synced_pair() -> (Machine, Machine) {
    let (laptop, desktop) = pair();
    laptop.sync_from(&desktop);
    desktop.sync_from(&laptop);
    (laptop, desktop)
}

impl Machine {
    fn switch(&self, args: &[&str]) {
        self.git.run(&[&["switch", "-q"], args].concat()).unwrap();
    }
    fn branch(&self) -> String {
        self.git.run(&["branch", "--show-current"]).unwrap()
    }
    fn status(&self) -> String {
        self.git.run(&["status", "--porcelain"]).unwrap()
    }
}

#[test]
fn follows_a_new_branch_without_any_other_change() {
    let (laptop, desktop) = synced_pair();
    desktop.switch(&["-c", "feature/x"]);
    desktop.snap();

    let report = laptop.sync_from(&desktop);

    assert_eq!(
        report.switched,
        Some(("main".into(), "feature/x".into())),
        "{report:?}"
    );
    assert_eq!(laptop.branch(), "feature/x");
    assert_eq!(laptop.status(), "");
    // desktop 看到自己的切换同步回来，保持不动。
    assert_eq!(desktop.sync_from(&laptop).plan, Some(Plan::InSync));
    assert_eq!(laptop.sync_from(&desktop).switched, None);
}

#[test]
fn follows_a_switch_with_commits_and_uncommitted_work_and_back() {
    let (laptop, desktop) = synced_pair();
    let main = laptop.rev("main");
    desktop.switch(&["-c", "feature"]);
    commit(desktop.path(), &desktop.git, "f.txt", "committed\n");
    desktop.write("a.txt", "uncommitted\n");
    desktop.write("new.txt", "untracked\n");
    desktop.snap();

    laptop.sync_from(&desktop);
    assert_eq!(laptop.branch(), "feature");
    assert_eq!(laptop.rev("HEAD"), desktop.rev("HEAD"));
    assert_eq!(laptop.rev("main"), main, "the branch we left must not move");
    assert_eq!(laptop.staged(), "");
    assert_eq!(laptop.status(), desktop.status());

    // 现在 laptop 切回 main，desktop 跟随。
    desktop.sync_from(&laptop);
    laptop.git.run(&["stash", "-q", "-u"]).unwrap();
    laptop.switch(&["main"]);
    laptop.snap();
    let report = desktop.sync_from(&laptop);
    assert_eq!(report.switched, Some(("feature".into(), "main".into())));
    assert_eq!(desktop.branch(), "main");
    assert_eq!(desktop.read("a.txt").as_deref(), Some("a\n"));
    assert_eq!(desktop.read("f.txt"), None);
    assert_eq!(desktop.status(), "");
}

#[test]
fn does_not_follow_over_unsynced_work() {
    let (laptop, desktop) = synced_pair();
    laptop.write("b.txt", "laptop only\n");
    desktop.switch(&["-c", "feature"]);
    desktop.snap();

    let report = laptop.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::OtherBranch { .. })),
        "{report:?}"
    );
    assert_eq!(laptop.branch(), "main");
    assert_eq!(laptop.read("b.txt").as_deref(), Some("laptop only\n"));

    // 按提示手动切换，会把未提交的修改一并带过去。
    laptop.switch(&["-c", "feature"]);
    laptop.snap();
    desktop.sync_from(&laptop);
    assert_eq!(desktop.read("b.txt").as_deref(), Some("laptop only\n"));
}

#[test]
fn both_switching_differently_waits() {
    let (laptop, desktop) = synced_pair();
    laptop.switch(&["-c", "one"]);
    laptop.snap();
    desktop.switch(&["-c", "two"]);
    desktop.snap();
    laptop.fetch(&desktop);
    desktop.fetch(&laptop);
    for (me, peer) in [(&laptop, &desktop), (&desktop, &laptop)] {
        let report = sync_peer(&me.git, me.id, peer.id).unwrap();
        assert!(
            matches!(report.plan, Some(Plan::OtherBranch { .. })),
            "{report:?}"
        );
    }
    assert_eq!(
        (laptop.branch(), desktop.branch()),
        ("one".into(), "two".into())
    );
}

#[test]
fn does_not_follow_onto_a_branch_with_own_commits() {
    let (laptop, desktop) = synced_pair();
    laptop.switch(&["-c", "feature"]);
    let own = commit(laptop.path(), &laptop.git, "own.txt", "own\n");
    laptop.switch(&["main"]);
    desktop.switch(&["-c", "feature"]);
    commit(desktop.path(), &desktop.git, "other.txt", "other\n");
    desktop.snap();

    let report = laptop.sync_from(&desktop);
    assert!(matches!(report.plan, Some(Plan::Blocked(_))), "{report:?}");
    assert_eq!(laptop.branch(), "main");
    assert_eq!(laptop.rev("feature"), Some(own));
}

#[test]
fn following_can_be_turned_off_and_ignores_detached_heads() {
    let (laptop, desktop) = synced_pair();
    desktop.git.run(&["checkout", "-q", "--detach"]).unwrap();
    desktop.snap();
    let report = laptop.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::OtherBranch { .. })),
        "{report:?}"
    );

    write_config(&laptop.git, "follow_branch = false\n");
    desktop.switch(&["-c", "feature"]);
    desktop.snap();
    let report = laptop.sync_from(&desktop);
    assert!(
        matches!(report.plan, Some(Plan::OtherBranch { .. })),
        "{report:?}"
    );
    assert_eq!(laptop.branch(), "main");
}

/// desktop 扮演 Windows：git 声明文件系统不支持可执行权限和符号链接。
#[cfg(unix)]
#[test]
fn exec_bits_and_symlinks_survive_a_round_trip_through_windows() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let (laptop, desktop) = synced_pair();
    for key in ["core.fileMode", "core.symlinks"] {
        desktop.git.run(&["config", key, "false"]).unwrap();
    }
    let chmod = |file: &str, mode: u32| {
        let path = laptop.path().join(file);
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let mode = |file: &str| {
        let meta = fs::symlink_metadata(laptop.path().join(file)).unwrap();
        (meta.is_symlink(), meta.permissions().mode() & 0o100 != 0)
    };
    laptop.write("new.sh", "#!/bin/sh\n");
    chmod("new.sh", 0o755);
    chmod("a.txt", 0o755);
    symlink("b.txt", laptop.path().join("link")).unwrap();
    laptop.snap();

    // desktop 接收后没有产生任何“改动”。
    desktop.sync_from(&laptop);
    assert_eq!(laptop.sync_from(&desktop).plan, Some(Plan::InSync));

    // desktop 修改脚本内容后，权限和链接仍然保留。
    desktop.write("new.sh", "#!/bin/sh\necho hi\n");
    desktop.snap();
    let report = laptop.sync_from(&desktop);
    assert_eq!(report.applied_files, ["M new.sh"]);
    assert_eq!(mode("new.sh"), (false, true));
    assert_eq!(mode("a.txt"), (false, true));
    assert!(mode("link").0);

    // desktop 提交了别的文件后，还没有提交的脚本和链接不受影响。
    commit(desktop.path(), &desktop.git, "b.txt", "committed\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read("b.txt").as_deref(), Some("committed\n"));
    assert_eq!(mode("new.sh"), (false, true));
    assert!(mode("link").0);

    // laptop 取消权限同样能传过去，且不会被改回来。
    chmod("a.txt", 0o644);
    laptop.snap();
    desktop.sync_from(&laptop);
    assert_eq!(laptop.sync_from(&desktop).plan, Some(Plan::InSync));
    assert_eq!(mode("a.txt"), (false, false));
}

#[test]
fn ignored_files_are_not_overwritten() {
    let (laptop, desktop) = synced_pair();
    let exclude = laptop.path().join(".git/info/exclude");
    fs::write(exclude, "local\n").unwrap();
    desktop.write(".gitignore", "secret.env\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    laptop.write("secret.env", "mine\n");
    laptop.write("local", "mine\n");

    // 对方强制提交了被忽略的文件。
    desktop.write("secret.env", "theirs\n");
    desktop.git.run(&["add", "-f", "secret.env"]).unwrap();
    desktop.git.run(&["commit", "-q", "-m", "env"]).unwrap();
    desktop.snap();
    let report = laptop.sync_from(&desktop);
    let Some(Plan::Blocked(reason)) = &report.plan else {
        panic!("{report:?}");
    };
    assert!(reason.contains("secret.env"), "{reason}");
    assert_eq!(laptop.read("secret.env").as_deref(), Some("mine\n"));

    // 内容相同时没有什么会丢失。
    laptop.write("secret.env", "theirs\n");
    laptop.sync_from(&desktop);
    assert_eq!(laptop.sync_from(&desktop).plan, Some(Plan::InSync));

    // 文件挡在对方新目录的位置上。
    fs::create_dir(desktop.path().join("local")).unwrap();
    desktop.write("local/x.txt", "x\n");
    desktop.snap();
    let report = laptop.sync_from(&desktop);
    assert!(matches!(report.plan, Some(Plan::Blocked(_))), "{report:?}");
    assert_eq!(laptop.read("local").as_deref(), Some("mine\n"));
}

#[test]
fn files_only_we_ignore_are_not_deleted_on_the_peer() {
    let (laptop, desktop) = synced_pair();
    fs::write(laptop.path().join(".git/info/exclude"), ".idea\n").unwrap();
    fs::create_dir(desktop.path().join(".idea")).unwrap();
    desktop.write(".idea/x.xml", "x\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read(".idea/x.xml").as_deref(), Some("x\n"));

    laptop.write("a.txt", "edit\n");
    laptop.write(".idea/own.xml", "never synced\n");
    laptop.snap();
    let report = desktop.sync_from(&laptop);
    assert_eq!(report.applied_files, ["M a.txt"]);
    assert_eq!(desktop.read(".idea/x.xml").as_deref(), Some("x\n"));

    // 真正删除时仍然会传过去。
    fs::remove_file(laptop.path().join(".idea/x.xml")).unwrap();
    laptop.snap();
    desktop.sync_from(&laptop);
    assert_eq!(desktop.read(".idea/x.xml"), None);
}

#[test]
fn a_file_the_peer_starts_to_ignore_stays_here() {
    let (laptop, desktop) = synced_pair();
    desktop.write("local.env", "x\n");
    desktop.write("junk.txt", "x\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read("local.env").as_deref(), Some("x\n"));

    desktop.write(".gitignore", "local.env\n");
    fs::remove_file(desktop.path().join("junk.txt")).unwrap();
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read("local.env").as_deref(), Some("x\n"));
    assert_eq!(laptop.read("junk.txt"), None, "deleted files still go away");
    laptop.snap();
    assert_eq!(desktop.sync_from(&laptop).plan, Some(Plan::InSync));
}

#[test]
fn a_commit_made_while_applying_is_not_undone() {
    let (laptop, desktop) = synced_pair();
    commit(desktop.path(), &desktop.git, "b.txt", "from desktop\n");
    desktop.snap();
    laptop.fetch(&desktop);
    let planned = plan(&laptop.git, laptop.id, desktop.id).unwrap();
    // 用户在生成计划之后提交：HEAD 已经不同，但文件没有变化。
    laptop
        .git
        .run(&["commit", "-q", "--allow-empty", "-m", "mine"])
        .unwrap();
    let mine = laptop.rev("HEAD");
    let err = execute(&laptop.git, laptop.id, desktop.id, planned).unwrap_err();
    assert!(format!("{err:#}").contains("分支发生了变化"), "{err:#}");
    assert_eq!(laptop.rev("HEAD"), mine);
    assert_eq!(laptop.read("b.txt").as_deref(), Some("b\n"));
    assert_eq!(laptop.git.run(&["status", "--porcelain"]).unwrap(), "");
}

#[test]
fn files_are_put_back_when_a_commit_is_made_halfway() {
    let (laptop, desktop) = synced_pair();
    commit(desktop.path(), &desktop.git, "b.txt", "from desktop\n");
    desktop.snap();
    // git 写出 b.txt 时运行这个过滤器：此时检查已经通过，HEAD 还没有移动。
    let config = |key: &str, value: &str| laptop.git.run(&["config", key, value]).unwrap();
    config(
        "filter.commit.smudge",
        "if test ! -e .git/done; then touch .git/done; \
         (unset GIT_INDEX_FILE; git commit -q --allow-empty -m mine) >.git/done 2>&1; fi; cat",
    );
    config("filter.commit.clean", "cat");
    fs::write(
        laptop.path().join(".git/info/attributes"),
        "b.txt filter=commit\n",
    )
    .unwrap();
    let before = laptop.rev("HEAD");

    laptop.fetch(&desktop);
    let err = sync_peer(&laptop.git, laptop.id, desktop.id).unwrap_err();
    assert!(format!("{err:#}").contains("已退回"), "{err:#}");
    let subject = laptop.git.run(&["log", "-1", "--format=%s"]).unwrap();
    assert_eq!(subject, "mine");
    assert_ne!(laptop.rev("HEAD"), before);
    assert_eq!(laptop.read("b.txt").as_deref(), Some("b\n"));
    assert_eq!(laptop.git.run(&["status", "--porcelain"]).unwrap(), "");
}

#[test]
fn an_interrupted_index_update_is_finished_next_time() {
    let (laptop, desktop) = synced_pair();
    commit(desktop.path(), &desktop.git, "b.txt", "from desktop\n");
    desktop.snap();
    laptop.fetch(&desktop);
    // 在移动 HEAD 之后、更新暂存区之前中断的状态。
    let head = desktop.rev("HEAD").unwrap();
    laptop.write("b.txt", "from desktop\n");
    laptop.git.run(&["update-ref", "HEAD", &head]).unwrap();
    fs::write(laptop.path().join(".git/gitsync-reset"), &head).unwrap();
    assert_eq!(laptop.staged(), "b.txt");
    laptop.write("a.txt", "one\n");
    desktop.write("a.txt", "two\n");
    laptop.snap();
    desktop.snap();
    laptop.fetch(&desktop);

    // 不会误以为是用户暂存的，`resolve` 也能直接使用。
    resolve(&laptop.git, laptop.id, desktop.id, Side::Theirs).unwrap();
    assert_eq!(laptop.read("a.txt").as_deref(), Some("two\n"));
    assert_eq!(laptop.staged(), "");

    assert_eq!(laptop.sync_from(&desktop).plan, Some(Plan::InSync));
    assert_eq!(laptop.staged(), "");
    assert!(!laptop.path().join(".git/gitsync-reset").exists());
}

#[test]
fn a_branch_used_by_another_worktree_is_not_moved() {
    let (laptop, desktop) = synced_pair();
    desktop.switch(&["-c", "feature"]);
    desktop.switch(&["main"]);
    laptop.git.run(&["branch", "feature"]).unwrap();
    let other = TempDir::new().unwrap();
    let path = other.path().join("wt");
    let path = path.to_str().unwrap();
    laptop
        .git
        .run(&["worktree", "add", "-q", path, "feature"])
        .unwrap();
    let before = laptop.rev("feature");
    desktop.switch(&["feature"]);
    commit(desktop.path(), &desktop.git, "b.txt", "x\n");
    desktop.switch(&["main"]);

    laptop.sync_from(&desktop);
    assert_eq!(laptop.rev("feature"), before);
    assert_eq!(Git::new(path).run(&["status", "--porcelain"]).unwrap(), "");
}

/// 双方轮流同步几轮之后，不再产生新的快照。
fn assert_settles(a: &Machine, b: &Machine) {
    for _ in 0..2 {
        a.snap();
        b.sync_from(a);
        b.snap();
        a.sync_from(b);
    }
    let before = (a.rev(&wip_ref(a.id)), b.rev(&wip_ref(b.id)));
    b.sync_from(a);
    a.sync_from(b);
    a.snap();
    b.snap();
    let after = (a.rev(&wip_ref(a.id)), b.rev(&wip_ref(b.id)));
    assert_eq!(before, after, "the two sides keep changing each other");
}

#[test]
fn resolve_when_a_file_meets_a_directory() {
    for side in [Side::Mine, Side::Theirs] {
        let (laptop, desktop) = synced_pair();
        fs::create_dir(laptop.path().join("sub")).unwrap();
        laptop.write("sub/only-here.txt", "x\n");
        laptop.write("foo", "a file\n");
        fs::create_dir(desktop.path().join("foo")).unwrap();
        desktop.write("foo/bar.txt", "in a directory\n");
        laptop.snap();
        desktop.snap();
        let report = laptop.sync_from(&desktop);
        let Some(Plan::Conflict { .. }) = &report.plan else {
            panic!("{report:?}");
        };
        let text = report.plan.as_ref().unwrap().to_string();
        assert!(!text.contains('~'), "temporary names are not shown: {text}");

        // 在子目录中运行也一样。
        let inside = Git::new(laptop.path().join("sub"));
        resolve(&inside, laptop.id, desktop.id, side).unwrap();
        desktop.sync_from(&laptop);
        for machine in [&laptop, &desktop] {
            let (file, nested) = (machine.read("foo"), machine.read("foo/bar.txt"));
            match side {
                Side::Mine => assert_eq!((file.as_deref(), nested), (Some("a file\n"), None)),
                Side::Theirs => assert_eq!(nested.as_deref(), Some("in a directory\n")),
            }
            assert_eq!(machine.read("sub/only-here.txt").as_deref(), Some("x\n"));
            let names = fs::read_dir(machine.path()).unwrap().flatten();
            assert!(!names
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .any(|name| name.contains('~')));
        }
    }
}

#[test]
fn resolve_a_deleted_file_from_a_subdirectory() {
    let (laptop, desktop) = synced_pair();
    fs::create_dir(laptop.path().join("sub")).unwrap();
    laptop.write("a.txt", "edited here\n");
    fs::remove_file(desktop.path().join("a.txt")).unwrap();
    laptop.snap();
    desktop.snap();
    laptop.sync_from(&desktop);
    let inside = Git::new(laptop.path().join("sub"));
    resolve(&inside, laptop.id, desktop.id, Side::Theirs).unwrap();
    assert_eq!(laptop.read("a.txt"), None);
}

#[test]
fn files_ignored_only_here_stay_different() {
    let (laptop, desktop) = synced_pair();
    fs::write(laptop.path().join(".git/info/exclude"), "*.env\n").unwrap();
    // 一个双方都有，另一个只在这里有不同的内容。
    laptop.write("own.env", "secret\n");
    desktop.write("own.env", "template\n");
    desktop.write("shared.env", "template\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read("own.env").as_deref(), Some("secret\n"));
    assert_eq!(laptop.read("shared.env").as_deref(), Some("template\n"));

    // 本机的改动不发给对方，也不妨碍其他文件同步。
    laptop.write("shared.env", "secret\n");
    laptop.write("a.txt", "edit\n");
    laptop.snap();
    assert_eq!(desktop.sync_from(&laptop).applied_files, ["M a.txt"]);
    assert_eq!(desktop.read("own.env").as_deref(), Some("template\n"));
    assert_eq!(desktop.read("shared.env").as_deref(), Some("template\n"));

    // 对方修改或删除它们时，本机的保持不变。
    desktop.write("own.env", "template 2\n");
    fs::remove_file(desktop.path().join("shared.env")).unwrap();
    desktop.write("b.txt", "edit\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read("b.txt").as_deref(), Some("edit\n"));
    assert_eq!(laptop.read("own.env").as_deref(), Some("secret\n"));
    assert_eq!(laptop.read("shared.env").as_deref(), Some("secret\n"));
    assert_settles(&laptop, &desktop);
    assert_eq!(desktop.read("own.env").as_deref(), Some("template 2\n"));

    // 提交之后不能再各用各的。
    let head = laptop.rev("HEAD");
    desktop.git.run(&["add", "-A"]).unwrap();
    desktop.git.run(&["commit", "-q", "-m", "env"]).unwrap();
    desktop.snap();
    laptop.fetch(&desktop);
    assert!(sync_peer(&laptop.git, laptop.id, desktop.id).is_err());
    assert_eq!(laptop.read("own.env").as_deref(), Some("secret\n"));
    assert_eq!(laptop.rev("HEAD"), head);
}

#[test]
fn a_file_ignored_here_first_and_then_by_the_peer_stays() {
    let (laptop, desktop) = synced_pair();
    fs::write(laptop.path().join(".git/info/exclude"), ".idea\n").unwrap();
    fs::create_dir(desktop.path().join(".idea")).unwrap();
    desktop.write(".idea/same.xml", "x\n");
    desktop.write(".idea/edited.xml", "x\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    laptop.write(".idea/edited.xml", "edited here\n");

    desktop.write(".gitignore", ".idea\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read(".gitignore").as_deref(), Some(".idea\n"));
    assert_eq!(laptop.read(".idea/same.xml").as_deref(), Some("x\n"));
    let edited = laptop.read(".idea/edited.xml");
    assert_eq!(edited.as_deref(), Some("edited here\n"));
    assert_settles(&laptop, &desktop);
}

#[test]
fn ignored_files_in_another_case_are_not_overwritten() {
    let (laptop, desktop) = synced_pair();
    fs::write(laptop.path().join(".git/info/exclude"), "*.env\n").unwrap();
    laptop.write("Secret.env", "mine\n");
    desktop.write("secret.env", "theirs\n");
    desktop.snap();
    let case_insensitive = laptop.path().join("SECRET.ENV").exists();
    let report = laptop.sync_from(&desktop);
    assert_eq!(laptop.read("Secret.env").as_deref(), Some("mine\n"));
    let blocked = matches!(report.plan, Some(Plan::Blocked(_)));
    assert_eq!(blocked, case_insensitive, "{report:?}");
}

#[cfg(unix)]
#[test]
fn an_ignored_link_is_not_replaced_by_an_equal_file() {
    let (laptop, desktop) = synced_pair();
    fs::write(laptop.path().join(".git/info/exclude"), "link\n").unwrap();
    std::os::unix::fs::symlink("a.txt", laptop.path().join("link")).unwrap();
    desktop.write("link", &laptop.read("a.txt").unwrap());
    desktop.snap();
    laptop.sync_from(&desktop);
    let link = fs::read_link(laptop.path().join("link")).unwrap();
    assert_eq!(link, Path::new("a.txt"));
}

#[test]
fn submodules_do_not_make_the_two_sides_undo_each_other() {
    let (laptop, desktop) = synced_pair();
    let (sub, sub_git) = repo();
    let first = sub_git.run(&["rev-parse", "HEAD"]).unwrap();
    commit(sub.path(), &sub_git, "s.txt", "second\n");
    let second = sub_git.run(&["rev-parse", "HEAD"]).unwrap();
    let url = sub.path().to_str().unwrap();
    for machine in [&laptop, &desktop] {
        machine.git.run(&["clone", "-q", url, "sub"]).unwrap();
        let checkout = ["-C", "sub", "checkout", "-q", &first];
        machine.git.run(&checkout).unwrap();
    }
    let commit_sub = |message: &str| {
        laptop.git.run(&["add", "sub"]).unwrap();
        laptop.git.run(&["commit", "-q", "-m", message]).unwrap();
    };
    commit_sub("add sub");
    assert_settles(&laptop, &desktop);

    // 只移动一边的子模块：提交之后对方跟随提交，子模块由用户自己更新。
    let checkout = ["-C", "sub", "checkout", "-q", &second];
    laptop.git.run(&checkout).unwrap();
    assert_settles(&laptop, &desktop);
    commit_sub("move sub");
    assert_settles(&laptop, &desktop);
    assert_eq!(desktop.rev("HEAD"), laptop.rev("HEAD"));
    assert_eq!(desktop.rev("HEAD:sub").as_deref(), Some(second.as_str()));
    let on_disk = desktop.git.run(&["-C", "sub", "rev-parse", "HEAD"]);
    assert_eq!(on_disk.unwrap(), first);

    // 之后其他文件仍能双向同步。
    desktop.write("a.txt", "after\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read("a.txt").as_deref(), Some("after\n"));

    // 没有提交的嵌套仓库不参与同步。
    laptop.git.run(&["clone", "-q", url, "nested"]).unwrap();
    assert_settles(&laptop, &desktop);
    assert!(laptop.path().join("nested/s.txt").exists());
    assert!(!desktop.path().join("nested").exists());
}

/// 配置一个写出文件时运行 `smudge` 的过滤器。
fn use_filter(machine: &Machine, name: &str, smudge: &str) {
    for (key, value) in [("clean", "cat"), ("smudge", smudge), ("required", "true")] {
        let key = format!("filter.{name}.{key}");
        machine.git.run(&["config", &key, value]).unwrap();
    }
}

fn pointer(digit: char) -> String {
    let oid = digit.to_string().repeat(64);
    format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 1\n")
}

#[test]
fn lfs_files_without_content_become_pointers() {
    let (laptop, desktop) = synced_pair();
    desktop.write(".gitattributes", "*.bin filter=lfs -text\n");
    desktop.write("x.bin", &pointer('1'));
    desktop.snap();
    laptop.sync_from(&desktop);
    use_filter(&laptop, "lfs", r#"test -n "$GIT_LFS_SKIP_SMUDGE" && cat"#);

    desktop.write("x.bin", &pointer('2'));
    desktop.write("z.txt", "z\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    assert_eq!(laptop.read("x.bin"), Some(pointer('2')));
    assert_eq!(laptop.read("z.txt").as_deref(), Some("z\n"));
    assert_settles(&laptop, &desktop);
}

#[test]
fn a_file_whose_replacement_fails_is_put_back() {
    let (laptop, desktop) = synced_pair();
    desktop.write(".gitattributes", "*.bin filter=picky -text\n");
    desktop.write("x.bin", "old\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    use_filter(
        &laptop,
        "picky",
        r#"read -r line; test "$line" = old && echo old"#,
    );

    desktop.write("x.bin", "new\n");
    desktop.snap();
    laptop.fetch(&desktop);
    assert!(sync_peer(&laptop.git, laptop.id, desktop.id).is_err());
    assert_eq!(laptop.read("x.bin").as_deref(), Some("old\n"));
    laptop.snap();
    desktop.sync_from(&laptop);
    assert_eq!(desktop.read("x.bin").as_deref(), Some("new\n"));
}

#[test]
fn names_starting_with_a_space_are_synced() {
    let (laptop, desktop) = synced_pair();
    fs::write(laptop.path().join(".git/info/exclude"), "* lead.txt\n").unwrap();
    desktop.write(" lead.txt", "x\n");
    desktop.snap();
    laptop.sync_from(&desktop);
    laptop.write("a.txt", "edit\n");
    laptop.snap();
    desktop.sync_from(&laptop);
    assert_eq!(desktop.read(" lead.txt").as_deref(), Some("x\n"));
}

#[test]
fn an_edit_right_after_staging_is_not_missed() {
    let (laptop, _desktop) = pair();
    for n in 0..10 {
        laptop.write("a.txt", &format!("staged {n}\n"));
        laptop.git.run(&["add", "a.txt"]).unwrap();
        // 大小相同，时间也可能相同。
        laptop.write("a.txt", &format!("edited {n}\n"));
        let tree = working_tree(&laptop.git, laptop.id).unwrap();
        let saved = laptop.git.run(&["show", &format!("{tree}:a.txt")]);
        assert_eq!(saved.unwrap(), format!("edited {n}"));
    }
}
