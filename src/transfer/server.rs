//! 文件传输服务端：运行在 `gitsync daemon` 的控制端口（TCP 7432）上。
//!
//! 接收流程：
//! 1. 验证对端清单和所有相对路径，创建暂存目录 `<receive_dir>/.gitsync-incoming/<id>/`。
//! 2. 检查已完成的和部分写入的文件，计算已有前缀的 SHA-256，返回 `ResumePlan`。
//! 3. 按需续写每个文件并校验全文件 SHA-256；连接意外断开时保留暂存数据，状态记为 `paused`。
//! 4. 全部文件校验通过后，把顶层文件/文件夹原子移动到 `<receive_dir>`（自动避让同名），
//!    清理暂存目录，并记录 `saved_paths`。

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rustls::ServerConnection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::lock::replace_file;
use crate::text::error_text;
use crate::transfer::protocol::{
    hash_prefix, hex_encode, read_msg, safe_join, unique_dest_path, validate_name,
    validate_rel_path, validate_transfer_id, write_msg, ClientMsg, FileEntry, ResumeEntry,
    RootEntry, ServerMsg, CHUNK_SIZE,
};
use crate::transfer::store::{
    now_unix, staging_dir, Direction, TransferConfig, TransferRecord, TransferStatus, TransferStore,
};

/// 传输阶段空闲超时：Tailscale 中继静默断流时及时释放，同时保留断点数据。
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// 写入 `transfers.json` 进度的最小间隔，减少磁盘写放大。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(400);

#[derive(Debug, Default, Serialize, Deserialize)]
struct StagingState {
    /// `rel_path` -> 已校验完成的元数据。
    completed: HashMap<String, CompletedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CompletedFile {
    size: u64,
    mtime: i64,
    sha256: String,
}

impl StagingState {
    fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string(self)?;
        replace_file(path, &text)
    }
}

/// 在已完成 TLS 握手并回复 `ok\n` 之后处理整个文件传输会话。
pub fn handle_session(mut conn: ServerConnection, mut sock: TcpStream, machine: &str) -> Result<()> {
    sock.set_read_timeout(Some(IDLE_TIMEOUT))?;
    sock.set_write_timeout(Some(IDLE_TIMEOUT))?;
    let mut stream = rustls::Stream::new(&mut conn, &mut sock);

    let result = run_session(&mut stream, machine);
    if let Err(err) = &result {
        let _ = write_msg(
            &mut stream,
            &ServerMsg::Error {
                message: error_text(err),
            },
        );
    }
    conn.send_close_notify();
    let _ = conn.complete_io(&mut sock);
    result
}

fn run_session(stream: &mut (impl Read + Write), machine: &str) -> Result<()> {
    let config = TransferConfig::load()?;
    if !config.enabled {
        bail!("对方已关闭文件接收");
    }
    let receive_dir = config.resolved_receive_dir()?;
    fs::create_dir_all(&receive_dir)
        .with_context(|| format!("创建接收目录 {} 失败", receive_dir.display()))?;

    let init: ClientMsg = read_msg(stream).context("读取传输清单失败")?;
    let ClientMsg::Init {
        transfer_id,
        title,
        roots,
        dirs,
        files,
    } = init
    else {
        bail!("协议错误：期望 init 消息");
    };

    validate_manifest(&transfer_id, &roots, &dirs, &files)?;

    let staging = staging_dir(&receive_dir, &transfer_id);
    let data_dir = staging.join("data");
    let state_file = staging.join("state.json");
    fs::create_dir_all(&data_dir).with_context(|| format!("创建暂存目录失败"))?;

    // 提前创建所有目录（含空目录）。
    for dir in &dirs {
        let target = safe_join(&data_dir, dir)?;
        fs::create_dir_all(&target)?;
    }
    for root in &roots {
        if root.is_dir {
            fs::create_dir_all(data_dir.join(&root.name))?;
        }
    }

    let mut state = StagingState::load(&state_file);
    let total_bytes: u64 = files.iter().map(|f| f.size).sum();
    let total_files = files.len() as u64;

    // 计算断点续传计划。
    let mut resume_entries = Vec::new();
    let mut completed_files: u64 = 0;
    let mut completed_bytes: u64 = 0;
    let mut partial_bytes: u64 = 0;

    for (index, entry) in files.iter().enumerate() {
        let dest = safe_join(&data_dir, &entry.path)?;
        if let Some(done) = state.completed.get(&entry.path) {
            if done.size == entry.size
                && done.mtime == entry.mtime
                && fs::metadata(&dest).is_ok_and(|m| m.is_file() && m.len() == entry.size)
            {
                resume_entries.push(ResumeEntry::Complete { index });
                completed_files += 1;
                completed_bytes += entry.size;
                continue;
            }
            state.completed.remove(&entry.path);
        }
        if let Ok(meta) = fs::metadata(&dest) {
            if meta.is_file() {
                let existing_len = meta.len();
                if existing_len > 0 && existing_len <= entry.size {
                    if let Ok(mut f) = File::open(&dest) {
                        if let Ok((prefix_sha256, _)) = hash_prefix(&mut f, existing_len) {
                            resume_entries.push(ResumeEntry::Partial {
                                index,
                                offset: existing_len,
                                prefix_sha256,
                            });
                            partial_bytes += existing_len;
                        }
                    }
                }
            }
        }
    }

    write_msg(
        stream,
        &ServerMsg::ResumePlan {
            entries: resume_entries,
        },
    )?;

    let now = now_unix();
    let mut record = TransferRecord {
        id: transfer_id.clone(),
        direction: Direction::Receive,
        peer: machine.to_string(),
        status: TransferStatus::Running,
        title: title.clone(),
        items: roots.clone(),
        source_paths: Vec::new(),
        save_dir: Some(receive_dir.to_string_lossy().into_owned()),
        saved_paths: Vec::new(),
        total_files,
        completed_files,
        total_bytes,
        transferred_bytes: completed_bytes + partial_bytes,
        current_file: None,
        created_at: now,
        updated_at: now,
        error: None,
    };
    let _ = TransferStore::upsert(record.clone());

    info!(
        "开始接收来自 {machine} 的传输：{title}（{total_files} 个文件，{total_bytes} 字节，已完成 {completed_files} 个）"
    );

    let mut last_report = Instant::now();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let outcome: Result<Vec<String>> = (|| {
        loop {
            let msg: ClientMsg = read_msg(stream)?;
            match msg {
                ClientMsg::FileStart {
                    index,
                    offset,
                    size,
                } => {
                    let Some(entry) = files.get(index) else {
                        bail!("文件索引越界：{index}");
                    };
                    if size != entry.size || offset > size {
                        bail!("文件大小或偏移量与清单不一致：{}", entry.path);
                    }
                    let dest = safe_join(&data_dir, &entry.path)?;
                    if let Some(parent) = dest.parent() {
                        fs::create_dir_all(parent)?;
                    }

                    let mut file = OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .open(&dest)
                        .with_context(|| format!("打开接收文件 {} 失败", entry.path))?;

                    let mut hasher = if offset > 0 {
                        let actual_len = file.metadata()?.len();
                        if actual_len < offset {
                            bail!("断点偏移超过本地已接收长度：{}", entry.path);
                        }
                        if actual_len > offset {
                            file.set_len(offset)?;
                        }
                        file.seek(SeekFrom::Start(0))?;
                        let (_, h) = hash_prefix(&mut file, offset)?;
                        file.seek(SeekFrom::Start(offset))?;
                        h
                    } else {
                        file.set_len(0)?;
                        file.seek(SeekFrom::Start(0))?;
                        Sha256::new()
                    };

                    record.current_file = Some(entry.path.clone());
                    let mut received_in_file = offset;
                    let mut remaining = size - offset;

                    while remaining > 0 {
                        let want = (remaining as usize).min(buf.len());
                        let n = stream.read(&mut buf[..want])?;
                        if n == 0 {
                            let _ = file.flush();
                            bail!("连接中断，已保留已接收部分以便续传");
                        }
                        file.write_all(&buf[..n])?;
                        hasher.update(&buf[..n]);
                        received_in_file += n as u64;
                        remaining -= n as u64;

                        if last_report.elapsed() >= PROGRESS_INTERVAL {
                            record.transferred_bytes =
                                (completed_bytes + received_in_file).min(total_bytes);
                            record.updated_at = now_unix();
                            let _ = TransferStore::upsert(record.clone());
                            last_report = Instant::now();
                        }
                    }
                    file.flush()?;
                    apply_mode(&dest, entry.mode);

                    let end: ClientMsg = read_msg(stream)?;
                    let ClientMsg::FileEnd {
                        index: end_index,
                        sha256: expected_sha256,
                    } = end
                    else {
                        bail!("协议错误：期望 file_end");
                    };
                    if end_index != index {
                        bail!("协议错误：file_end 索引不匹配");
                    }

                    let actual_sha256 = hex_encode(&hasher.finalize());
                    if actual_sha256 != expected_sha256 {
                        let _ = fs::remove_file(&dest);
                        write_msg(
                            stream,
                            &ServerMsg::FileAck {
                                index,
                                ok: false,
                                error: Some("文件校验和不一致".to_string()),
                            },
                        )?;
                        bail!("文件 {} 校验和不一致", entry.path);
                    }

                    state.completed.insert(
                        entry.path.clone(),
                        CompletedFile {
                            size: entry.size,
                            mtime: entry.mtime,
                            sha256: actual_sha256,
                        },
                    );
                    state.save(&state_file)?;

                    completed_files += 1;
                    completed_bytes += entry.size;
                    record.completed_files = completed_files;
                    record.transferred_bytes = completed_bytes.min(total_bytes);
                    record.updated_at = now_unix();
                    if last_report.elapsed() >= PROGRESS_INTERVAL || completed_files == total_files
                    {
                        let _ = TransferStore::upsert(record.clone());
                        last_report = Instant::now();
                    }

                    write_msg(
                        stream,
                        &ServerMsg::FileAck {
                            index,
                            ok: true,
                            error: None,
                        },
                    )?;
                }
                ClientMsg::Finish => {
                    for entry in &files {
                        if !state.completed.contains_key(&entry.path) {
                            bail!("文件尚未传输完成：{}", entry.path);
                        }
                    }
                    let saved_paths = finalize_transfer(&data_dir, &receive_dir, &roots)?;
                    let _ = fs::remove_dir_all(&staging);
                    write_msg(
                        stream,
                        &ServerMsg::Finished {
                            saved_paths: saved_paths.clone(),
                        },
                    )?;
                    return Ok(saved_paths);
                }
                ClientMsg::Init { .. } | ClientMsg::FileEnd { .. } => {
                    bail!("协议错误：收到意外的消息类型");
                }
            }
        }
    })();

    match outcome {
        Ok(saved_paths) => {
            record.status = TransferStatus::Completed;
            record.completed_files = total_files;
            record.transferred_bytes = total_bytes;
            record.current_file = None;
            record.saved_paths = saved_paths;
            record.error = None;
            record.updated_at = now_unix();
            let _ = TransferStore::upsert(record);
            info!("已完成接收来自 {machine} 的传输：{title}");
            Ok(())
        }
        Err(err) => {
            // 保留暂存目录供断点续传，状态记为 Paused。
            record.status = TransferStatus::Paused;
            record.current_file = None;
            record.error = Some(error_text(&err));
            record.updated_at = now_unix();
            let _ = TransferStore::upsert(record);
            warn!("接收来自 {machine} 的传输暂停（{title}）：{err:#}");
            Err(err)
        }
    }
}

fn validate_manifest(
    transfer_id: &str,
    roots: &[RootEntry],
    dirs: &[String],
    files: &[FileEntry],
) -> Result<()> {
    validate_transfer_id(transfer_id)?;
    if roots.is_empty() {
        bail!("传输清单不能为空");
    }
    let mut root_names = HashSet::new();
    for root in roots {
        validate_name(&root.name)?;
        if !root_names.insert(root.name.as_str()) {
            bail!("传输清单中存在重复的顶层名称：{}", root.name);
        }
    }
    for dir in dirs {
        validate_rel_path(dir)?;
        let top = dir.split('/').next().unwrap_or("");
        if !root_names.contains(top) {
            bail!("目录 {dir:?} 不属于任何顶层项");
        }
    }
    let mut seen_files = HashSet::new();
    for file in files {
        validate_rel_path(&file.path)?;
        let top = file.path.split('/').next().unwrap_or("");
        if !root_names.contains(top) {
            bail!("文件 {:?} 不属于任何顶层项", file.path);
        }
        if !seen_files.insert(file.path.as_str()) {
            bail!("传输清单中存在重复文件：{}", file.path);
        }
    }
    Ok(())
}

fn finalize_transfer(
    data_dir: &Path,
    receive_dir: &Path,
    roots: &[RootEntry],
) -> Result<Vec<String>> {
    let mut saved_paths = Vec::with_capacity(roots.len());
    for root in roots {
        let src = data_dir.join(&root.name);
        if !src.exists() {
            if root.is_dir {
                fs::create_dir_all(&src)?;
            } else {
                bail!("暂存文件缺失：{}", root.name);
            }
        }
        let dest = unique_dest_path(receive_dir, &root.name, root.is_dir)?;
        move_entry(&src, &dest)
            .with_context(|| format!("移动到 {} 失败", dest.display()))?;
        saved_paths.push(dest.to_string_lossy().into_owned());
    }
    Ok(saved_paths)
}

fn move_entry(src: &Path, dest: &Path) -> Result<()> {
    // Windows 上杀毒软件或索引器可能短暂占用刚写完的文件，稍作重试。
    for attempt in 0..20 {
        match fs::rename(src, dest) {
            Ok(()) => return Ok(()),
            Err(err)
                if cfg!(windows)
                    && err.kind() == std::io::ErrorKind::PermissionDenied
                    && attempt < 19 =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(err.into()),
        }
    }
    fs::rename(src, dest)?;
    Ok(())
}

#[cfg(unix)]
fn apply_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if mode & 0o111 != 0 {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o111);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

#[cfg(not(unix))]
fn apply_mode(_path: &Path, _mode: u32) {}

#[allow(dead_code)]
fn _keep_pathbuf(_: PathBuf) {}
