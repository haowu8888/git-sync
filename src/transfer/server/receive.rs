use super::*;
use crate::transfer::protocol::{hex_encode, BATCH_FILES};
use sha2::{Digest, Sha256};
use staging::{apply_mode, CompletedFile};
use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom};

struct Start {
    index: usize,
    offset: u64,
    size: u64,
}

// 旧客户端独立发送 FileStart，仍逐个回复。新版每批仅在全部校验成功后回复末尾索引。
pub(super) fn receive_group(
    session: &mut Session,
    stream: &mut (impl Read + Write),
    message: ClientMsg,
) -> Result<bool> {
    let (count, mut first) = match message {
        ClientMsg::BatchStart { count } if (1..=BATCH_FILES).contains(&count) => (count, None),
        ClientMsg::FileStart { .. } => (1, Some(message)),
        _ => bail!("无效的传输批次"),
    };
    for position in 1..=count {
        let command = match first.take() {
            Some(start) => start,
            None => read_msg(stream)?,
        };
        let ClientMsg::FileStart {
            index,
            offset,
            size,
        } = command
        else {
            bail!("批次内期望 file_start");
        };
        let start = Start {
            index,
            offset,
            size,
        };
        let received = receive_file(session, stream, start).with_context(|| {
            session.files.get(index).map_or_else(
                || format!("接收文件索引 {index} 失败"),
                |entry| format!("接收文件 {} 失败", entry.path),
            )
        })?;
        if !received {
            return Ok(false);
        }
        if position == count {
            write_msg(
                stream,
                &ServerMsg::FileAck {
                    index,
                    ok: true,
                    error: None,
                },
            )?;
        }
    }
    Ok(true)
}

fn open_file(dest: &std::path::Path, offset: u64) -> Result<(File, Sha256)> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dest)
        .with_context(|| format!("打开接收文件 {} 失败", dest.display()))?;
    if file.metadata()?.len() < offset {
        bail!("断点偏移超过本地已接收长度：{}", dest.display());
    }
    file.set_len(offset)?;
    if offset == 0 {
        return Ok((file, Sha256::new()));
    }
    file.seek(SeekFrom::Start(0))?;
    let (_, hasher) = hash_prefix(&mut file, offset)?;
    Ok((file, hasher))
}

fn receive_file(
    session: &mut Session,
    stream: &mut (impl Read + Write),
    start: Start,
) -> Result<bool> {
    let Start {
        index,
        offset,
        size,
    } = start;
    let entry = session.files.get(index).context("文件索引越界")?.clone();
    if size != entry.size || offset > size {
        bail!("文件大小或偏移量与清单不一致：{}", entry.path);
    }
    let dest = safe_join(&session.data_dir, &entry.path)?;
    let (mut file, mut hasher) = open_file(&dest, offset)?;
    session.record.current_file = Some(entry.path.clone());
    session.record.transferred_bytes = session.completed_bytes + offset;
    let mut remaining = size - offset;
    let mut buf = vec![0u8; CHUNK_SIZE];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let n = stream.read(&mut buf[..want])?;
        if n == 0 {
            file.flush()?;
            return Ok(false);
        }
        file.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        remaining -= n as u64;
        session.record.transferred_bytes += n as u64;
        if session.last_report.elapsed() >= PROGRESS_INTERVAL {
            session.report()?;
        }
    }
    file.flush()?;
    drop(file);
    let actual = hex_encode(&hasher.finalize());
    if verify_end(stream, index)? != actual {
        fs::remove_file(&dest)?;
        bail!("文件 {} 校验和不一致", entry.path);
    }
    apply_mode(&dest, entry.mode);
    session.commit(entry, actual)?;
    Ok(true)
}

fn verify_end(stream: &mut impl Read, index: usize) -> Result<String> {
    let ClientMsg::FileEnd { index: end, sha256 } = read_msg(stream)? else {
        bail!("协议错误：期望 file_end");
    };
    if end != index {
        bail!("协议错误：file_end 索引不匹配");
    }
    Ok(sha256)
}

impl Session {
    fn commit(&mut self, entry: FileEntry, sha256: String) -> Result<()> {
        self.state.completed.insert(
            entry.path,
            CompletedFile {
                size: entry.size,
                mtime: entry.mtime,
                sha256,
            },
        );
        self.record.completed_files += 1;
        self.completed_bytes += entry.size;
        // 未落盘的已完成文件仍可通过前缀校验恢复，避免每个小文件都重写整份清单。
        if self.last_report.elapsed() >= PROGRESS_INTERVAL || self.record.completed_files == 1 {
            self.state.save(&self.state_file)?;
            self.report()?;
        }
        Ok(())
    }
}
