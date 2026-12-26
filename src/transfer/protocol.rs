//! 文件传输的线协议、路径安全校验与断点续传辅助函数。
//!
//! 帧格式：4 字节大端无符号长度 + UTF-8 JSON 载荷（上限 64 MiB）。
//! 文件主体在 `FileStart` 与 `FileEnd` 之间直接发送 `size - offset` 字节的原始流。

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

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
    let payload = serde_json::to_vec(msg).context("序列化传输消息失败")?;
    if payload.len() > MAX_MESSAGE_BYTES {
        bail!("传输清单过大（超过 {} MiB）", MAX_MESSAGE_BYTES / (1024 * 1024));
    }
    let len = (payload.len() as u32).to_be_bytes();
    writer.write_all(&len)?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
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

/// 校验单个名称（顶层文件或文件夹名）是否安全。
pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." {
        bail!("非法文件名：{name:?}");
    }
    if name.contains(['/', '\\', '\0']) {
        bail!("文件名不能包含路径分隔符：{name:?}");
    }
    if name.chars().any(|c| c.is_control()) {
        bail!("文件名不能包含控制字符：{name:?}");
    }
    if is_windows_forbidden_component(name) {
        bail!("文件名包含不受支持的字符：{name:?}");
    }
    Ok(())
}

/// 校验以 `/` 分隔的相对路径是否安全（防路径穿越、绝对路径、盘符等）。
pub fn validate_rel_path(rel: &str) -> Result<()> {
    if rel.is_empty() || rel.starts_with('/') || rel.ends_with('/') {
        bail!("非法相对路径：{rel:?}");
    }
    for part in rel.split('/') {
        validate_name(part)?;
    }
    Ok(())
}

fn is_windows_forbidden_component(part: &str) -> bool {
    // 禁止盘符（如 C:）或控制字符；在 Windows 上额外禁止非法字符。
    if part.len() >= 2 && part.as_bytes()[0].is_ascii_alphabetic() && part.as_bytes()[1] == b':' {
        return true;
    }
    if cfg!(windows) {
        if part.contains(['<', '>', ':', '"', '|', '?', '*']) {
            return true;
        }
        if part.ends_with(['.', ' ']) {
            return true;
        }
    }
    false
}

/// 把校验过的相对路径拼接到基准目录 `base` 下。
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf> {
    validate_rel_path(rel)?;
    let mut out = base.to_path_buf();
    for part in rel.split('/') {
        out.push(part);
    }
    Ok(out)
}

/// 在 `dir` 中为 `name` 分配一个不与现有文件/目录冲突的目标路径。
/// 例如：`foo.txt` → `foo (1).txt`，`folder` → `folder (1)`。
pub fn unique_dest_path(dir: &Path, name: &str, is_dir: bool) -> Result<PathBuf> {
    validate_name(name)?;
    let first = dir.join(name);
    if !first.exists() {
        return Ok(first);
    }
    let (stem, ext) = if is_dir {
        (name, "")
    } else {
        split_filename(name)
    };
    for i in 1..=10_000 {
        let candidate = if ext.is_empty() {
            dir.join(format!("{stem} ({i})"))
        } else {
            dir.join(format!("{stem} ({i}).{ext}"))
        };
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    bail!("目标目录中同名文件过多：{name}");
}

fn split_filename(name: &str) -> (&str, &str) {
    // 保留隐藏文件如 `.env` 整体作为 stem，而 `.tar.gz` 拆分最后一个后缀。
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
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
mod tests {
    use super::*;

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
            assert!(validate_rel_path(bad).is_err(), "accepted unsafe path: {bad:?}");
        }
        for good in ["a.txt", "folder/sub/file.bin", ".env", "中文目录/报告 (1).pdf"] {
            assert!(validate_rel_path(good).is_ok(), "rejected valid path: {good:?}");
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
}
