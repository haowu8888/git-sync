//! 文件传输的线协议、路径安全校验与断点续传辅助函数。
//!
//! 帧格式：4 字节大端无符号长度 + UTF-8 JSON 载荷（上限 64 MiB）。
//! 文件主体在 `FileStart` 与 `FileEnd` 之间直接发送 `size - offset` 字节的原始流。

use std::fs::File;
use std::io::{self, Read, Write};
mod paths;
pub use paths::{safe_join, unique_dest_path, validate_name, validate_rel_path};

use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 复用 `control` 端口时的握手行。
pub const HANDSHAKE_LINE: &str = "gitsync/1\ttransfer\t1";
/// 单条 JSON 控制消息上限（足以容纳数万个文件的清单）。
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// 流式读写缓冲区大小。
pub const CHUNK_SIZE: usize = 64 * 1024;
/// 仅向声明支持批量确认的接收端发送 BatchStart。仍逐个校验文件和断点。
pub(crate) const BATCH_FILES: usize = 64;

/// 顶层发送项（文件或文件夹）的摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// 清单中的单个文件条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// 以 `/` 分隔的相对路径，首个路径段对应某个 `RootEntry::name`。
    pub path: String,
    pub size: u64,
    /// 修改时间（Unix 秒），用于判断断点续传期间源文件是否被修改。
    pub mtime: i64,
    /// Unix 权限位（仅低 12 位，主要用于保留可执行权限）。
    #[serde(default)]
    pub mode: u32,
}

/// 客户端发往服务端的控制消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Init {
        transfer_id: String,
        title: String,
        roots: Vec<RootEntry>,
        dirs: Vec<String>,
        files: Vec<FileEntry>,
    },
    BatchStart {
        count: usize,
    },
    FileStart {
        index: usize,
        offset: u64,
        size: u64,
    },
    FileEnd {
        index: usize,
        sha256: String,
    },
    Finish,
}

/// 服务端针对单个文件返回的断点续传状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ResumeEntry {
    Complete {
        index: usize,
    },
    Partial {
        index: usize,
        offset: u64,
        prefix_sha256: String,
    },
}

/// 服务端发往客户端的控制消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    ResumePlan {
        entries: Vec<ResumeEntry>,
        #[serde(default)]
        batch_ack: bool,
    },
    FileAck {
        index: usize,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Finished {
        saved_paths: Vec<String>,
    },
    Error {
        message: String,
    },
}

/// 写入一条长度前缀 JSON 消息并立即刷新。
pub fn write_msg<T: Serialize>(writer: &mut impl Write, msg: &T) -> Result<()> {
    writer.write_all(&encode_msg(msg)?)?;
    writer.flush()?;
    Ok(())
}

pub(crate) fn encode_msg<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(msg).context("序列化传输消息失败")?;
    if payload.len() > MAX_MESSAGE_BYTES {
        bail!(
            "传输清单过大（超过 {} MiB）",
            MAX_MESSAGE_BYTES / (1024 * 1024)
        );
    }
    let len = (payload.len() as u32).to_be_bytes();
    Ok([len.as_slice(), &payload].concat())
}

/// 读取一条长度前缀 JSON 消息。
pub fn read_msg<T: DeserializeOwned>(reader: &mut impl Read) -> Result<T> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_MESSAGE_BYTES {
        bail!("收到异常长度的传输消息（{len} 字节）");
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    serde_json::from_slice(&buf).context("解析传输消息失败")
}

/// 计算本地文件前 `len` 字节的 SHA-256（返回十六进制字符串与增量 hasher）。
/// 返回时文件读取位置正好停在 `len` 处，方便直接续读或续写。
pub fn hash_prefix(file: &mut File, len: u64) -> io::Result<(String, Sha256)> {
    let mut hasher = Sha256::new();
    let mut remaining = len;
    let mut buf = vec![0u8; CHUNK_SIZE];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = file.read(&mut buf[..to_read])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "文件长度短于预期",
            ));
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    let hex = hex_encode(&hasher.clone().finalize());
    Ok((hex, hasher))
}

/// 计算字节切片的小写十六进制编码。
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// 根据发送方机器名、目标机器名和待传清单生成稳定的 `transfer_id`（32 位十六进制）。
/// 同一批未修改的文件/文件夹再次发给同一台机器时会生成相同的 ID，从而自动触发断点续传。
pub fn compute_transfer_id(
    sender_machine: &str,
    target_machine: &str,
    roots: &[RootEntry],
    dirs: &[String],
    files: &[FileEntry],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"gitsync-transfer-v1\0");
    hasher.update(sender_machine.as_bytes());
    hasher.update(b"\0");
    hasher.update(target_machine.as_bytes());
    hasher.update(b"\0");
    for root in roots {
        hasher.update(root.name.as_bytes());
        hasher.update(if root.is_dir { b"/d\0" } else { b"/f\0" });
    }
    for dir in dirs {
        hasher.update(dir.as_bytes());
        hasher.update(b"\0");
    }
    for file in files {
        hasher.update(file.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(file.size.to_le_bytes());
        hasher.update(file.mtime.to_le_bytes());
    }
    let digest = hasher.finalize();
    hex_encode(&digest[..16])
}

/// 校验 `transfer_id` 格式（仅允许小写十六进制或 ASCII 字母数字与 `-`/`_`，防路径穿越）。
pub fn validate_transfer_id(id: &str) -> Result<()> {
    if !(8..=64).contains(&id.len())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("无效的传输 ID：{id:?}");
    }
    Ok(())
}

/// 把路径列表汇总为简短标题。
pub fn build_title(roots: &[RootEntry]) -> String {
    match roots {
        [] => "空传输".to_string(),
        [only] => only.name.clone(),
        [first, ..] => format!("{} 等 {} 项", first.name, roots.len()),
    }
}

#[cfg(test)]
mod tests;
