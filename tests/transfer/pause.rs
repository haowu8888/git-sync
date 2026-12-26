use super::*;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

const PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

fn start_send(sender: &Machine, receiver: &Machine, path: &Path) -> Child {
    sender
        .cmd(&[
            "--machine-id",
            "tx",
            "transfer",
            "send",
            "rx",
            "--json",
            "--until-stdin-closes",
        ])
        .arg(path)
        .env(
            "GITSYNC_PEER_CONTROL_PORT",
            receiver.control_port.to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn interrupt_active_send(mut child: Child, pause: bool) {
    let mut interrupted = false;
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let event: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
        if interrupted || event["event"] != "progress" || event["transferred_bytes"] == 0 {
            continue;
        }
        interrupted = true;
        if pause {
            drop(child.stdin.take());
        } else {
            child.kill().unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(interrupted, "no live progress: {}", output_text(&out));
    assert_eq!(out.status.success(), pause, "{}", output_text(&out));
}

fn interrupted_record(machine: &Machine) -> gitsync::transfer::TransferRecord {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let list = machine.transfer_list();
        let record = &list.transfers[0];
        if record.status != TransferStatus::Running {
            assert_eq!(record.status, TransferStatus::Paused, "{record:?}");
            return record.clone();
        }
        assert!(Instant::now() < deadline, "{record:?}");
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn pause_during_payload_preserves_exact_progress_and_resumes() {
    let sender = Machine::new();
    let receiver = Machine::new();
    sender.trust_with_ip("rx", &receiver);
    receiver.trust_with_ip("tx", &sender);
    let _daemon = receiver.start_daemon();
    let src = TempDir::new().unwrap();
    let path = src.path().join("payload.bin");
    let data = vec![0x42; PAYLOAD_BYTES];
    write_bytes(&path, &data);

    interrupt_active_send(start_send(&sender, &receiver, &path), true);
    let tx = interrupted_record(&sender);
    let rx = interrupted_record(&receiver);
    assert_eq!(tx.error, None);
    assert_eq!(rx.error, None);
    assert!(rx.transferred_bytes > 0 && rx.transferred_bytes < rx.total_bytes);
    assert_eq!(tx.transferred_bytes, rx.transferred_bytes);
    let part = staging_dir(receiver.receive_dir.path(), &rx.id).join("data/payload.bin");
    assert_eq!(fs::metadata(part).unwrap().len(), rx.transferred_bytes);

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
            &tx.id,
            path.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", output_text(&out));
    assert_eq!(
        fs::read(receiver.receive_dir.path().join("payload.bin")).unwrap(),
        data
    );
}

#[test]
fn unexpected_disconnect_keeps_error() {
    let sender = Machine::new();
    let receiver = Machine::new();
    sender.trust_with_ip("rx", &receiver);
    receiver.trust_with_ip("tx", &sender);
    let _daemon = receiver.start_daemon();
    let src = TempDir::new().unwrap();
    let path = src.path().join("payload.bin");
    write_bytes(&path, &vec![0x42; PAYLOAD_BYTES]);
    interrupt_active_send(start_send(&sender, &receiver, &path), false);
    assert!(interrupted_record(&receiver).error.is_some());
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
        .env(
            "GITSYNC_PEER_CONTROL_PORT",
            receiver.control_port.to_string(),
        )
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
