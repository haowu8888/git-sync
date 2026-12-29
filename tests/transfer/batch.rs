use super::*;

#[test]
fn small_file_batches_keep_contents_and_cross_large_file_boundaries() {
    const COUNT: usize = 204;
    const LARGE: usize = 140;
    const FIRST_BATCH: usize = 64;
    const FIRST_BATCH_BYTES: usize = FIRST_BATCH * (FIRST_BATCH - 1) / 2;
    let sender = Machine::new();
    let receiver = Machine::new();
    sender.trust_with_ip("rx", &receiver);
    receiver.trust_with_ip("tx", &sender);
    let _daemon = receiver.start_daemon();
    let src = TempDir::new().unwrap();
    let root = src.path().join("batch");
    for i in 0..COUNT {
        let size = if i == LARGE { 100_000 } else { i };
        write_bytes(&root.join(format!("{i:03}.dat")), &vec![i as u8; size]);
    }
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
            root.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", output_text(&out));
    let events: Vec<serde_json::Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(events.iter().any(|ev| ev["event"] == "preparing"));
    assert!(
        events.iter().any(|ev| ev["event"] == "progress"
            && ev["completed_files"] == 0
            && ev["transferred_bytes"].as_u64().unwrap() > FIRST_BATCH_BYTES as u64),
        "发送第二批小文件前不应等待第一批确认"
    );
    assert_eq!(events.last().unwrap()["event"], "done");
    assert_eq!(events.last().unwrap()["transfer"]["completed_files"], COUNT);
    let list = receiver.transfer_list();
    assert_eq!(list.transfers[0].completed_files, COUNT as u64);
    for i in 0..COUNT {
        let name = format!("{i:03}.dat");
        assert_eq!(
            fs::read(root.join(&name)).unwrap(),
            fs::read(receiver.receive_dir.path().join("batch").join(name)).unwrap()
        );
    }
}
