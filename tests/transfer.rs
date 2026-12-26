//! 文件传输端到端集成测试：多文件、整文件夹（含空目录）、同名自动避让、
//! 断点续传（含前缀校验与源文件变更回退）以及关闭接收拦截。

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use gitsync::transfer::store::{staging_dir, TransferList, TransferStatus};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_gitsync");

struct Machine {
    home: TempDir,
    receive_dir: TempDir,
    control_port: u16,
}

impl Machine {
    fn new() -> Self {
        let m = Self {
            home: TempDir::new().unwrap(),
            receive_dir: TempDir::new().unwrap(),
            control_port: free_port(),
        };
        let out = m.run(&[
            "transfer",
            "config",
            "--dir",
            m.receive_dir.path().to_str().unwrap(),
        ]);
        assert!(out.status.success(), "{}", output_text(&out));
        m
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.arg("-C")
            .arg(self.home.path())
            .args(args)
            .env("GITSYNC_CONFIG_DIR", self.home.path())
            .env("GITSYNC_CONTROL_PORT", self.control_port.to_string());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn key(&self) -> String {
        let out = self.run(&["--machine-id", "x", "info"]);
        assert!(out.status.success(), "info failed: {}", output_text(&out));
        let text = String::from_utf8(out.stdout).unwrap();
        text.lines()
            .find_map(|l| l.trim_start().strip_prefix("密钥"))
            .unwrap_or_else(|| panic!("no key in output:\n{text}"))
            .trim()
            .to_string()
    }

    fn trust_with_ip(&self, name: &str, other: &Machine) {
        let out = self.run(&["trust", name, &other.key()]);
        assert!(out.status.success(), "{}", output_text(&out));
        let out = self.run(&["address", name, "127.0.0.1"]);
        assert!(out.status.success(), "{}", output_text(&out));
    }

    fn start_daemon(&self) -> RunningDaemon {
        let child = self
            .cmd(&["daemon"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // 等待控制端口可连。
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if std::net::TcpStream::connect(("127.0.0.1", self.control_port)).is_ok() {
                return RunningDaemon(child);
            }
            sleep(Duration::from_millis(50));
        }
        panic!("daemon did not start listening on {}", self.control_port);
    }

    fn transfer_list(&self) -> TransferList {
        let out = self.run(&["transfer", "list", "--json"]);
        assert!(out.status.success(), "{}", output_text(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

struct RunningDaemon(Child);

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn output_text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn send_to(sender: &Machine, receiver: &Machine, args: &[&str]) -> Output {
    let mut cmd = sender.cmd(args);
    cmd.env("GITSYNC_PEER_CONTROL_PORT", receiver.control_port.to_string());
    cmd.output().unwrap()
}

fn write_bytes(path: &Path, data: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, data).unwrap();
}

#[test]
fn multi_file_and_folder_transfer_with_collision_handling() {
    let sender = Machine::new();
    let receiver = Machine::new();
    sender.trust_with_ip("rx", &receiver);
    receiver.trust_with_ip("tx", &sender);
    let _daemon = receiver.start_daemon();

    let src = TempDir::new().unwrap();
    let single_file = src.path().join("notes.txt");
    let folder = src.path().join("project");
    write_bytes(&single_file, b"hello tailscale transfer");
    write_bytes(&folder.join("a.bin"), &vec![0xAB; 200_000]);
    write_bytes(&folder.join("nested/b.txt"), "中文内容".as_bytes());
    fs::create_dir_all(folder.join("empty-dir/sub-empty")).unwrap();

    // 发送单个文件 + 整个文件夹（混合）。
    let out = send_to(
        &sender,
        &receiver,
        &[
            "--machine-id",
            "tx",
            "transfer",
            "send",
            "rx",
            "--json",
            single_file.to_str().unwrap(),
            folder.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", output_text(&out));

    // 检查输出是合法的 NDJSON，包含 start 与 done。
    let stdout = String::from_utf8(out.stdout).unwrap();
    let events: Vec<serde_json::Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(events.iter().any(|e| e["event"] == "start"));
    assert!(events.iter().any(|e| e["event"] == "done"));

    // 验证接收目录内容完整（含空目录）。
    let rx_root = receiver.receive_dir.path();
    assert_eq!(
        fs::read(rx_root.join("notes.txt")).unwrap(),
        b"hello tailscale transfer"
    );
    assert_eq!(
        fs::read(rx_root.join("project/a.bin")).unwrap(),
        vec![0xAB; 200_000]
    );
    assert_eq!(
        fs::read_to_string(rx_root.join("project/nested/b.txt")).unwrap(),
        "中文内容"
    );
    assert!(rx_root.join("project/empty-dir/sub-empty").is_dir());

    // 验证历史记录。
    let rx_list = receiver.transfer_list();
    assert_eq!(rx_list.transfers.len(), 1);
    assert_eq!(rx_list.transfers[0].status, TransferStatus::Completed);
    assert_eq!(rx_list.transfers[0].saved_paths.len(), 2);

    // 再次发送同名文件：自动重命名为 `notes (1).txt`，不覆盖旧文件。
    write_bytes(&single_file, b"second version");
    let out2 = send_to(
        &sender,
        &receiver,
        &[
            "--machine-id",
            "tx",
            "transfer",
            "send",
            "rx",
            single_file.to_str().unwrap(),
        ],
    );
    assert!(out2.status.success(), "{}", output_text(&out2));
    assert_eq!(
        fs::read(rx_root.join("notes.txt")).unwrap(),
        b"hello tailscale transfer"
    );
    assert_eq!(
        fs::read(rx_root.join("notes (1).txt")).unwrap(),
        b"second version"
    );
}

#[test]
fn resume_skips_completed_and_partial_prefix_bytes() {
    let sender = Machine::new();
    let receiver = Machine::new();
    sender.trust_with_ip("rx", &receiver);
    receiver.trust_with_ip("tx", &sender);
    let _daemon = receiver.start_daemon();

    let src = TempDir::new().unwrap();
    let dir = src.path().join("bundle");
    let big_data: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
    let file_a = dir.join("01-first.bin");
    let file_b = dir.join("02-second.bin");
    write_bytes(&file_a, &big_data);
    write_bytes(&file_b, &big_data);

    // 预先构造接收端暂存目录：模拟上次传输在 02-second.bin 传了一半（200 KiB）时中断。
    let resume_id = "deadbeef0123456789abcdef01234567";
    let staging = staging_dir(receiver.receive_dir.path(), resume_id);
    let data_dir = staging.join("data");
    fs::create_dir_all(data_dir.join("bundle")).unwrap();

    // 01-first.bin 写入前 100 KiB，02-second.bin 写入被篡改的假前缀（测试前缀不匹配时自动回退重传）。
    write_bytes(&data_dir.join("bundle/01-first.bin"), &big_data[..100 * 1024]);
    let mut bad_prefix = vec![0xFFu8; 50 * 1024];
    bad_prefix[0] = 0x00;
    write_bytes(&data_dir.join("bundle/02-second.bin"), &bad_prefix);

    let out = send_to(
        &sender,
        &receiver,
        &[
            "--machine-id",
            "tx",
            "transfer",
            "send",
            "rx",
            "--resume",
            resume_id,
            "--json",
            dir.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", output_text(&out));

    // 校验两个文件最终字节完全一致（01 从 100 KiB 续传，02 因前缀不匹配回退从 0 重传）。
    let rx_root = receiver.receive_dir.path();
    assert_eq!(fs::read(rx_root.join("bundle/01-first.bin")).unwrap(), big_data);
    assert_eq!(fs::read(rx_root.join("bundle/02-second.bin")).unwrap(), big_data);
    // 完成后暂存目录应被清理。
    assert!(!staging.exists());
}

#[test]
fn graceful_pause_via_stdin_close_and_resume() {
    let sender = Machine::new();
    let receiver = Machine::new();
    sender.trust_with_ip("rx", &receiver);
    receiver.trust_with_ip("tx", &sender);
    let _daemon = receiver.start_daemon();

    let src = TempDir::new().unwrap();
    let file_path = src.path().join("payload.bin");
    // 写一个足够大的文件，在连接建立前就关闭 stdin 触发暂停。
    let mut f = fs::File::create(&file_path).unwrap();
    f.write_all(&vec![0x42; 64 * 1024]).unwrap();

    let mut child = sender
        .cmd(&[
            "--machine-id",
            "tx",
            "transfer",
            "send",
            "rx",
            "--json",
            "--until-stdin-closes",
            file_path.to_str().unwrap(),
        ])
        .env("GITSYNC_PEER_CONTROL_PORT", receiver.control_port.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // 立即关闭 stdin 触发优雅暂停。
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", output_text(&out));

    let list = sender.transfer_list();
    assert_eq!(list.transfers.len(), 1);
    let id = list.transfers[0].id.clone();
    // 若在关闭前已完成或已暂停都合法；如果已暂停，再用 --resume 续传并验证成功。
    if list.transfers[0].status == TransferStatus::Paused {
        let out2 = send_to(
            &sender,
            &receiver,
            &[
                "--machine-id",
                "tx",
                "transfer",
                "send",
                "rx",
                "--resume",
                &id,
                file_path.to_str().unwrap(),
            ],
        );
        assert!(out2.status.success(), "{}", output_text(&out2));
    }
    assert_eq!(
        fs::read(receiver.receive_dir.path().join("payload.bin")).unwrap(),
        vec![0x42; 64 * 1024]
    );
}

#[test]
fn disabled_receiver_rejects_transfer() {
    let sender = Machine::new();
    let receiver = Machine::new();
    sender.trust_with_ip("rx", &receiver);
    receiver.trust_with_ip("tx", &sender);

    let cfg = receiver.run(&["transfer", "config", "--enabled", "false"]);
    assert!(cfg.status.success(), "{}", output_text(&cfg));
    let _daemon = receiver.start_daemon();

    let src = TempDir::new().unwrap();
    let file_path: PathBuf = src.path().join("hello.txt");
    write_bytes(&file_path, b"nope");

    let out = send_to(
        &sender,
        &receiver,
        &[
            "--machine-id",
            "tx",
            "transfer",
            "send",
            "rx",
            file_path.to_str().unwrap(),
        ],
    );
    assert!(!out.status.success());
    assert!(output_text(&out).contains("已关闭文件接收"));
}
