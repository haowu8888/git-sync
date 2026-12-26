//! 文件传输服务端：运行在 `gitsync daemon` 的控制端口（TCP 7432）上。
//!
//! 接收流程：
//! 1. 验证对端清单和所有相对路径，创建暂存目录 `<receive_dir>/.gitsync-incoming/<id>/`。
//! 2. 检查已完成的和部分写入的文件，计算已有前缀的 SHA-256，返回 `ResumePlan`。
//! 3. 按需续写每个文件并校验全文件 SHA-256；连接意外断开时保留暂存数据，状态记为 `paused`。
//! 4. 全部文件校验通过后，把顶层文件/文件夹原子移动到 `<receive_dir>`（自动避让同名），
//!    清理暂存目录，并记录 `saved_paths`。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rustls::ServerConnection;
use tracing::{info, warn};

use crate::text::error_text;
use crate::transfer::protocol::{
    hash_prefix, read_msg, safe_join, validate_transfer_id, write_msg, ClientMsg, FileEntry,
    ResumeEntry, RootEntry, ServerMsg, CHUNK_SIZE,
};
use crate::transfer::store::{
    now_unix, staging_dir, Direction, TransferConfig, TransferRecord, TransferStatus, TransferStore,
};

/// 传输阶段空闲超时：Tailscale 中继静默断流时及时释放，同时保留断点数据。
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// 写入 `transfers.json` 进度的最小间隔，减少磁盘写放大。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(400);

/// 在已完成 TLS 握手并回复 `ok\n` 之后处理整个文件传输会话。
pub fn handle_session(
    mut conn: ServerConnection,
    mut sock: TcpStream,
    machine: &str,
) -> Result<()> {
    sock.set_nodelay(true)?;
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

mod receive;
mod staging;

use receive::receive_file;
use staging::{finalize_transfer, validate_manifest, StagingState};

/// TLS 在收到 close_notify 后返回 Ok(0)，非正常断线则返回 I/O 错误。
fn next_command(stream: &mut impl Read) -> Result<Option<ClientMsg>> {
    let mut first = [0u8; 1];
    if stream.read(&mut first)? == 0 {
        return Ok(None);
    }
    read_msg(&mut first.as_slice().chain(stream)).map(Some)
}

struct Session {
    record: TransferRecord,
    roots: Vec<RootEntry>,
    dirs: Vec<String>,
    files: Vec<FileEntry>,
    receive_dir: PathBuf,
    data_dir: PathBuf,
    state_file: PathBuf,
    state: StagingState,
    last_report: Instant,
    completed_bytes: u64,
}

fn run_session(stream: &mut (impl Read + Write), machine: &str) -> Result<()> {
    let config = TransferConfig::load()?;
    if !config.enabled {
        bail!("对方已关闭文件接收");
    }
    let init = read_msg(stream).context("读取传输清单失败")?;
    let mut session = Session::new(init, machine, config.resolved_receive_dir()?)?;
    TransferStore::upsert(session.record.clone())?;
    let outcome = session.transfer(stream);
    session.finish(outcome)
}

impl Session {
    fn new(init: ClientMsg, machine: &str, receive_dir: PathBuf) -> Result<Self> {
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
        validate_transfer_id(&transfer_id)?;
        validate_manifest(&roots, &dirs, &files)?;
        let staging = staging_dir(&receive_dir, &transfer_id);
        let now = now_unix();
        let record = TransferRecord {
            id: transfer_id,
            direction: Direction::Receive,
            peer: machine.to_string(),
            status: TransferStatus::Running,
            title,
            items: roots.clone(),
            source_paths: Vec::new(),
            save_dir: Some(receive_dir.to_string_lossy().into_owned()),
            saved_paths: Vec::new(),
            total_files: files.len() as u64,
            completed_files: 0,
            total_bytes: files.iter().map(|entry| entry.size).sum(),
            transferred_bytes: 0,
            current_file: None,
            created_at: now,
            updated_at: now,
            error: None,
        };
        info!(
            "准备接收来自 {machine} 的传输：{}（{} 个文件）",
            record.title, record.total_files
        );
        Ok(Self {
            record,
            roots,
            dirs,
            files,
            receive_dir,
            data_dir: staging.join("data"),
            state_file: staging.join("state.json"),
            state: StagingState::default(),
            last_report: Instant::now(),
            completed_bytes: 0,
        })
    }

    fn transfer(&mut self, stream: &mut (impl Read + Write)) -> Result<Option<Vec<String>>> {
        let entries = self.prepare().context("准备接收断点失败")?;
        write_msg(stream, &ServerMsg::ResumePlan { entries }).context("发送断点清单失败")?;
        while let Some(msg) = next_command(stream).context("读取发送端指令失败")? {
            match msg {
                ClientMsg::FileStart {
                    index,
                    offset,
                    size,
                } => {
                    let start = receive::Start {
                        index,
                        offset,
                        size,
                    };
                    let received = receive_file(self, stream, start).with_context(|| {
                        self.files.get(index).map_or_else(
                            || format!("接收文件索引 {index} 失败"),
                            |entry| format!("接收文件 {} 失败", entry.path),
                        )
                    })?;
                    if !received {
                        break;
                    }
                }
                ClientMsg::Finish => return self.complete(stream).map(Some),
                _ => bail!("协议错误：收到意外的消息类型"),
            }
        }
        self.state.save(&self.state_file)?;
        Ok(None)
    }

    fn prepare(&mut self) -> Result<Vec<ResumeEntry>> {
        // 新传输没有断点，无需为清单中每个文件访问一次磁盘。
        let existing = self.data_dir.try_exists()?;
        if !existing {
            fs::create_dir_all(&self.data_dir).context("创建暂存目录失败")?;
        }
        // Windows 上只解析已存在的基目录，清单中的每个名称按字面拼接。
        #[cfg(windows)]
        {
            self.data_dir = fs::canonicalize(&self.data_dir).context("解析暂存目录失败")?;
        }
        if !existing {
            return Ok(Vec::new());
        }
        self.state = StagingState::load(&self.state_file).context("读取 state.json 失败")?;
        let mut entries = Vec::new();
        for (index, entry) in self.files.iter().enumerate() {
            let dest = safe_join(&self.data_dir, &entry.path)?;
            let Some(resume) = self
                .state
                .resume(&dest, entry, index)
                .with_context(|| format!("检查文件 {} 的断点失败", entry.path))?
            else {
                continue;
            };
            match resume {
                ResumeEntry::Complete { .. } => {
                    self.record.completed_files += 1;
                    self.completed_bytes += entry.size;
                    self.record.transferred_bytes += entry.size;
                }
                ResumeEntry::Partial { offset, .. } => self.record.transferred_bytes += offset,
            }
            entries.push(resume);
        }
        if !entries.is_empty() {
            self.report()?;
        }
        Ok(entries)
    }

    fn report(&mut self) -> Result<()> {
        self.record.updated_at = now_unix();
        TransferStore::upsert(self.record.clone())?;
        self.last_report = Instant::now();
        Ok(())
    }

    fn complete(&self, stream: &mut impl Write) -> Result<Vec<String>> {
        for entry in &self.files {
            if !self.state.completed.contains_key(&entry.path) {
                bail!("文件尚未传输完成：{}", entry.path);
            }
        }
        // 文件的父目录在写入时按需创建，最后补齐空目录。
        for dir in &self.dirs {
            fs::create_dir_all(safe_join(&self.data_dir, dir)?)
                .with_context(|| format!("创建接收目录 {dir} 失败"))?;
        }
        let saved_paths = finalize_transfer(&self.data_dir, &self.receive_dir, &self.roots)?;
        fs::remove_dir_all(staging_dir(&self.receive_dir, &self.record.id))?;
        write_msg(
            stream,
            &ServerMsg::Finished {
                saved_paths: saved_paths.clone(),
            },
        )?;
        Ok(saved_paths)
    }

    fn finish(self, outcome: Result<Option<Vec<String>>>) -> Result<()> {
        let mut record = self.record;
        record.current_file = None;
        record.updated_at = now_unix();
        match outcome {
            Ok(Some(paths)) => {
                record.status = TransferStatus::Completed;
                record.saved_paths = paths;
                info!("已完成接收来自 {} 的传输：{}", record.peer, record.title);
            }
            Ok(None) => {
                record.status = TransferStatus::Paused;
                info!("发送方已暂停传输：{}", record.title);
            }
            Err(err) => {
                record.status = TransferStatus::Paused;
                record.error = Some(error_text(&err));
                warn!("接收传输中断（{}）：{err:#}", record.title);
                TransferStore::upsert(record)?;
                return Err(err);
            }
        }
        TransferStore::upsert(record)
    }
}
