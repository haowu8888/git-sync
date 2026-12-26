//! 文件传输的配置（`~/.gitsync/transfer.toml`）与传输记录（`~/.gitsync/transfers.json`）。
//!
//! 独立于 `config.toml` 存放，避免旧版 gitsync 因为 `deny_unknown_fields` 拒绝整个配置文件。

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::identity::config_dir;
use crate::lock::{replace_file, ProcessLock};
use crate::transfer::protocol::{validate_transfer_id, RootEntry};

const CONFIG_FILE: &str = "transfer.toml";
const HISTORY_FILE: &str = "transfers.json";
const MAX_HISTORY: usize = 100;
/// 接收端的断点续传暂存目录名（位于接收保存目录内，保证原子移动在同一文件系统）。
pub const INCOMING_DIR: &str = ".gitsync-incoming";

/// 文件传输配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransferConfig {
    /// 自动保存接收文件的目录；未设置时默认为 `<用户目录>/Downloads/gitsync`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receive_dir: Option<String>,
    /// 是否允许已配对的机器向本机发送文件。
    pub enabled: bool,
}

impl Default for TransferConfig {
    fn default() -> Self {
        Self {
            receive_dir: None,
            enabled: true,
        }
    }
}

/// 展示给用户和桌面应用的生效配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveConfig {
    pub receive_dir: String,
    pub enabled: bool,
}

impl TransferConfig {
    pub fn file() -> Result<PathBuf> {
        Ok(config_dir()?.join(CONFIG_FILE))
    }

    pub fn load() -> Result<Self> {
        let path = Self::file()?;
        match fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("{} 的内容有误", path.display()))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("读取 {} 失败", path.display())),
        }
    }

    pub fn save(&self) -> Result<()> {
        let dir = config_dir()?;
        let _lock = ProcessLock::wait(&dir, "transfer-config")?;
        let text = toml::to_string(self)?;
        replace_file(&dir.join(CONFIG_FILE), &text)
    }

    /// 实际使用的接收目录。
    pub fn resolved_receive_dir(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.receive_dir {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                return Ok(expand_tilde(trimmed));
            }
        }
        default_receive_dir()
    }

    pub fn effective(&self) -> Result<EffectiveConfig> {
        Ok(EffectiveConfig {
            receive_dir: self.resolved_receive_dir()?.to_string_lossy().into_owned(),
            enabled: self.enabled,
        })
    }
}

/// 默认接收目录：`<HOME>/Downloads/gitsync`（找不到用户目录时退回 `~/.gitsync/received`）。
pub fn default_receive_dir() -> Result<PathBuf> {
    if let Some(home) = home_dir() {
        return Ok(home.join("Downloads").join("gitsync"));
    }
    Ok(config_dir()?.join("received"))
}

fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn expand_tilde(path: &str) -> PathBuf {
    match (path.strip_prefix('~'), home_dir()) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(path),
    }
}

/// 传输方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Send,
    Receive,
}

/// 传输状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    Running,
    Paused,
    Completed,
    Failed,
}

impl TransferStatus {
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Paused)
    }
}

/// 一条传输任务记录（发送或接收）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferRecord {
    pub id: String,
    pub direction: Direction,
    pub peer: String,
    pub status: TransferStatus,
    pub title: String,
    #[serde(default)]
    pub items: Vec<RootEntry>,
    /// 发送方记录的本地源路径，用于断点续传或重新发送。
    #[serde(default)]
    pub source_paths: Vec<String>,
    /// 接收方保存的根目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_dir: Option<String>,
    /// 接收完成后实际保存的顶层路径列表（便于在访达/资源管理器中定位）。
    #[serde(default)]
    pub saved_paths: Vec<String>,
    pub total_files: u64,
    pub completed_files: u64,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_file: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `gitsync transfer list --json` 的输出。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferList {
    pub config: EffectiveConfig,
    pub transfers: Vec<TransferRecord>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    transfers: Vec<TransferRecord>,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 读写 `~/.gitsync/transfers.json`（全进程互斥锁 + 原子替换）。
pub struct TransferStore;

impl TransferStore {
    fn file() -> Result<PathBuf> {
        Ok(config_dir()?.join(HISTORY_FILE))
    }

    pub fn load() -> Result<Vec<TransferRecord>> {
        let path = Self::file()?;
        match fs::read_to_string(&path) {
            Ok(text) => {
                let mut file: StoreFile = serde_json::from_str(&text)
                    .with_context(|| format!("{} 的内容有误", path.display()))?;
                file.transfers
                    .sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.created_at.cmp(&a.created_at)));
                Ok(file.transfers)
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(err).with_context(|| format!("读取 {} 失败", path.display())),
        }
    }

    pub fn update<T>(change: impl FnOnce(&mut Vec<TransferRecord>) -> T) -> Result<T> {
        let dir = config_dir()?;
        let _lock = ProcessLock::wait(&dir, "transfers")?;
        let mut records = Self::load()?;
        let result = change(&mut records);
        prune(&mut records);
        records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.created_at.cmp(&a.created_at)));
        let text = serde_json::to_string_pretty(&StoreFile { transfers: records })?;
        replace_file(&dir.join(HISTORY_FILE), &text)?;
        Ok(result)
    }

    /// 按 `(id, direction)` 更新或插入一条记录。
    pub fn upsert(record: TransferRecord) -> Result<()> {
        Self::update(|records| {
            if let Some(existing) = records
                .iter_mut()
                .find(|r| r.id == record.id && r.direction == record.direction)
            {
                let created_at = existing.created_at;
                *existing = record;
                existing.created_at = created_at;
            } else {
                records.push(record);
            }
        })
    }

    /// 移除指定 ID 的记录；如果是未完成的接收记录，同时清理对应的断点续传暂存目录。
    pub fn remove(id: &str) -> Result<bool> {
        validate_transfer_id(id)?;
        let removed = Self::update(|records| {
            let mut removed = Vec::new();
            let mut kept = Vec::with_capacity(records.len());
            for r in records.drain(..) {
                if r.id == id {
                    removed.push(r);
                } else {
                    kept.push(r);
                }
            }
            *records = kept;
            removed
        })?;
        for rec in &removed {
            if rec.direction == Direction::Receive && rec.status != TransferStatus::Completed {
                cleanup_staging_for(rec);
            }
        }
        Ok(!removed.is_empty())
    }

    /// 清除所有已完成的记录（保留正在进行或暂停可续传的记录）。
    pub fn clear_completed() -> Result<usize> {
        Self::update(|records| {
            let before = records.len();
            records.retain(|r| r.status != TransferStatus::Completed);
            before - records.len()
        })
    }
}

fn cleanup_staging_for(rec: &TransferRecord) {
    let base = rec
        .save_dir
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| TransferConfig::load().ok()?.resolved_receive_dir().ok());
    if let Some(base) = base {
        let staging = staging_dir(&base, &rec.id);
        let _ = fs::remove_dir_all(staging);
    }
}

/// 某次传输的断点续传暂存目录。
pub fn staging_dir(receive_dir: &Path, transfer_id: &str) -> PathBuf {
    receive_dir.join(INCOMING_DIR).join(transfer_id)
}

fn prune(records: &mut Vec<TransferRecord>) {
    if records.len() <= MAX_HISTORY {
        return;
    }
    records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let mut active = Vec::new();
    let mut finished = Vec::new();
    for r in records.drain(..) {
        if r.status == TransferStatus::Running || r.status == TransferStatus::Paused {
            active.push(r);
        } else {
            finished.push(r);
        }
    }
    let keep_finished = MAX_HISTORY.saturating_sub(active.len());
    finished.truncate(keep_finished);
    records.extend(active);
    records.extend(finished);
}

/// 修改传输配置（保存目录 / 开关）并返回生效后的配置。
pub fn set_config(dir: Option<String>, enabled: Option<bool>) -> Result<EffectiveConfig> {
    let mut cfg = TransferConfig::load()?;
    if let Some(dir) = dir {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            cfg.receive_dir = None;
        } else {
            let expanded = expand_tilde(trimmed);
            if !expanded.is_absolute() {
                bail!("接收目录必须是绝对路径：{trimmed}");
            }
            cfg.receive_dir = Some(expanded.to_string_lossy().into_owned());
        }
    }
    if let Some(enabled) = enabled {
        cfg.enabled = enabled;
    }
    cfg.save()?;
    cfg.effective()
}
