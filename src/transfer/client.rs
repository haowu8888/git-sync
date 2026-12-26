//! 文件传输发送端：`gitsync transfer send <机器> <路径...>`。
//!
//! 支持：
//! - 多文件 + 整个文件夹（含空目录）混合发送
//! - 基于 `transfer_id` 与前缀 SHA-256 校验的断点续传
//! - 通过 `--until-stdin-closes` 或 Ctrl-C 优雅暂停（保留接收端断点数据）
//! - 通过 `--json` 逐行输出 NDJSON 实时进度事件，供桌面应用展示

mod scan;
mod session;

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::snapshot::default_machine_id;
use crate::text::error_text;
use crate::transfer::protocol::{
    build_title, compute_transfer_id, validate_transfer_id, FileEntry,
};
use crate::transfer::store::{now_unix, Direction, TransferRecord, TransferStatus, TransferStore};
use scan::{scan_inputs, ScanResult};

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
    Preparing {
        id: String,
        stage: String,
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
    let files: Vec<_> = scan.files.iter().map(|f| f.entry.clone()).collect();
    let mut record = make_record(&opts, &scan, &files);
    TransferStore::upsert(record.clone())?;
    emit(
        opts.json,
        &SendEvent::Start {
            transfer: record.clone(),
        },
    );
    let outcome = session::send(
        session::Inputs {
            opts: &opts,
            scan: &scan,
            files,
            cancel: &cancel,
        },
        &mut record,
    );
    finish(record, outcome, opts.json)
}

fn make_record(
    opts: &SendOptions,
    scan: &ScanResult,
    manifest_files: &[FileEntry],
) -> TransferRecord {
    let local_name = match &opts.local_machine {
        Some(name) => name.clone(),
        None => default_machine_id().unwrap_or_else(|_| "local".to_string()),
    };
    let transfer_id = opts.resume_id.clone().unwrap_or_else(|| {
        compute_transfer_id(
            &local_name,
            &opts.machine,
            &scan.roots,
            &scan.dirs,
            manifest_files,
        )
    });
    let title = build_title(&scan.roots);
    let total_files = scan.files.len() as u64;
    let total_bytes: u64 = scan.files.iter().map(|f| f.entry.size).sum();

    let now = now_unix();
    TransferRecord {
        id: transfer_id,
        direction: Direction::Send,
        peer: opts.machine.clone(),
        status: TransferStatus::Running,
        title,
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
    }
}

fn finish(
    mut record: TransferRecord,
    outcome: Result<(), SendOutcome>,
    json: bool,
) -> Result<TransferRecord> {
    record.current_file = None;
    record.updated_at = now_unix();
    match outcome {
        Ok(()) => {
            record.status = TransferStatus::Completed;
            record.completed_files = record.total_files;
            record.transferred_bytes = record.total_bytes;
        }
        Err(SendOutcome::Paused) => record.status = TransferStatus::Paused,
        Err(SendOutcome::Failed(err)) => {
            record.status = TransferStatus::Failed;
            record.error = Some(error_text(&err));
            TransferStore::upsert(record.clone())?;
            emit(
                json,
                &SendEvent::Error {
                    id: record.id,
                    error: error_text(&err),
                },
            );
            return Err(err);
        }
    }
    TransferStore::upsert(record.clone())?;
    let event = if record.status == TransferStatus::Paused {
        SendEvent::Paused {
            transfer: record.clone(),
        }
    } else {
        SendEvent::Done {
            transfer: record.clone(),
        }
    };
    emit(json, &event);
    Ok(record)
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
