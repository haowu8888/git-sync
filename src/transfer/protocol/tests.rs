use super::*;

#[test]
fn legacy_resume_plan_keeps_per_file_acknowledgements() {
    let msg: ServerMsg = serde_json::from_str(r#"{"type":"resume_plan","entries":[]}"#).unwrap();
    assert!(matches!(
        msg,
        ServerMsg::ResumePlan {
            batch_ack: false,
            ..
        }
    ));
}

#[test]
fn rejects_unsafe_paths() {
    for bad in [
        "",
        ".",
        "..",
        "/etc/passwd",
        "a/../b",
        "a//b",
        "a/",
        r"a\b",
        "a\0b",
        "C:/windows",
        "C:foo",
        "a/\nb",
    ] {
        assert!(
            validate_rel_path(bad).is_err(),
            "accepted unsafe path: {bad:?}"
        );
    }
    for good in [
        "a.txt",
        "folder/sub/file.bin",
        ".env",
        "中文目录/报告 (1).pdf",
    ] {
        assert!(
            validate_rel_path(good).is_ok(),
            "rejected valid path: {good:?}"
        );
    }
}

#[test]
fn unique_dest_appends_counter() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("report.pdf"), b"1").unwrap();
    std::fs::write(dir.path().join("report (1).pdf"), b"2").unwrap();
    assert_eq!(
        unique_dest_path(dir.path(), "report.pdf", false).unwrap(),
        dir.path().join("report (2).pdf")
    );
    std::fs::create_dir(dir.path().join("proj")).unwrap();
    assert_eq!(
        unique_dest_path(dir.path(), "proj", true).unwrap(),
        dir.path().join("proj (1)")
    );
    std::fs::write(dir.path().join(".env"), b"x").unwrap();
    assert_eq!(
        unique_dest_path(dir.path(), ".env", false).unwrap(),
        dir.path().join(".env (1)")
    );
}

#[test]
fn message_round_trip() {
    let msg = ClientMsg::FileStart {
        index: 3,
        offset: 1024,
        size: 4096,
    };
    let mut buf = Vec::new();
    write_msg(&mut buf, &msg).unwrap();
    let decoded: ClientMsg = read_msg(&mut buf.as_slice()).unwrap();
    match decoded {
        ClientMsg::FileStart {
            index,
            offset,
            size,
        } => {
            assert_eq!((index, offset, size), (3, 1024, 4096));
        }
        other => panic!("unexpected: {other:?}"),
    }
}
