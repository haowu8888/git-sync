//! 配置文件和 `gitsync status` 的测试，使用一次性仓库。

mod common;

use common::{repo, write, write_config};
use gitsync::config::{Config, Discovery};
use gitsync::snapshot::{has_unsaved_changes, snapshot, wip_ref};
use gitsync::status::Status;
use gitsync::ui::plain;

const ID: &str = "testbox";

#[test]
fn missing_config_file_gives_defaults() {
    let (_dir, git) = repo();
    assert_eq!(Config::load(&git).unwrap(), Config::default());
}

#[test]
fn reads_config_from_the_data_dir() {
    let (_dir, git) = repo();
    write_config(
        &git,
        "machine_id = \"laptop\"\ndiscovery = \"static\"\n\
         [[peers]]\nname = \"desktop\"\nurl = \"ssh://me@desktop.local/code/proj\"\n",
    );

    let config = Config::load(&git).unwrap();

    assert_eq!(config.machine_id_or_default().unwrap(), "laptop");
    assert_eq!(config.discovery, Discovery::Static);
    assert_eq!(config.peers.len(), 1);
}

#[test]
fn bad_config_error_names_the_file() {
    let (_dir, git) = repo();
    write_config(&git, "poll_interval_secs = \"soon\"\n");

    let err = format!("{:#}", Config::load(&git).unwrap_err());

    let path = Config::path(&git).unwrap();
    assert!(err.contains(path.to_str().unwrap()), "{err}");
}

#[test]
fn unsaved_changes_tracks_working_tree_without_snapshotting() {
    let (dir, git) = repo();
    assert!(has_unsaved_changes(&git, ID).unwrap(), "no snapshot yet");
    assert!(
        git.try_run(&["rev-parse", "--verify", "-q", &wip_ref(ID)])
            .unwrap()
            .is_none(),
        "checking must not create a snapshot"
    );

    snapshot(&git, ID).unwrap();
    assert!(!has_unsaved_changes(&git, ID).unwrap());

    write(dir.path(), "a.txt", "edited\n");
    assert!(has_unsaved_changes(&git, ID).unwrap());
}

#[test]
fn status_reports_own_and_other_snapshots() {
    let (dir, git) = repo();
    write(dir.path(), "a.txt", "edited\n");
    snapshot(&git, ID).unwrap();
    // 模拟已把另一台机器的快照拉取到本仓库。
    snapshot(&git, "desktop").unwrap();
    write(dir.path(), "a.txt", "edited again\n");

    let status = Status::collect(&git, ID, Config::default()).unwrap();

    assert_eq!(status.branch.as_deref(), Some("main"));
    assert!(status.head.is_some());
    assert!(!status.config_found);
    assert_eq!(status.snapshot.as_ref().unwrap().branch, "main");
    assert!(status.unsaved_changes);
    assert_eq!(status.other_snapshots.len(), 1);
    assert_eq!(status.other_snapshots[0].0, "desktop");

    let text = plain(&status.to_string());
    assert!(text.contains("testbox（本机）"), "{text}");
    assert!(text.contains("有新改动"), "{text}");
    assert!(text.contains("desktop"), "{text}");
}

#[test]
fn status_in_fresh_repo() {
    let (_dir, git) = common::empty_repo();

    let status = Status::collect(&git, ID, Config::default()).unwrap();
    let text = plain(&status.to_string());

    assert!(text.contains("还没有提交"), "{text}");
    assert!(text.contains("快照  暂无"), "{text}");
}

#[test]
fn brief_status_shows_the_same_machines() {
    let (dir, git) = repo();
    snapshot(&git, ID).unwrap();
    write(dir.path(), "a.txt", "theirs\n");
    snapshot(&git, "desktop").unwrap();
    let head = git.run(&["rev-parse", "HEAD"]).unwrap();
    let branch = "refs/gitsync-peers/desktop/heads/main";
    git.run(&["update-ref", branch, &head]).unwrap();
    write(dir.path(), "a.txt", "ours\n");

    let machines = |status: &Status| -> Vec<_> {
        let machines = status.machines();
        machines
            .iter()
            .map(|m| (m.name.to_string(), m.text().to_string()))
            .collect()
    };
    let full = Status::collect(&git, ID, Config::default()).unwrap();
    let brief = Status::brief(&git, ID, Config::default()).unwrap();
    assert_eq!(machines(&full).len(), 1);
    assert_eq!(machines(&full), machines(&brief));
    assert_eq!(full.branch, brief.branch);

    // 每次都重新检查，不沿用上一次的结果。
    write(dir.path(), "a.txt", "theirs\n");
    let later = Status::brief(&git, ID, Config::default()).unwrap();
    assert_ne!(machines(&later), machines(&brief));
}

#[test]
fn peer_fetch_error_replaces_in_sync_only_while_watch_runs() {
    use gitsync::lock::ProcessLock;
    use gitsync::ui::Tone;
    use std::fs;

    let (dir, git) = repo();
    write(dir.path(), "a.txt", "same\n");
    snapshot(&git, ID).unwrap();
    snapshot(&git, "desktop").unwrap();
    let head = git.run(&["rev-parse", "HEAD"]).unwrap();
    git.run(&["update-ref", "refs/gitsync-peers/desktop/heads/main", &head])
        .unwrap();

    let git_dir = git.git_dir().unwrap();
    let err_line = "连不上（100.100.191.79:28322）：连接超时，请检查对方的 gitsync 和防火墙";
    fs::write(
        git_dir.join("gitsync-peers.toml"),
        format!("desktop = \"{err_line}\"\n"),
    )
    .unwrap();

    // watch 未运行时忽略残留的错误文件，仍按快照显示“已同步”。
    let stopped = Status::brief(&git, ID, Config::default()).unwrap();
    let desktop = stopped.machines().into_iter().find(|m| m.name == "desktop").unwrap();
    assert_eq!(desktop.tone, Tone::Good);
    assert_eq!(desktop.text(), "已同步");

    // watch 运行中时显示“连不上”，不再误显示“已同步”。
    let _lock = ProcessLock::acquire(&git_dir, "watch").unwrap().unwrap();
    let running = Status::brief(&git, ID, Config::default()).unwrap();
    let desktop = running.machines().into_iter().find(|m| m.name == "desktop").unwrap();
    assert_eq!(desktop.tone, Tone::Warn);
    assert_eq!(desktop.text(), err_line);

    // 本机有新改动且连不上对方时，同时说明本机有新改动。
    let desktop_snap = git.rev("refs/gitsync/desktop/wip").unwrap().unwrap();
    git.run(&["update-ref", "refs/gitsync-state/desktop/base", &desktop_snap])
        .unwrap();
    write(dir.path(), "a.txt", "ours\n");
    snapshot(&git, ID).unwrap();
    let ours = Status::brief(&git, ID, Config::default()).unwrap();
    let desktop = ours.machines().into_iter().find(|m| m.name == "desktop").unwrap();
    assert_eq!(desktop.tone, Tone::Warn);
    assert_eq!(desktop.text(), format!("{err_line}；本机有新改动"));

    // 本地已有冲突时，不被“连不上”遮盖（仍需要 gitsync resolve）。
    git.run(&["update-ref", "-d", "refs/gitsync-state/desktop/base"])
        .unwrap();
    let conflict = Status::brief(&git, ID, Config::default()).unwrap();
    let desktop = conflict
        .machines()
        .into_iter()
        .find(|m| m.name == "desktop")
        .unwrap();
    assert_eq!(desktop.tone, Tone::Bad);
    assert!(desktop.text().starts_with("冲突："), "{}", desktop.text());
}
