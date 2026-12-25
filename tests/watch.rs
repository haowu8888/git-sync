//! 以进程方式测试 `gitsync watch`：每个仓库一个，以及它的日志文件。

mod common;

use std::fs;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use common::{commit, repo, write, write_config_in};
use gitsync::watch::{is_running, running_pid};

fn gitsync(dir: &std::path::Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_gitsync"));
    cmd.arg("-C").arg(dir).args(args);
    // 本机的密钥和信任列表：不使用用户真实的那一份。
    cmd.env("GITSYNC_CONFIG_DIR", dir.join(".git/test-config"));
    cmd
}

/// 释放时结束子进程，因此测试失败也不会留下运行中的进程。
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "timed out");
        sleep(Duration::from_millis(100));
    }
}

#[test]
fn only_one_watch_per_repo_and_it_can_log_to_a_file() {
    let (dir, git) = repo();
    // 不使用 mDNS：这个测试针对进程，而不是网络。
    write_config_in(
        &dir.path().join(".git/test-config"),
        &git,
        "machine_id = \"tester\"\ndiscovery = \"static\"\n",
    );
    let log = dir.path().join(".git/test-logs/watch.log");
    assert!(!is_running(&git).unwrap());

    let first = gitsync(dir.path(), &["watch", "--log-file", log.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut first = Running(first);
    wait_until(|| fs::read_to_string(&log).is_ok_and(|text| text.contains("已保存快照")));
    assert!(is_running(&git).unwrap());
    assert_eq!(running_pid(&git).unwrap(), Some(first.0.id()));

    let second = gitsync(dir.path(), &["watch"]).output().unwrap();
    assert!(!second.status.success());
    let message = String::from_utf8_lossy(&second.stderr);
    assert!(message.contains("已有 gitsync watch 在运行"), "{message}");

    // 在别的目录也能列出这个仓库。
    let list = Command::new(env!("CARGO_BIN_EXE_gitsync"))
        .arg("list")
        .current_dir(std::env::temp_dir())
        .env("GITSYNC_CONFIG_DIR", dir.path().join(".git/test-config"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&list.stdout);
    let repo = git.run(&["rev-parse", "--show-toplevel"]).unwrap();
    assert!(list.status.success() && text.contains(&repo), "{text}");
    assert!(
        text.contains(" 运行中") && text.contains(" main "),
        "{text}"
    );

    // 日志文件是纯文本（没有终端颜色）。
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("正在监视"), "{text}");
    assert!(!text.contains('\u{1b}'), "{text}");

    // 无论进程以何种方式结束，操作系统都会释放锁。
    first.0.kill().unwrap();
    first.0.wait().unwrap();
    assert!(!is_running(&git).unwrap());
    assert_eq!(running_pid(&git).unwrap(), None);
}

fn kill(pid: u32) {
    let status = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdout(Stdio::null())
            .status()
    } else {
        Command::new("kill").args(["-9", &pid.to_string()]).status()
    };
    assert!(status.unwrap().success());
}

#[test]
fn service_loop_starts_watch_again_when_it_stops() {
    let (dir, git) = repo();
    write_config_in(
        &dir.path().join(".git/test-config"),
        &git,
        "machine_id = \"tester\"\ndiscovery = \"static\"\n",
    );
    let log = dir.path().join(".git/test-logs/service.log");

    let service = gitsync(
        dir.path(),
        &["service", "run", "--log-file", log.to_str().unwrap()],
    )
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap();
    let _service = Running(service);
    let mut first = None;
    wait_until(|| {
        first = running_pid(&git).unwrap();
        first.is_some()
    });

    // watch 被终止；循环会发现、记录日志并启动新的 watch。
    kill(first.unwrap());
    let mut second = None;
    wait_until(|| {
        second = running_pid(&git).unwrap();
        second.is_some_and(|pid| Some(pid) != first)
    });
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("10 秒后重新启动"), "{text}");

    // 结束循环不会结束它启动的 watch：需要清理。
    drop(_service);
    kill(second.unwrap());
}

/// 快照中的一个文件；没有时为 `None`。
fn in_snapshot(git: &gitsync::git::Git, file: &str) -> Option<String> {
    git.run(&["show", &format!("refs/gitsync/tester/wip:{file}")])
        .ok()
}

#[test]
fn ignored_files_and_other_events_do_not_hide_changes() {
    let (dir, git) = repo();
    let config = "machine_id = \"tester\"\ndiscovery = \"static\"\n";
    write_config_in(&dir.path().join(".git/test-config"), &git, config);
    // 被忽略，但已经提交：改动仍然要同步。
    commit(dir.path(), &git, "kept.gen", "1\n");
    commit(dir.path(), &git, ".gitignore", "*.gen\n");
    fs::write(dir.path().join(".git/info/exclude"), "/out\n").unwrap();
    write(dir.path(), "out", "built\n");
    assert!(git.all_ignored(&["./out", "./new.gen"]).unwrap());
    assert!(!git.all_ignored(&["./out", "./kept.gen"]).unwrap());
    assert!(!git.all_ignored(&["./out", "./a.txt"]).unwrap());

    let start = |poll: &str| {
        let args = ["watch", "--debounce-ms", "200", "--poll-secs", poll];
        let child = gitsync(dir.path(), &args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        Running(child.unwrap())
    };
    let running = start("600");
    wait_until(|| in_snapshot(&git, "kept.gen").is_some());
    sleep(Duration::from_secs(1)); // 开始监视
    write(dir.path(), "kept.gen", "2\n");
    wait_until(|| in_snapshot(&git, "kept.gen").as_deref() == Some("2"));
    drop(running);

    // 不再忽略 `out`：没有相关的文件事件，只有定时检查能发现；
    // `.git` 中不断有别的写入，也不能推迟它。
    let _running = start("2");
    wait_until(|| is_running(&git).unwrap());
    sleep(Duration::from_secs(1));
    assert_eq!(in_snapshot(&git, "out"), None);
    fs::write(dir.path().join(".git/info/exclude"), "").unwrap();
    let mut n = 0;
    wait_until(|| {
        n += 1;
        fs::write(dir.path().join(".git/noise"), n.to_string()).unwrap();
        in_snapshot(&git, "out").is_some()
    });
}
