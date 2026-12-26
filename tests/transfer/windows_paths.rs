use super::*;

const RESUME_ID: &str = "windows-nul-resume";
const CONTENTS: &[u8] = b"ordinary file, not the NUL device";

fn send_path(sender: &Machine, receiver: &Machine, path: &Path) {
    let out = send_to(
        sender,
        receiver,
        &[
            "--machine-id",
            "tx",
            "transfer",
            "send",
            "rx",
            "--json",
            "--resume",
            RESUME_ID,
            path.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", output_text(&out));
}

#[test]
fn resume_directory_with_literal_nul_file() {
    let sender = Machine::new();
    let receiver = Machine::new();
    sender.trust_with_ip("rx", &receiver);
    receiver.trust_with_ip("tx", &sender);
    let _daemon = receiver.start_daemon();
    let src = TempDir::new().unwrap();
    let folder = src.path().join("project");
    let prefix = b"prefix";
    write_bytes(&folder.join("first.txt"), b"prefix and rest");
    // 通过 Windows 的逐字路径创建真实文件，传给 CLI 的仍是普通目录路径。
    let literal = fs::canonicalize(&folder).unwrap().join("nul");
    fs::write(&literal, CONTENTS).unwrap();
    let base = receiver.receive_dir.path();
    let staging = staging_dir(base, RESUME_ID);
    write_bytes(&staging.join("data/project/first.txt"), prefix);

    send_path(&sender, &receiver, &folder);
    let dest = fs::canonicalize(base.join("project")).unwrap();
    assert_eq!(fs::read(dest.join("nul")).unwrap(), CONTENTS);
    assert_eq!(
        fs::read(dest.join("first.txt")).unwrap(),
        b"prefix and rest"
    );
    assert!(!staging.exists());
    assert_eq!(receiver.transfer_list().transfers[0].completed_files, 2);
}

#[test]
fn literal_nul_as_single_file_resumes_without_overwriting_destination() {
    let sender = Machine::new();
    let receiver = Machine::new();
    sender.trust_with_ip("rx", &receiver);
    receiver.trust_with_ip("tx", &sender);
    let _daemon = receiver.start_daemon();
    let src = TempDir::new().unwrap();
    let base = fs::canonicalize(receiver.receive_dir.path()).unwrap();
    let literal = fs::canonicalize(src.path()).unwrap().join("NUL");
    fs::write(literal, CONTENTS).unwrap();
    fs::write(base.join("NUL"), b"original").unwrap();
    let staging = staging_dir(&base, RESUME_ID);
    write_bytes(&staging.join("data").join("NUL"), b"ordinary");

    send_path(&sender, &receiver, &src.path().join("NUL"));
    assert_eq!(fs::read(base.join("NUL")).unwrap(), b"original");
    assert_eq!(fs::read(base.join("NUL (1)")).unwrap(), CONTENTS);
    assert!(!staging.exists());
}
