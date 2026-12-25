//! gitsync 传输的端到端测试（DESIGN.md §11）：配对、通过 TLS 拉取，以及两个
//! `gitsync watch` 互相同步。全部在 localhost 上运行，使用静态对端和固定端口：
//! 不需要 ssh 服务端，也不需要 mDNS。每台“机器”都有自己的 GITSYNC_CONFIG_DIR
//! （密钥、信任列表）。

mod common;

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use common::{clone_of, repo, write, write_config_in};
use gitsync::git::Git;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_gitsync");

/// 一台机器：有自己的密钥和信任列表（在 `home` 中）。
struct Machine {
    home: TempDir,
}

impl Machine {
    fn new() -> Self {
        Self {
            home: TempDir::new().unwrap(),
        }
    }

    fn gitsync(&self, dir: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.arg("-C")
            .arg(dir)
            .args(args)
            .env("GITSYNC_CONFIG_DIR", self.home.path());
        cmd
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        self.gitsync(dir, args).output().unwrap()
    }

    fn key(&self) -> String {
        let out = self.run(self.home.path(), &["--machine-id", "x", "info"]);
        let text = String::from_utf8(out.stdout).unwrap();
        text.lines()
            .find_map(|l| l.strip_prefix("密钥"))
            .unwrap()
            .trim()
            .to_string()
    }

    /// 以 `name` 之名信任 `other`。
    fn trust(&self, name: &str, other: &Machine) {
        let out = self.run(self.home.path(), &["trust", name, &other.key()]);
        assert!(out.status.success(), "{}", text(&out));
    }

    fn trust_list(&self) -> String {
        fs::read_to_string(self.home.path().join("trusted_peers.toml")).unwrap_or_default()
    }
}

/// 释放时结束子进程，因此测试失败也不会留下运行中的进程。
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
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
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_until(what: &str, done: impl FnMut() -> bool) {
    wait_until_or_show(what, &[], done)
}

/// 与 [`wait_until`] 相同，超时时会显示这些日志。
fn wait_until_or_show(what: &str, logs: &[&Path], mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        if Instant::now() > deadline {
            let logs: Vec<String> = logs
                .iter()
                .map(|log| fs::read_to_string(log).unwrap_or_default())
                .collect();
            panic!("timed out waiting for {what}\n{}", logs.join("\n---\n"));
        }
        sleep(Duration::from_millis(100));
    }
}

/// 文件文本，以 `\n` 换行（在 Windows 上 git 可能以 `\r\n` 检出文件）；
/// 文件不存在时返回 ""。
fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .replace("\r\n", "\n")
}

fn rev(git: &Git, name: &str) -> Option<String> {
    git.try_run(&["rev-parse", "--verify", "-q", name]).unwrap()
}

fn config(machine: &Machine, git: &Git, text: &str) {
    write_config_in(machine.home.path(), git, text);
}

/// 启动 `gitsync watch` 并等待它开始提供服务。
fn watch(machine: &Machine, dir: &Path) -> (Running, PathBuf) {
    let log = dir.join(".git/test-watch.log");
    let child = machine
        .gitsync(dir, &["watch", "--log-file", log.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let running = Running(child);
    wait_until("watch to serve", || {
        fs::read_to_string(&log).is_ok_and(|t| t.contains("为已配对的机器提供数据"))
    });
    (running, log)
}

/// 启动一个等待中的 `gitsync pair`，返回它和它打印的配对码。
fn wait_for_pairing(machine: &Machine, name: &str, port: u16) -> (Running, String) {
    let mut child = machine
        .gitsync(
            machine.home.path(),
            &["--machine-id", name, "pair", "--port", &port.to_string()],
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let code = loop {
        let line = rx.recv_timeout(Duration::from_secs(20)).expect("a code");
        if let Some(code) = line.strip_prefix("配对码") {
            break code.trim().to_string();
        }
    };
    (Running(child), code)
}

#[test]
fn pairing_by_code_trusts_both_ways() {
    let (desktop, laptop) = (Machine::new(), Machine::new());
    let port = free_port();
    let (mut waiting, code) = wait_for_pairing(&desktop, "desktop", port);

    let host = format!("127.0.0.1:{port}");
    let out = laptop.run(
        laptop.home.path(),
        &["--machine-id", "laptop", "pair", &code, "--host", &host],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("已与 desktop 配对"), "{}", text(&out));
    assert!(waiting.0.wait().unwrap().success());

    // 双方以各自的名字信任对方的真实密钥。
    assert!(laptop.trust_list().contains("machine = \"desktop\""));
    assert!(laptop.trust_list().contains(&desktop.key()));
    assert!(desktop.trust_list().contains("machine = \"laptop\""));
    assert!(desktop.trust_list().contains(&laptop.key()));
    // 加入方记住了用户指定的 IP；等待方只看到回环地址（如同经过代理），不记录。
    assert!(laptop.trust_list().contains("host = \"127.0.0.1\""));
    assert!(!desktop.trust_list().contains("host"));

    // 可以事后设置 IP，但只能针对已配对的机器。
    let home = desktop.home.path();
    let out = desktop.run(home, &["address", "laptop", "100.101.1.2"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(desktop.trust_list().contains("host = \"100.101.1.2\""));
    assert!(desktop.trust_list().contains(&laptop.key()));
    let out = desktop.run(home, &["address", "nobody", "100.101.1.2"]);
    assert!(!out.status.success());

    // 不写机器名就是本机的 IP，显示在列表中，并用于配对提示。
    let list = |args: &[&str]| text(&desktop.run(home, args));
    list(&["address", "100.101.1.9"]);
    let shown = list(&["--machine-id", "desktop", "list"]);
    let own = shown.lines().find(|line| line.contains("desktop（本机）"));
    assert!(
        own.is_some_and(|line| line.contains("100.101.1.9")),
        "{shown}"
    );
    assert!(shown.contains("100.101.1.2"), "{shown}");
    assert!(list(&["address", "nonsense"]).contains("无效"));
}

#[test]
fn pairing_with_a_wrong_code_trusts_nothing() {
    let (desktop, laptop) = (Machine::new(), Machine::new());
    let port = free_port();
    let (mut waiting, code) = wait_for_pairing(&desktop, "desktop", port);
    let wrong = if code == "000-000" {
        "000-001"
    } else {
        "000-000"
    };

    let host = format!("127.0.0.1:{port}");
    let out = laptop.run(
        laptop.home.path(),
        &["--machine-id", "laptop", "pair", wrong, "--host", &host],
    );
    assert!(!out.status.success());
    assert!(text(&out).contains("配对码不一致"), "{}", text(&out));
    // 只允许一次尝试：等待方也放弃了。
    assert!(!waiting.0.wait().unwrap().success());
    assert_eq!(laptop.trust_list(), "");
    assert_eq!(desktop.trust_list(), "");
}

#[test]
fn fetches_over_the_gitsync_transport_and_only_from_paired_machines() {
    let (desk_dir, desk_git) = repo();
    let (lap_dir, lap_git) = clone_of(desk_dir.path());
    let (desktop, laptop) = (Machine::new(), Machine::new());
    desktop.trust("laptop", &laptop);
    laptop.trust("desktop", &desktop);

    let port = free_port();
    config(
        &desktop,
        &desk_git,
        &format!("machine_id = \"desktop\"\ndiscovery = \"static\"\n[serve]\nport = {port}\n"),
    );
    let peer = format!(
        "machine_id = \"laptop\"\ndiscovery = \"static\"\n\
         [[peers]]\nname = \"desktop\"\nurl = \"gitsync://127.0.0.1:{port}\"\n"
    );
    config(&laptop, &lap_git, &peer);
    write(desk_dir.path(), "wip.txt", "unsaved\n");
    // desktop 从第三台机器拉取的内容：绝不对外提供。
    desk_git
        .run(&["update-ref", "refs/gitsync-peers/phone/heads/main", "HEAD"])
        .unwrap();
    let (_watch, _log) = watch(&desktop, desk_dir.path());

    let out = laptop.run(lap_dir.path(), &["fetch"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        rev(&lap_git, "refs/gitsync-peers/desktop/heads/main"),
        rev(&desk_git, "refs/heads/main")
    );
    assert_eq!(
        rev(&lap_git, "refs/gitsync/desktop/wip"),
        rev(&desk_git, "refs/gitsync/desktop/wip")
    );
    assert!(rev(&lap_git, "refs/gitsync/desktop/wip").is_some());

    // 通过同一连接查看服务端提供了什么。
    let repo_id = lap_git
        .run(&["rev-list", "--max-parents=0", "HEAD"])
        .unwrap();
    let ext = |repo: &str| format!("ext::{BIN} connect desktop 127.0.0.1:{port} {repo} %S");
    let ls = Command::new("git")
        .args([
            "-c",
            "protocol.ext.allow=always",
            "ls-remote",
            &ext(&repo_id),
        ])
        .env("GITSYNC_CONFIG_DIR", laptop.home.path())
        .output()
        .unwrap();
    assert!(ls.status.success(), "{}", text(&ls));
    let refs = String::from_utf8_lossy(&ls.stdout);
    assert!(refs.contains("refs/heads/main"), "{refs}");
    assert!(!refs.contains("gitsync-peers"), "{refs}");

    // 其他仓库 id：拒绝，并给出原因。
    let other = Command::new("git")
        .args([
            "-c",
            "protocol.ext.allow=always",
            "ls-remote",
            &ext("abc123"),
        ])
        .env("GITSYNC_CONFIG_DIR", laptop.home.path())
        .output()
        .unwrap();
    assert!(!other.status.success());
    assert!(
        text(&other).contains("没有在此端口同步这个仓库"),
        "{}",
        text(&other)
    );

    // 一台信任 desktop、但 desktop 不信任它的机器。
    let stranger = Machine::new();
    config(&stranger, &lap_git, &peer);
    stranger.trust("desktop", &desktop);
    let out = stranger.run(lap_dir.path(), &["fetch"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("desktop 不信任本机"), "{}", text(&out));

    // 没有与 desktop 配对的机器甚至不会发起连接。
    let unpaired = Machine::new();
    config(&unpaired, &lap_git, &peer);
    let out = unpaired.run(lap_dir.path(), &["fetch"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("未与 desktop 配对"), "{}", text(&out));

    // desktop 的密钥以另一个名字配对：以 "desktop" 身份应答的一方，
    // 必须出示以 "desktop" 之名配对的密钥。
    let confused = Machine::new();
    config(&confused, &lap_git, &peer);
    confused.trust("server", &desktop);
    confused.trust("desktop", &stranger);
    let out = confused.run(lap_dir.path(), &["fetch"]);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("desktop 的密钥与配对时不同"),
        "{}",
        text(&out)
    );
}

/// 测试中的连接都来自回环地址，与代理程序转发来的 Tailscale 连接一样：
/// 按机器登记的 IP 判断，修改后立即生效。
#[test]
fn allow_hosts_limits_who_can_fetch() {
    let (desk_dir, _desk_git) = repo();
    let (lap_dir, lap_git) = clone_of(desk_dir.path());
    let (desktop, laptop) = (Machine::new(), Machine::new());
    desktop.trust("laptop", &laptop);
    laptop.trust("desktop", &desktop);
    let port = free_port();
    let git = Git::new(desk_dir.path());
    let serve =
        format!("machine_id = \"desktop\"\ndiscovery = \"static\"\n[serve]\nport = {port}\n");
    config(&desktop, &git, &serve);
    let peer = format!(
        "machine_id = \"laptop\"\ndiscovery = \"static\"\n[[peers]]\nname = \"desktop\"\nurl = \"gitsync://127.0.0.1:{port}\"\n"
    );
    config(&laptop, &lap_git, &peer);
    let _watch = watch(&desktop, desk_dir.path());
    let allow = |text: &str| fs::write(desktop.home.path().join("config.toml"), text).unwrap();
    let fetch = || laptop.run(lap_dir.path(), &["fetch"]);
    let address = |ip: &str| {
        let out = desktop.run(desk_dir.path(), &["address", "laptop", ip]);
        assert!(out.status.success(), "{}", text(&out));
    };

    assert!(fetch().status.success());

    allow("allow_hosts = [\"100.84.0.7\"]");
    address("100.84.0.8");
    let out = fetch();
    assert!(!out.status.success());
    assert!(text(&out).contains("allow_hosts"), "{}", text(&out));

    address("100.84.0.7");
    let out = fetch();
    assert!(out.status.success(), "{}", text(&out));

    // 写错时拒绝，而不是放行。
    allow("allow_hosts = [\"100.84\"]");
    assert!(!fetch().status.success());
}

/// 配对之后，不需要 mDNS，也不需要配置地址和端口（Tailscale 的用法）。
#[test]
fn paired_address_is_enough_to_fetch() {
    let (desk_dir, desk_git) = repo();
    let (lap_dir, lap_git) = clone_of(desk_dir.path());
    let (desktop, laptop) = (Machine::new(), Machine::new());
    let port = free_port();
    let (mut waiting, code) = wait_for_pairing(&desktop, "desktop", port);
    let host = format!("127.0.0.1:{port}");
    let out = laptop.run(
        laptop.home.path(),
        &["--machine-id", "laptop", "pair", &code, "--host", &host],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(waiting.0.wait().unwrap().success());

    for (machine, git, name) in [
        (&desktop, &desk_git, "desktop"),
        (&laptop, &lap_git, "laptop"),
    ] {
        config(
            machine,
            git,
            &format!("machine_id = \"{name}\"\ndiscovery = \"static\"\n"),
        );
    }
    let (_watch, _log) = watch(&desktop, desk_dir.path());
    let out = laptop.run(lap_dir.path(), &["fetch"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(rev(&lap_git, "refs/gitsync/desktop/wip").is_some());
}

// 轮询间隔设得很长：能及时同步，说明是对端的直接通知在起作用。
#[test]
fn two_watches_sync_over_the_gitsync_transport() {
    let (desk_dir, desk_git) = repo();
    let (lap_dir, lap_git) = clone_of(desk_dir.path());
    let (desktop, laptop) = (Machine::new(), Machine::new());
    desktop.trust("laptop", &laptop);
    laptop.trust("desktop", &desktop);

    let (desk_port, lap_port) = (free_port(), free_port());
    let setup = |me: &str, port: u16, peer: &str, peer_port: u16| {
        format!(
            "machine_id = \"{me}\"\ndiscovery = \"static\"\npoll_interval_secs = 300\n\
             [serve]\nport = {port}\n\
             [[peers]]\nname = \"{peer}\"\nurl = \"gitsync://127.0.0.1:{peer_port}\"\n"
        )
    };
    config(
        &desktop,
        &desk_git,
        &setup("desktop", desk_port, "laptop", lap_port),
    );
    config(
        &laptop,
        &lap_git,
        &setup("laptop", lap_port, "desktop", desk_port),
    );
    let (_desk, desk_log) = watch(&desktop, desk_dir.path());
    let (_lap, lap_log) = watch(&laptop, lap_dir.path());
    let logs = [desk_log.as_path(), lap_log.as_path()];

    write(desk_dir.path(), "a.txt", "edited on the desktop\n");
    wait_until_or_show("the edit to reach the laptop", &logs, || {
        read(&lap_dir.path().join("a.txt")) == "edited on the desktop\n"
    });

    write(lap_dir.path(), "new.txt", "from the laptop\n");
    wait_until_or_show("the new file to reach the desktop", &logs, || {
        read(&desk_dir.path().join("new.txt")) == "from the laptop\n"
    });

    // 分支切换会被跟随，双向都有效，未提交的改动也会一并带过去。
    let branch = |git: &Git| git.run(&["branch", "--show-current"]).unwrap();
    desk_git.run(&["switch", "-q", "-c", "feature"]).unwrap();
    wait_until_or_show("the laptop to follow to feature", &logs, || {
        branch(&lap_git) == "feature"
    });
    write(lap_dir.path(), "a.txt", "edited on feature\n");
    wait_until_or_show("the edit on feature to reach the desktop", &logs, || {
        read(&desk_dir.path().join("a.txt")) == "edited on feature\n"
    });
    lap_git.run(&["switch", "-q", "main"]).unwrap();
    wait_until_or_show("the desktop to follow to main", &logs, || {
        branch(&desk_git) == "main"
    });
    assert_eq!(
        read(&desk_dir.path().join("a.txt")),
        "edited on feature\n",
        "git carries uncommitted edits along; so does following"
    );
}
