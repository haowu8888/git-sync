//! 每台机器一个后台服务：两个目录建立对应关系后，在任意一边启动、停止，另一边跟随。

mod common;

use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use common::{clone_of, repo, write, write_config_in};
use gitsync::git::Git;
use gitsync::lock::ProcessLock;
use gitsync::watch::is_running;
use tempfile::TempDir;

/// 一台机器：自己的数据目录、控制端口和后台服务。
struct Machine {
    home: TempDir,
    port: u16,
    peer_port: u16,
    daemon: Option<Child>,
}

impl Machine {
    fn new(port: u16, peer_port: u16) -> Self {
        Self {
            home: TempDir::new().unwrap(),
            port,
            peer_port,
            daemon: None,
        }
    }

    fn command(&self, dir: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_gitsync"));
        cmd.arg("-C")
            .arg(dir)
            .args(args)
            .env("GITSYNC_CONFIG_DIR", self.home.path())
            .env("GITSYNC_CONTROL_PORT", self.port.to_string())
            .env("GITSYNC_PEER_CONTROL_PORT", self.peer_port.to_string());
        cmd
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        self.command(dir, args).output().unwrap()
    }

    fn ok(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.run(dir, args);
        assert!(out.status.success(), "{args:?}: {}", text(&out));
        text(&out)
    }

    fn key(&self) -> String {
        let out = self.ok(self.home.path(), &["--machine-id", "x", "info"]);
        let key = out.lines().find_map(|l| l.strip_prefix("密钥")).unwrap();
        key.trim().to_string()
    }

    fn trust(&self, name: &str, other: &Machine) {
        self.ok(self.home.path(), &["trust", name, &other.key()]);
        self.ok(self.home.path(), &["address", name, "127.0.0.1"]);
    }

    /// 启动后台服务。必须先于 `link` 和 `start`，否则它们会在
    /// 运行测试的电脑上安装真正的服务。
    fn start_daemon(&mut self) {
        let log = self.home.path().join("logs/gitsync.log");
        // 重新启动时日志中已有之前的记录，因此要数次数。
        let starts = || {
            let text = fs::read_to_string(&log).unwrap_or_default();
            text.matches("后台服务已启动").count()
        };
        let before = starts();
        let child = self
            .command(
                self.home.path(),
                &["daemon", "--log-file", log.to_str().unwrap()],
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        wait_until("the daemon to listen", || starts() > before);
        assert!(ProcessLock::is_held(self.home.path(), "daemon").unwrap());
    }

    fn stop_daemon(&mut self) {
        let Some(mut child) = self.daemon.take() else {
            return;
        };
        // 连同它启动的 watch 一起正常结束。
        let pid = child.id().to_string();
        let _ = if cfg!(windows) {
            Command::new("taskkill")
                .args(["/PID", &pid, "/T", "/F"])
                .status()
        } else {
            Command::new("kill").arg(&pid).status()
        };
        let _ = child.wait();
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop_daemon();
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(Duration::from_millis(100));
    }
}

fn read(dir: &Path, name: &str) -> String {
    let text = fs::read_to_string(dir.join(name)).unwrap_or_default();
    text.replace("\r\n", "\n")
}

#[test]
fn linked_folders_start_and_stop_together() {
    let (desk_dir, desk_git) = repo();
    let (lap_dir, lap_git) = clone_of(desk_dir.path());
    let (a, b) = (free_port(), free_port());
    let (mut desktop, mut laptop) = (Machine::new(a, b), Machine::new(b, a));
    desktop.trust("laptop", &laptop);
    laptop.trust("desktop", &desktop);
    // 两台“机器”在同一台电脑上，因此需要不同的同步端口。
    let (desk_port, lap_port) = (free_port(), free_port());
    for (machine, git, name, port, peer, peer_port) in [
        (
            &desktop, &desk_git, "desktop", desk_port, "laptop", lap_port,
        ),
        (&laptop, &lap_git, "laptop", lap_port, "desktop", desk_port),
    ] {
        write_config_in(
            machine.home.path(),
            git,
            &format!(
                "machine_id = \"{name}\"\ndiscovery = \"static\"\npoll_interval_secs = 1\n\
                 debounce_ms = 100\n[serve]\nport = {port}\n[[peers]]\nname = \"{peer}\"\n\
                 url = \"gitsync://127.0.0.1:{peer_port}\"\n"
            ),
        );
    }
    desktop.start_daemon();
    laptop.start_daemon();
    let desk_path = desk_git.run(&["rev-parse", "--show-toplevel"]).unwrap();
    let both = |want: bool| {
        [&desk_git, &lap_git]
            .iter()
            .all(|git| is_running(git).unwrap() == want)
    };

    // 没有对应关系时，不能操作对方的目录；目录必须是同一个仓库。
    let (other_dir, _other) = repo();
    let out = laptop.run(
        lap_dir.path(),
        &["link", "desktop", other_dir.path().to_str().unwrap()],
    );
    assert!(!out.status.success());
    assert!(text(&out).contains("不是同一个仓库"), "{}", text(&out));
    let out = laptop.run(lap_dir.path(), &["link", "desktop", "code/proj"]);
    assert!(text(&out).contains("完整路径"), "{}", text(&out));
    let out = laptop.run(lap_dir.path(), &["link", "desktop", "D:codeproj"]);
    assert!(text(&out).contains("引号"), "{}", text(&out));
    assert!(both(false));

    // 在一边建立对应关系，两边都开始同步。
    laptop.ok(lap_dir.path(), &["link", "desktop", &desk_path]);
    wait_until("both to sync", || both(true));
    write(lap_dir.path(), "a.txt", "from laptop\n");
    wait_until("the edit to arrive", || {
        read(desk_dir.path(), "a.txt") == "from laptop\n"
    });
    let list = desktop.ok(desk_dir.path(), &["list"]);
    let lap_path = lap_git.run(&["rev-parse", "--show-toplevel"]).unwrap();
    let mut lines = list.lines();
    assert!(
        lines.any(|line| line.contains("laptop") && line.contains(&lap_path)),
        "{list}"
    );
    // 桌面应用读取的 JSON。
    let json = || -> serde_json::Value {
        let text = desktop.ok(desk_dir.path(), &["list", "--json"]);
        serde_json::from_str(&text).unwrap()
    };
    let found = json();
    let folder = &found["folders"][0];
    assert_eq!(found["paired"][0]["name"], "laptop", "{found}");
    assert_eq!(folder["enabled"], true, "{found}");
    assert_eq!(
        (&folder["tone"], &folder["state"]),
        (&"good".into(), &"运行中".into())
    );
    assert_eq!(folder["machines"][0]["path"], lap_path.as_str(), "{found}");

    // 从任意一边停止、启动。
    laptop.ok(lap_dir.path(), &["stop"]);
    wait_until("both to stop", || both(false));
    let folder = &json()["folders"][0];
    assert_eq!(
        (&folder["enabled"], &folder["tone"], &folder["state"]),
        (&false.into(), &"off".into(), &"已停止".into())
    );
    assert_eq!(
        (&folder["machines"][0]["tone"], &folder["machines"][0]["state"]),
        (&"off".into(), &"已停止".into()),
        "{folder}"
    );

    // 已停止的目录在本地继续改动文件时，list 中的对端状态保持“已停止”，不随本地改动跳变。
    write(desk_dir.path(), "local_while_stopped.txt", "only local\n");
    let folder = &json()["folders"][0];
    assert_eq!(
        (&folder["tone"], &folder["state"]),
        (&"off".into(), &"已停止".into()),
        "{folder}"
    );
    assert_eq!(
        (&folder["machines"][0]["tone"], &folder["machines"][0]["state"]),
        (&"off".into(), &"已停止".into()),
        "{folder}"
    );
    fs::remove_file(desk_dir.path().join("local_while_stopped.txt")).unwrap();

    desktop.ok(desk_dir.path(), &["repo", "start"]);
    wait_until("both to start again", || both(true));

    // 修改仓库的配置后自动生效。
    let before = gitsync::watch::running_pid(&lap_git).unwrap();
    let config = gitsync::config::Config::path_in(laptop.home.path(), &lap_git).unwrap();
    let old = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("follow_branch = false\n{old}")).unwrap();
    wait_until("laptop to use the new config", || {
        let pid = gitsync::watch::running_pid(&lap_git).unwrap();
        pid.is_some() && pid != before
    });

    // 后台服务重新启动后自动恢复，不需要任何命令。
    laptop.stop_daemon();
    wait_until("laptop to stop", || !is_running(&lap_git).unwrap());
    laptop.start_daemon();
    wait_until("laptop to resume", || is_running(&lap_git).unwrap());

    // 对方可以被设为不接受远程操作；本机仍会停止，并报告对方没有停止。
    fs::write(
        desktop.home.path().join("config.toml"),
        "remote_control = false",
    )
    .unwrap();
    let out = laptop.run(lap_dir.path(), &["repo", "stop"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("remote_control"), "{}", text(&out));
    wait_until("laptop to stop", || !is_running(&lap_git).unwrap());
    assert!(is_running(&desk_git).unwrap());
    fs::remove_file(desktop.home.path().join("config.toml")).unwrap();

    // 移除：两边都停止，之后不能再操作对方的目录；文件都保留。
    laptop.ok(lap_dir.path(), &["remove"]);
    wait_until("both to stop", || both(false));
    let folders = fs::read_to_string(desktop.home.path().join("folders.toml")).unwrap();
    assert!(!folders.contains("laptop"), "{folders}");
    let list = laptop.ok(laptop.home.path(), &["list"]);
    assert!(!list.contains(&lap_path), "{list}");
    assert_eq!(read(lap_dir.path(), "a.txt"), "from laptop\n");
    assert!(!laptop.run(lap_dir.path(), &["remove"]).status.success());
}

#[test]
fn a_missing_folder_does_not_stop_the_others() {
    let (dir, git) = repo();
    let mut machine = Machine::new(free_port(), free_port());
    write_config_in(machine.home.path(), &git, "discovery = \"static\"\n");
    let path = git.run(&["rev-parse", "--show-toplevel"]).unwrap();
    fs::write(
        machine.home.path().join("folders.toml"),
        format!(
            "[[folder]]\npath = \"/no/such/folder\"\nenabled = true\n\
             [[folder]]\npath = \"{path}\"\nenabled = true\n"
        ),
    )
    .unwrap();
    machine.start_daemon();
    wait_until("the existing folder to sync", || {
        is_running(&Git::new(dir.path())).unwrap()
    });
    let log = fs::read_to_string(machine.home.path().join("logs/gitsync.log")).unwrap();
    assert!(log.contains("/no/such/folder"), "{log}");
}

/// 没有权限读取的目录会说明原因，允许之后自动开始同步。
#[cfg(unix)]
#[test]
fn a_folder_without_permission_says_so_and_recovers() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, git) = repo();
    let mut machine = Machine::new(free_port(), free_port());
    let config = format!("discovery = \"static\"\n[serve]\nport = {}\n", free_port());
    write_config_in(machine.home.path(), &git, &config);
    let path = git.run(&["rev-parse", "--show-toplevel"]).unwrap();
    let allow = |mode| fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    machine.start_daemon();
    allow(0o000);
    let folders = format!("[[folder]]\nid = 1\npath = \"{path}\"\nenabled = true\n");
    fs::write(machine.home.path().join("folders.toml"), folders).unwrap();
    let waiting = machine.home.path().join("gitsync-daemon.waiting");
    let is_waiting = || fs::read_to_string(&waiting).is_ok_and(|text| text.contains(&path));
    wait_until("the daemon to notice", is_waiting);
    allow(0o755);
    let status = machine.ok(dir.path(), &["status"]);
    let expected = ["等待授权", "没有权限"];
    assert!(
        expected.iter().any(|text| status.contains(text)),
        "{status}"
    );
    // `start` 会一直等到真正开始。
    let started = machine.ok(dir.path(), &["start"]);
    assert!(started.contains("已开始同步"), "{started}");
    assert!(is_running(&git).unwrap());
    assert!(!is_waiting());
}

/// 对方同时只接受几个连接，目录很多时也要全部通知到。目录都不存在，不会真的同步。
#[test]
fn many_folders_stop_on_both_sides() {
    let (one, two) = (free_port(), free_port());
    let laptop = Machine::new(one, two);
    let mut desktop = Machine::new(two, one);
    laptop.trust("desktop", &desktop);
    desktop.trust("laptop", &laptop);
    let list = |ours: &str, theirs: &str, machine: &str| -> String {
        let folder = |id| {
            format!(
                "[[folder]]\nid = {id}\npath = \"/none/{ours}/{id}\"\nenabled = true\n\
                 [[folder.link]]\nmachine = \"{machine}\"\npath = \"/none/{theirs}/{id}\"\n"
            )
        };
        (1..=30).map(folder).collect()
    };
    let file = |machine: &Machine| machine.home.path().join("folders.toml");
    fs::write(file(&laptop), list("laptop", "desktop", "desktop")).unwrap();
    fs::write(file(&desktop), list("desktop", "laptop", "laptop")).unwrap();
    desktop.start_daemon();

    let out = laptop.ok(laptop.home.path(), &["stop"]);
    assert_eq!(out.matches("desktop：已停止").count(), 30, "{out}");
    for machine in [&laptop, &desktop] {
        let folders = fs::read_to_string(file(machine)).unwrap();
        assert_eq!(folders.matches("enabled = false").count(), 30, "{folders}");
    }
}

/// Windows 用停止文件代替 SIGTERM；后台服务意外结束时，watch 也会自己结束。
#[test]
fn the_daemon_stops_when_asked_and_leaves_nothing_behind() {
    let (dir, git) = repo();
    let mut machine = Machine::new(free_port(), free_port());
    let port = free_port();
    // 名字和 GitHub 的 macOS 构建机器一样长。
    let name = "iad20-fs998_b3f9ba47-ef6b-4a80-b56c-5041a9b84ffc-8FDFAAD0B9BD.local";
    let config =
        format!("machine_id = \"{name}\"\ndiscovery = \"static\"\n[serve]\nport = {port}\n");
    write_config_in(machine.home.path(), &git, &config);
    machine.start_daemon();
    machine.ok(dir.path(), &["start", "."]);
    assert!(is_running(&git).unwrap());
    assert!(gitsync::daemon::ask_to_stop(machine.home.path()).unwrap());
    assert!(!is_running(&git).unwrap());
    machine.stop_daemon();

    machine.start_daemon();
    wait_until("the folder to sync again", || is_running(&git).unwrap());
    let mut daemon = machine.daemon.take().unwrap();
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    wait_until("the orphan to end", || !is_running(&git).unwrap());
}

#[test]
fn folders_are_managed_by_number() {
    let (first_dir, first) = repo();
    let (second_dir, second) = clone_of(first_dir.path());
    let (their_dir, theirs) = clone_of(first_dir.path());
    let (port, peer_port) = (free_port(), free_port());
    let mut laptop = Machine::new(port, peer_port);
    let mut desktop = Machine::new(peer_port, port);
    laptop.trust("desktop", &desktop);
    desktop.trust("laptop", &laptop);
    for (machine, git, name) in [
        (&laptop, &first, "laptop"),
        (&laptop, &second, "laptop"),
        (&desktop, &theirs, "desktop"),
    ] {
        let config = format!(
            "machine_id = \"{name}\"\ndiscovery = \"static\"\n[serve]\nport = {}\n",
            free_port()
        );
        write_config_in(machine.home.path(), git, &config);
    }
    laptop.start_daemon();
    desktop.start_daemon();
    let running = |git: &Git| is_running(git).unwrap();
    // 编号命令可以在任何目录运行。
    let anywhere = TempDir::new().unwrap();
    let run = |args: &[&str]| laptop.ok(anywhere.path(), args);
    let fails = |args: &[&str], why: &str| {
        let out = laptop.run(anywhere.path(), args);
        assert!(
            !out.status.success() && text(&out).contains(why),
            "{}",
            text(&out)
        );
    };

    fails(&["start"], "还没有同步目录");
    laptop.ok(first_dir.path(), &["start", "."]);
    let started = laptop.ok(second_dir.path(), &["start"]);
    assert!(started.contains("gitsync start ."), "{started}");
    assert!(!running(&second), "a folder is only added when asked");
    laptop.ok(second_dir.path(), &["start", "."]);
    // 命令返回时已经真正启动或停止，不需要等待。
    assert!(running(&first) && running(&second));

    run(&["stop", "2"]);
    assert!(running(&first) && !running(&second));
    fails(&["stop", "1", "9"], "没有编号 9");
    assert!(running(&first), "nothing happens if one number is wrong");
    run(&["repo", "start", "2"]);
    assert!(running(&second), "the old spelling works too");
    run(&["stop", "2"]);
    assert!(!running(&second));
    run(&["start", "2"]);

    // 不写编号就是全部；在列表中的任何目录里运行也一样。
    laptop.ok(first_dir.path(), &["stop"]);
    assert!(!running(&first) && !running(&second));
    run(&["start"]);
    assert!(running(&first) && running(&second));

    // 只配对了一台机器，不用写机器名。
    fails(&["link", "1"], "缺少对方目录");
    run(&["link", "1", their_dir.path().to_str().unwrap()]);
    wait_until("the linked folder to sync", || running(&theirs));
    run(&["unlink", "1"]);
    wait_until("both to stop", || !running(&first) && !running(&theirs));
    fails(&["unlink", "1"], "未关联");

    // 目录已删除时也能移除；其余目录的编号不变。
    // Windows 不能删除仍被占用的目录，而刚停止的 watch 和它的 git 可能还没有完全退出。
    wait_until("the folder to be deleted", || {
        let _ = fs::remove_dir_all(first_dir.path());
        !first_dir.path().exists()
    });
    assert!(run(&["list"]).contains("目录不存在"));
    let found: serde_json::Value = serde_json::from_str(&run(&["list", "--json"])).unwrap();
    assert_eq!(found["folders"][0]["state"], "目录不存在", "{found}");
    assert_eq!(found["folders"][0]["enabled"], false, "{found}");
    fails(&["start", "1"], "目录不存在");
    run(&["stop", "2"]);
    fails(&["start", "1", "2"], "目录不存在");
    assert!(running(&second), "the others start all the same");
    run(&["remove", "1"]);
    let list = run(&["list"]);
    assert!(
        !list.contains("目录不存在") && list.contains(" 2 "),
        "{list}"
    );
    laptop.run(anywhere.path(), &["remove"]);
    assert!(running(&second), "remove never means everything by itself");
    run(&["remove", "all"]);
    assert!(!running(&second));
    assert!(run(&["list"]).contains("暂无"));
    assert!(second_dir.path().join(".git").exists());
}

#[test]
fn cross_network_peer_discovers_fallback_port_via_daemon() {
    let laptop_port = free_port();
    let desktop_port = free_port();
    let mut laptop = Machine::new(laptop_port, desktop_port);
    let mut desktop = Machine::new(desktop_port, laptop_port);
    laptop.trust("desktop", &desktop);
    desktop.trust("laptop", &laptop);

    let (laptop_dir, laptop_git) = repo();
    let (desktop_dir, desktop_git) = clone_of(laptop_dir.path());
    let custom_port = free_port();

    // 模拟跨网络（关闭 mDNS），且 desktop 使用非默认端口（如同默认端口被 Windows 保留后回退）。
    write_config_in(
        laptop.home.path(),
        &laptop_git,
        "machine_id = \"laptop\"\ndiscovery = \"static\"\npoll_interval_secs = 1\ndebounce_ms = 50\n",
    );
    write_config_in(
        desktop.home.path(),
        &desktop_git,
        &format!(
            "machine_id = \"desktop\"\ndiscovery = \"static\"\npoll_interval_secs = 1\ndebounce_ms = 50\n[serve]\nport = {custom_port}\n"
        ),
    );

    laptop.start_daemon();
    desktop.start_daemon();

    laptop.ok(
        laptop_dir.path(),
        &["link", "desktop", desktop_dir.path().to_str().unwrap()],
    );
    wait_until("both watches running", || {
        is_running(&laptop_git).unwrap() && is_running(&desktop_git).unwrap()
    });

    write(desktop_dir.path(), "from_desktop.txt", "hello via daemon port query\n");
    wait_until("laptop pulls change from desktop non-default port", || {
        fs::read_to_string(laptop_dir.path().join("from_desktop.txt"))
            .map(|s| s.replace("\r\n", "\n"))
            .unwrap_or_default()
            == "hello via daemon port query\n"
    });
}

#[test]
fn two_clones_of_same_repo_sync_independently_without_crossing_ports() {
    let laptop_port = free_port();
    let desktop_port = free_port();
    let mut laptop = Machine::new(laptop_port, desktop_port);
    let mut desktop = Machine::new(desktop_port, laptop_port);
    laptop.trust("desktop", &desktop);
    desktop.trust("laptop", &laptop);

    let (origin_dir, _) = repo();
    let (laptop_a_dir, laptop_a_git) = clone_of(origin_dir.path());
    let (laptop_b_dir, laptop_b_git) = clone_of(origin_dir.path());
    let (desktop_a_dir, desktop_a_git) = clone_of(origin_dir.path());
    let (desktop_b_dir, desktop_b_git) = clone_of(origin_dir.path());

    // 让两个副本分别切到不同分支，验证彼此不会串端口或串分支。
    for git in [&laptop_b_git, &desktop_b_git] {
        git.run(&["checkout", "-q", "-b", "branch-b"]).unwrap();
    }

    for git in [&laptop_a_git, &laptop_b_git] {
        write_config_in(
            laptop.home.path(),
            git,
            "machine_id = \"laptop\"\ndiscovery = \"static\"\npoll_interval_secs = 1\ndebounce_ms = 50\n",
        );
    }
    for git in [&desktop_a_git, &desktop_b_git] {
        write_config_in(
            desktop.home.path(),
            git,
            "machine_id = \"desktop\"\ndiscovery = \"static\"\npoll_interval_secs = 1\ndebounce_ms = 50\n",
        );
    }

    laptop.start_daemon();
    desktop.start_daemon();

    laptop.ok(
        laptop_a_dir.path(),
        &["link", "desktop", desktop_a_dir.path().to_str().unwrap()],
    );
    laptop.ok(
        laptop_b_dir.path(),
        &["link", "desktop", desktop_b_dir.path().to_str().unwrap()],
    );
    wait_until("all four watches running", || {
        is_running(&laptop_a_git).unwrap()
            && is_running(&laptop_b_git).unwrap()
            && is_running(&desktop_a_git).unwrap()
            && is_running(&desktop_b_git).unwrap()
    });

    write(desktop_a_dir.path(), "only_a.txt", "from desktop A\n");
    write(desktop_b_dir.path(), "only_b.txt", "from desktop B\n");
    wait_until("laptop A and B each receive their own clone's file", || {
        fs::read_to_string(laptop_a_dir.path().join("only_a.txt"))
            .map(|s| s.replace("\r\n", "\n"))
            .unwrap_or_default()
            == "from desktop A\n"
            && fs::read_to_string(laptop_b_dir.path().join("only_b.txt"))
                .map(|s| s.replace("\r\n", "\n"))
                .unwrap_or_default()
                == "from desktop B\n"
    });
    assert!(!laptop_a_dir.path().join("only_b.txt").exists());
    assert!(!laptop_b_dir.path().join("only_a.txt").exists());

    write(laptop_b_dir.path(), "reply_b.txt", "from laptop B\n");
    wait_until("desktop B receives reply from laptop B", || {
        fs::read_to_string(desktop_b_dir.path().join("reply_b.txt"))
            .map(|s| s.replace("\r\n", "\n"))
            .unwrap_or_default()
            == "from laptop B\n"
    });
    assert!(!desktop_a_dir.path().join("reply_b.txt").exists());
}

#[test]
fn git_worktree_cannot_sync_simultaneously_with_main_repo() {
    let laptop_port = free_port();
    let mut laptop = Machine::new(laptop_port, free_port());
    let (main_dir, main_git) = repo();
    let wt_parent = TempDir::new().unwrap();
    let wt_dir = wt_parent.path().join("wt");
    main_git
        .run(&["worktree", "add", "-q", "-b", "wt-branch", wt_dir.to_str().unwrap()])
        .unwrap();

    laptop.start_daemon();
    laptop.ok(main_dir.path(), &["start", "."]);
    wait_until("main repo running", || is_running(&main_git).unwrap());

    let out = laptop.run(&wt_dir, &["start", "."]);
    assert!(
        !out.status.success() && text(&out).contains("git worktree"),
        "expected worktree conflict error, got: {}",
        text(&out)
    );
}
