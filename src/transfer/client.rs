//! 文件传输发送端：`gitsync transfer send <机器> <路径...>`。
//!
//! 支持：
//! - 多文件 + 整个文件夹（含空目录）混合发送
//! - 基于 `transfer_id` 与前缀 SHA-256 校验的断点续传
//! - 通过 `--until-stdin-closes` 或 Ctrl-C 优雅暂停（保留接收端断点数据）
//! - 通过 `--json` 逐行输出 NDJSON 实时进度事件，供桌面应用展示

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::connect::dial;
use crate::control::PORT as CONTROL_PORT;
use crate::snapshot::default_machine_id;
use crate::text::error_text;
use crate::transfer::protocol::{
    build_title, compute_transfer_id, hash_prefix, hex_encode, read_msg, validate_name,
    validate_transfer_id, write_msg, ClientMsg, FileEntry, ResumeEntry, RootEntry, ServerMsg,
    CHUNK_SIZE, HANDSHAKE_LINE,
};
use crate::transfer::store::{
    now_unix, Direction, TransferRecord, TransferStatus, TransferStore,
};
use crate::trust::TrustList;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(120);
const STORE_SAVE_INTERVAL: Duration = Duration::from_millis(500);

/// 发送选项。
pub struct SendOptions {
    pub machine: String,
    pub paths: Vec<PathBuf>,
    /// 指定续传 ID（空时按待传清单自动计算稳定 ID）。
    pub resume_id: Option<String>,
    /// 输出 NDJSON 事件供桌面应用消费。
    pub json: bool,
    /// 标准输入关闭时优雅暂停退出。
    pub until_stdin_closes: bool,
    /// 本机名（可选，默认主机名）。
    pub local_machine: Option<String>,
}

/// `--json` 模式下逐行输出到 stdout 的事件。
#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SendEvent {
    Start {
        transfer: TransferRecord,
    },
    Progress {
        id: String,
        transferred_bytes: u64,
        total_bytes: u64,
        completed_files: u64,
        total_files: u64,
        current_file: Option<String>,
        speed_bps: u64,
    },
    Paused {
        transfer: TransferRecord,
    },
    Done {
        transfer: TransferRecord,
    },
    Error {
        id: String,
        error: String,
    },
}

struct LocalFile {
    entry: FileEntry,
    disk_path: PathBuf,
}

struct ScanResult {
    roots: Vec<RootEntry>,
    dirs: Vec<String>,
    files: Vec<LocalFile>,
    source_paths: Vec<String>,
}

/// 执行一次发送（含断点续传）。
pub fn send(opts: SendOptions) -> Result<TransferRecord> {
    if opts.paths.is_empty() {
        bail!("请至少指定一个文件或文件夹");
    }
    if let Some(id) = &opts.resume_id {
        validate_transfer_id(id)?;
    }

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let flag = cancel.clone();
        let _ = ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst));
    }
    if opts.until_stdin_closes {
        let flag = cancel.clone();
        std::thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut sink = [0u8; 64];
            while stdin.read(&mut sink).is_ok_and(|n| n > 0) {}
            flag.store(true, Ordering::SeqCst);
        });
    }

    let scan = scan_inputs(&opts.paths)?;
    let local_name = match &opts.local_machine {
        Some(name) => name.clone(),
        None => default_machine_id().unwrap_or_else(|_| "local".to_string()),
    };
    let manifest_files: Vec<FileEntry> = scan.files.iter().map(|f| f.entry.clone()).collect();
    let transfer_id = opts.resume_id.clone().unwrap_or_else(|| {
        compute_transfer_id(
            &local_name,
            &opts.machine,
            &scan.roots,
            &scan.dirs,
            &manifest_files,
        )
    });
    let title = build_title(&scan.roots);
    let total_files = scan.files.len() as u64;
    let total_bytes: u64 = scan.files.iter().map(|f| f.entry.size).sum();

    let now = now_unix();
    let mut record = TransferRecord {
        id: transfer_id.clone(),
        direction: Direction::Send,
        peer: opts.machine.clone(),
        status: TransferStatus::Running,
        title: title.clone(),
        items: scan.roots.clone(),
        source_paths: scan.source_paths.clone(),
        save_dir: None,
        saved_paths: Vec::new(),
        total_files,
        completed_files: 0,
        total_bytes,
        transferred_bytes: 0,
        current_file: None,
        created_at: now,
        updated_at: now,
        error: None,
    };
    let _ = TransferStore::upsert(record.clone());
    emit(
        opts.json,
        &SendEvent::Start {
            transfer: record.clone(),
        },
    );

    let outcome = run_send(
        &opts,
        &scan,
        &manifest_files,
        &mut record,
        &cancel,
    );

    match outcome {
        Ok(()) => {
            record.status = TransferStatus::Completed;
            record.completed_files = total_files;
            record.transferred_bytes = total_bytes;
            record.current_file = None;
            record.error = None;
            record.updated_at = now_unix();
            let _ = TransferStore::upsert(record.clone());
            emit(
                opts.json,
                &SendEvent::Done {
                    transfer: record.clone(),
                },
            );
            Ok(record)
        }
        Err(SendOutcome::Paused) => {
            record.status = TransferStatus::Paused;
            record.current_file = None;
            record.error = None;
            record.updated_at = now_unix();
            let _ = TransferStore::upsert(record.clone());
            emit(
                opts.json,
                &SendEvent::Paused {
                    transfer: record.clone(),
                },
            );
            Ok(record)
        }
        Err(SendOutcome::Failed(err)) => {
            let text = error_text(&err);
            record.status = TransferStatus::Failed;
            record.current_file = None;
            record.error = Some(text.clone());
            record.updated_at = now_unix();
            let _ = TransferStore::upsert(record.clone());
            emit(
                opts.json,
                &SendEvent::Error {
                    id: record.id.clone(),
                    error: text,
                },
            );
            Err(err)
        }
    }
}

enum SendOutcome {
    Paused,
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for SendOutcome {
    fn from(err: anyhow::Error) -> Self {
        Self::Failed(err)
    }
}

impl From<io::Error> for SendOutcome {
    fn from(err: io::Error) -> Self {
        Self::Failed(err.into())
    }
}

fn run_send(
    opts: &SendOptions,
    scan: &ScanResult,
    manifest_files: &[FileEntry],
    record: &mut TransferRecord,
    cancel: &AtomicBool,
) -> std::result::Result<(), SendOutcome> {
    if cancel.load(Ordering::SeqCst) {
        return Err(SendOutcome::Paused);
    }

    let addr = peer_control_addr(&opts.machine)?;
    let line = format!("{HANDSHAKE_LINE}\n");
    let (mut conn, mut sock, answer) = dial(&opts.machine, &addr, &line, 1024, HANDSHAKE_TIMEOUT)?;
    if let Some(reason) = answer.strip_prefix("error ") {
        return Err(SendOutcome::Failed(anyhow::anyhow!(
            "{}：{reason}",
            opts.machine
        )));
    }
    if answer != "ok" {
        return Err(SendOutcome::Failed(anyhow::anyhow!(
            "{}（{addr}）返回了无法识别的内容",
            opts.machine
        )));
    }

    sock.set_read_timeout(Some(IDLE_TIMEOUT))?;
    sock.set_write_timeout(Some(IDLE_TIMEOUT))?;
    let mut stream = rustls::Stream::new(&mut conn, &mut sock);

    write_msg(
        &mut stream,
        &ClientMsg::Init {
            transfer_id: record.id.clone(),
            title: record.title.clone(),
            roots: scan.roots.clone(),
            dirs: scan.dirs.clone(),
            files: manifest_files.to_vec(),
        },
    )?;

    let plan_msg: ServerMsg = read_msg(&mut stream)?;
    let entries = match plan_msg {
        ServerMsg::ResumePlan { entries } => entries,
        ServerMsg::Error { message } => {
            return Err(SendOutcome::Failed(anyhow::anyhow!(
                "{}：{message}",
                opts.machine
            )))
        }
        other => {
            return Err(SendOutcome::Failed(anyhow::anyhow!(
                "收到意外的断点续传响应：{other:?}"
            )))
        }
    };

    let mut resume_map: HashMap<usize, ResumeEntry> = HashMap::new();
    let mut completed_files: u64 = 0;
    let mut base_bytes: u64 = 0;
    for entry in entries {
        match &entry {
            ResumeEntry::Complete { index } => {
                if let Some(f) = scan.files.get(*index) {
                    completed_files += 1;
                    base_bytes += f.entry.size;
                }
                resume_map.insert(*index, entry);
            }
            ResumeEntry::Partial { index, .. } => {
                resume_map.insert(*index, entry);
            }
        }
    }

    record.completed_files = completed_files;
    record.transferred_bytes = base_bytes;
    record.updated_at = now_unix();
    let _ = TransferStore::upsert(record.clone());

    let mut speed_window_start = Instant::now();
    let mut speed_window_bytes: u64 = 0;
    let mut current_speed: u64 = 0;
    let mut last_emit = Instant::now();
    let mut last_store = Instant::now();
    let mut buf = vec![0u8; CHUNK_SIZE];

    emit(
        opts.json,
        &SendEvent::Progress {
            id: record.id.clone(),
            transferred_bytes: record.transferred_bytes,
            total_bytes: record.total_bytes,
            completed_files: record.completed_files,
            total_files: record.total_files,
            current_file: None,
            speed_bps: 0,
        },
    );

    for (index, local) in scan.files.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(SendOutcome::Paused);
        }
        if matches!(resume_map.get(&index), Some(ResumeEntry::Complete { .. })) {
            continue;
        }

        let mut file = File::open(&local.disk_path)
            .with_context(|| format!("打开文件 {} 失败", local.disk_path.display()))?;
        let actual_size = file.metadata()?.len();
        if actual_size != local.entry.size {
            return Err(SendOutcome::Failed(anyhow::anyhow!(
                "文件 {} 在传输期间大小发生变化，请重新发送",
                local.entry.path
            )));
        }

        // 检查是否可从接收端已收到的偏移量续传。
        let (start_offset, mut hasher) = match resume_map.get(&index) {
            Some(ResumeEntry::Partial {
                offset,
                prefix_sha256,
                ..
            }) if *offset > 0 && *offset <= actual_size => {
                let (local_prefix, h) = hash_prefix(&mut file, *offset)?;
                if local_prefix == *prefix_sha256 {
                    (*offset, h)
                } else {
                    file.seek(SeekFrom::Start(0))?;
                    (0, Sha256::new())
                }
            }
            _ => (0, Sha256::new()),
        };

        record.current_file = Some(local.entry.path.clone());
        write_msg(
            &mut stream,
            &ClientMsg::FileStart {
                index,
                offset: start_offset,
                size: actual_size,
            },
        )?;

        let mut sent_in_file = start_offset;
        let mut remaining = actual_size - start_offset;
        while remaining > 0 {
            if cancel.load(Ordering::SeqCst) {
                return Err(SendOutcome::Paused);
            }
            let want = (remaining as usize).min(buf.len());
            let n = file.read(&mut buf[..want])?;
            if n == 0 {
                return Err(SendOutcome::Failed(anyhow::anyhow!(
                    "读取文件 {} 提前结束",
                    local.entry.path
                )));
            }
            stream.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            sent_in_file += n as u64;
            remaining -= n as u64;
            speed_window_bytes += n as u64;

            let elapsed = speed_window_start.elapsed();
            if elapsed >= Duration::from_millis(500) {
                current_speed = ((speed_window_bytes as f64) / elapsed.as_secs_f64()) as u64;
                speed_window_start = Instant::now();
                speed_window_bytes = 0;
            }

            let transferred = (base_bytes + sent_in_file).min(record.total_bytes);
            record.transferred_bytes = transferred;

            if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
                emit(
                    opts.json,
                    &SendEvent::Progress {
                        id: record.id.clone(),
                        transferred_bytes: transferred,
                        total_bytes: record.total_bytes,
                        completed_files,
                        total_files: record.total_files,
                        current_file: Some(local.entry.path.clone()),
                        speed_bps: current_speed,
                    },
                );
                last_emit = Instant::now();
            }
            if last_store.elapsed() >= STORE_SAVE_INTERVAL {
                record.updated_at = now_unix();
                let _ = TransferStore::upsert(record.clone());
                last_store = Instant::now();
            }
        }
        stream.flush()?;

        let full_sha256 = hex_encode(&hasher.finalize());
        write_msg(
            &mut stream,
            &ClientMsg::FileEnd {
                index,
                sha256: full_sha256,
            },
        )?;

        let ack: ServerMsg = read_msg(&mut stream)?;
        match ack {
            ServerMsg::FileAck {
                index: ack_index,
                ok: true,
                ..
            } if ack_index == index => {}
            ServerMsg::FileAck { error, .. } => {
                return Err(SendOutcome::Failed(anyhow::anyhow!(
                    "{}：{}",
                    opts.machine,
                    error.unwrap_or_else(|| "文件校验失败".to_string())
                )));
            }
            ServerMsg::Error { message } => {
                return Err(SendOutcome::Failed(anyhow::anyhow!(
                    "{}：{message}",
                    opts.machine
                )));
            }
            other => {
                return Err(SendOutcome::Failed(anyhow::anyhow!(
                    "收到意外的确认消息：{other:?}"
                )));
            }
        }

        completed_files += 1;
        base_bytes += actual_size;
        record.completed_files = completed_files;
        record.transferred_bytes = base_bytes.min(record.total_bytes);
        record.updated_at = now_unix();
        let _ = TransferStore::upsert(record.clone());
        emit(
            opts.json,
            &SendEvent::Progress {
                id: record.id.clone(),
                transferred_bytes: record.transferred_bytes,
                total_bytes: record.total_bytes,
                completed_files,
                total_files: record.total_files,
                current_file: Some(local.entry.path.clone()),
                speed_bps: current_speed,
            },
        );
        last_emit = Instant::now();
    }

    write_msg(&mut stream, &ClientMsg::Finish)?;
    let done: ServerMsg = read_msg(&mut stream)?;
    match done {
        ServerMsg::Finished { .. } => {}
        ServerMsg::Error { message } => {
            return Err(SendOutcome::Failed(anyhow::anyhow!(
                "{}：{message}",
                opts.machine
            )));
        }
        other => {
            return Err(SendOutcome::Failed(anyhow::anyhow!(
                "收到意外的结束消息：{other:?}"
            )));
        }
    }

    conn.send_close_notify();
    let _ = conn.complete_io(&mut sock);
    Ok(())
}

fn peer_control_addr(machine: &str) -> Result<String> {
    let trusted = TrustList::load()?;
    let Some(peer) = trusted.peers.iter().find(|p| p.machine == machine) else {
        bail!("未配对：{machine}（gitsync list 查看已配对的机器）");
    };
    let Some(host) = &peer.host else {
        bail!("未设置 {machine} 的 IP（gitsync address {machine} <IP>）");
    };
    let port = env::var("GITSYNC_PEER_CONTROL_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(CONTROL_PORT);
    Ok(match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(ip)) => format!("[{ip}]:{port}"),
        _ => format!("{host}:{port}"),
    })
}

fn scan_inputs(inputs: &[PathBuf]) -> Result<ScanResult> {
    let mut roots = Vec::new();
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut source_paths = Vec::new();
    let mut used_root_names = HashSet::new();

    for raw in inputs {
        let meta = fs::metadata(raw).with_context(|| format!("无法读取 {}", raw.display()))?;
        let canonical = fs::canonicalize(raw).unwrap_or_else(|_| raw.clone());
        let base_name = raw
            .file_name()
            .or_else(|| canonical.file_name())
            .and_then(|s| s.to_str())
            .with_context(|| format!("无法获取 {} 的名称", raw.display()))?;
        validate_name(base_name)?;
        let root_name = deduplicate_name(base_name, meta.is_dir(), &mut used_root_names);
        source_paths.push(raw.to_string_lossy().into_owned());

        if meta.is_dir() {
            let before = files.len();
            dirs.push(root_name.clone());
            walk_dir(raw, &root_name, &mut dirs, &mut files)?;
            let dir_size: u64 = files[before..].iter().map(|f| f.entry.size).sum();
            roots.push(RootEntry {
                name: root_name,
                is_dir: true,
                size: dir_size,
            });
        } else if meta.is_file() {
            let entry = make_file_entry(root_name.clone(), &meta);
            roots.push(RootEntry {
                name: root_name,
                is_dir: false,
                size: entry.size,
            });
            files.push(LocalFile {
                entry,
                disk_path: raw.clone(),
            });
        } else {
            bail!("不支持发送特殊文件：{}", raw.display());
        }
    }

    dirs.sort();
    files.sort_by(|a, b| a.entry.path.cmp(&b.entry.path));
    Ok(ScanResult {
        roots,
        dirs,
        files,
        source_paths,
    })
}

fn walk_dir(
    disk_dir: &Path,
    rel_prefix: &str,
    dirs: &mut Vec<String>,
    files: &mut Vec<LocalFile>,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(disk_dir)
        .with_context(|| format!("读取目录 {} 失败", disk_dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("读取目录 {} 失败", disk_dir.display()))?;
    entries.sort_by_key(|e| e.file_name());

    for item in entries {
        let file_type = item.file_type()?;
        // 跳过目录内部的符号链接，避免循环链接或越界读取目录外的文件。
        if file_type.is_symlink() {
            continue;
        }
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            bail!("目录 {} 中存在非 UTF-8 文件名", disk_dir.display());
        };
        validate_name(name)?;
        let rel = format!("{rel_prefix}/{name}");
        let path = item.path();
        if file_type.is_dir() {
            dirs.push(rel.clone());
            walk_dir(&path, &rel, dirs, files)?;
        } else if file_type.is_file() {
            let meta = item.metadata()?;
            files.push(LocalFile {
                entry: make_file_entry(rel, &meta),
                disk_path: path,
            });
        }
    }
    Ok(())
}

fn make_file_entry(rel: String, meta: &fs::Metadata) -> FileEntry {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777
    };
    #[cfg(not(unix))]
    let mode = 0;
    FileEntry {
        path: rel,
        size: meta.len(),
        mtime,
        mode,
    }
}

fn deduplicate_name(name: &str, is_dir: bool, used: &mut HashSet<String>) -> String {
    if used.insert(name.to_string()) {
        return name.to_string();
    }
    let (stem, ext) = if is_dir {
        (name, "")
    } else {
        match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s, e),
            _ => (name, ""),
        }
    };
    for i in 1..=10_000 {
        let candidate = if ext.is_empty() {
            format!("{stem} ({i})")
        } else {
            format!("{stem} ({i}).{ext}")
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    name.to_string()
}

fn emit(json: bool, event: &SendEvent) {
    if !json {
        return;
    }
    if let Ok(line) = serde_json::to_string(event) {
        let mut stdout = io::stdout().lock();
        let _ = writeln!(stdout, "{line}");
        let _ = stdout.flush();
    }
}
