use super::source::Target;
use super::*;
use crate::transfer::protocol::{hex_encode, BATCH_FILES};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::File;

pub(super) const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(120);
const STORE_SAVE_INTERVAL: Duration = Duration::from_millis(500);
// 按实际帧大小限制未确认的数据量，避免高延迟路径上每批都停下来等待。
const BATCH_BYTES: usize = 1024 * 1024;

struct Pending {
    last: usize,
    count: u64,
    bytes: usize,
}

#[derive(Default)]
struct Batch {
    frames: Vec<u8>,
    indices: Vec<usize>,
    file_bytes: u64,
    wire_bytes: u64,
}

impl Batch {
    fn push(&mut self, target: &Target, offset: u64, data: &[u8]) -> Result<()> {
        let index = target.index;
        let size = target.local.entry.size;
        let sha256 = hex_encode(&Sha256::digest(data));
        self.frames.extend(encode_msg(&ClientMsg::FileStart {
            index,
            offset,
            size,
        })?);
        self.frames.extend_from_slice(data);
        self.frames
            .extend(encode_msg(&ClientMsg::FileEnd { index, sha256 })?);
        self.indices.push(index);
        self.file_bytes += size;
        self.wire_bytes += data.len() as u64;
        Ok(())
    }
}

pub(super) struct Payload<'a> {
    record: &'a mut TransferRecord,
    input: &'a Inputs<'a>,
    buffer: Vec<u8>,
    last_emit: Instant,
    last_store: Instant,
    window_bytes: u64,
    speed: u64,
    batch: Batch,
    batch_ack: bool,
    pending: VecDeque<Pending>,
    outstanding: usize,
}

impl<'a> Payload<'a> {
    pub(super) fn new(
        record: &'a mut TransferRecord,
        input: &'a Inputs<'a>,
        batch_ack: bool,
    ) -> Self {
        Self {
            record,
            input,
            buffer: vec![0; CHUNK_SIZE],
            last_emit: Instant::now(),
            last_store: Instant::now(),
            window_bytes: 0,
            speed: 0,
            batch: Batch::default(),
            batch_ack,
            pending: VecDeque::new(),
            outstanding: 0,
        }
    }

    pub(super) fn send_files(
        &mut self,
        stream: &mut (impl Read + Write),
        resume_map: &HashMap<usize, ResumeEntry>,
    ) -> Result<(), SendOutcome> {
        let result = self.send_pending_files(stream, resume_map);
        if matches!(result, Ok(()) | Err(SendOutcome::Paused)) {
            self.drain(stream)?;
        }
        result
    }

    fn send_pending_files(
        &mut self,
        stream: &mut (impl Read + Write),
        resume_map: &HashMap<usize, ResumeEntry>,
    ) -> Result<(), SendOutcome> {
        for (index, local) in self.input.scan.files.iter().enumerate() {
            self.input.check_pause()?;
            let resume = resume_map.get(&index);
            if matches!(resume, Some(ResumeEntry::Complete { .. })) {
                continue;
            }
            self.file(
                stream,
                Target {
                    index,
                    local,
                    resume,
                },
            )?;
        }
        self.flush_batch(stream)
    }

    fn file(
        &mut self,
        stream: &mut (impl Read + Write),
        target: Target<'_>,
    ) -> Result<(), SendOutcome> {
        let size = target.local.entry.size;
        let small = size <= CHUNK_SIZE as u64 && target.resume.is_none();
        if !small {
            self.flush_batch(stream)?;
            self.drain(stream)?;
        }
        let first = self.record.current_file.is_none();
        self.record.current_file = Some(target.local.entry.path.clone());
        if first || matches!(target.resume, Some(ResumeEntry::Partial { .. })) {
            self.emit();
        }
        let (mut file, offset, hasher) = target.open()?;
        self.input.check_pause()?;
        if small {
            let data = &mut self.buffer[..size as usize];
            file.read_exact(data)
                .with_context(|| format!("读取文件 {} 失败", target.local.entry.path))?;
            self.batch.push(&target, offset, data)?;
            if self.batch.indices.len() >= BATCH_FILES || self.batch.frames.len() >= BATCH_BYTES {
                self.flush_batch(stream)?;
            }
            return Ok(());
        }
        self.stream_file(stream, target, (file, offset, hasher))
    }

    fn flush_batch(&mut self, stream: &mut (impl Read + Write)) -> Result<(), SendOutcome> {
        if self.batch.indices.is_empty() {
            return Ok(());
        }
        self.input.check_pause()?;
        let batch = std::mem::take(&mut self.batch);
        if self.batch_ack {
            let count = batch.indices.len();
            let last = *batch.indices.last().context("空传输批次")?;
            stream.write_all(&encode_msg(&ClientMsg::BatchStart { count })?)?;
            let bytes = batch.frames.len();
            self.pending.push_back(Pending {
                last,
                count: count as u64,
                bytes,
            });
            self.outstanding += bytes;
        }
        stream.write_all(&batch.frames)?;
        stream.flush()?;
        self.record.transferred_bytes += batch.file_bytes;
        self.window_bytes += batch.wire_bytes;
        self.report(true)?;
        if self.batch_ack {
            while self.outstanding >= BATCH_BYTES {
                self.confirm_next(stream)?;
            }
        } else {
            // 旧版仍按文件确认，避免积压大量回复。
            for index in batch.indices {
                confirm(stream, index, &self.record.peer)?;
                self.record.completed_files += 1;
            }
        }
        self.report(!self.batch_ack)?;
        Ok(())
    }

    fn confirm_next(&mut self, stream: &mut impl Read) -> Result<(), SendOutcome> {
        let pending = self.pending.pop_front().context("缺少待确认的传输批次")?;
        confirm(stream, pending.last, &self.record.peer)?;
        self.record.completed_files += pending.count;
        self.outstanding -= pending.bytes;
        self.report(self.pending.is_empty())?;
        Ok(())
    }

    fn drain(&mut self, stream: &mut impl Read) -> Result<(), SendOutcome> {
        while !self.pending.is_empty() {
            self.confirm_next(stream)?;
        }
        Ok(())
    }

    fn stream_file(
        &mut self,
        stream: &mut (impl Read + Write),
        target: Target<'_>,
        source: (File, u64, Sha256),
    ) -> Result<(), SendOutcome> {
        let (mut file, offset, mut hasher) = source;
        let index = target.index;
        let size = target.local.entry.size;
        write_msg(
            stream,
            &ClientMsg::FileStart {
                index,
                offset,
                size,
            },
        )?;
        self.record.transferred_bytes += offset;
        let mut remaining = size - offset;
        while remaining > 0 {
            self.input.check_pause()?;
            let want = remaining.min(self.buffer.len() as u64) as usize;
            file.read_exact(&mut self.buffer[..want])
                .with_context(|| format!("读取文件 {} 失败", target.local.entry.path))?;
            stream.write_all(&self.buffer[..want])?;
            hasher.update(&self.buffer[..want]);
            let first_chunk = remaining == size - offset;
            remaining -= want as u64;
            self.window_bytes += want as u64;
            self.record.transferred_bytes += want as u64;
            self.report(first_chunk)?;
        }
        let sha256 = hex_encode(&hasher.finalize());
        write_msg(stream, &ClientMsg::FileEnd { index, sha256 })?;
        confirm(stream, index, &self.record.peer)?;
        self.record.completed_files += 1;
        self.report(true)?;
        Ok(())
    }

    fn report(&mut self, force: bool) -> Result<()> {
        let elapsed = self.last_store.elapsed();
        if elapsed >= STORE_SAVE_INTERVAL {
            self.speed = (self.window_bytes as f64 / elapsed.as_secs_f64()) as u64;
            self.window_bytes = 0;
            self.last_store = Instant::now();
            self.record.updated_at = now_unix();
            TransferStore::upsert(self.record.clone())?;
        }
        if force || self.last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
            self.emit();
        }
        Ok(())
    }

    fn emit(&mut self) {
        emit(
            self.input.opts.json,
            &SendEvent::Progress {
                id: self.record.id.clone(),
                transferred_bytes: self.record.transferred_bytes,
                total_bytes: self.record.total_bytes,
                completed_files: self.record.completed_files,
                total_files: self.record.total_files,
                current_file: self.record.current_file.clone(),
                speed_bps: self.speed,
            },
        );
        self.last_emit = Instant::now();
    }
}

fn confirm(stream: &mut impl Read, expected: usize, machine: &str) -> Result<()> {
    match read_msg(stream)? {
        ServerMsg::FileAck {
            index, ok: true, ..
        } if index == expected => Ok(()),
        ServerMsg::FileAck { error, .. } => bail!(
            "{machine}：{}",
            error.unwrap_or_else(|| "文件校验失败".into())
        ),
        ServerMsg::Error { message } => bail!("{machine}：{message}"),
        other => bail!("收到意外的确认消息：{other:?}"),
    }
}
