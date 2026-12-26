mod payload;

use super::*;
use std::collections::HashMap;
use std::env;
use std::io::BufRead;
use std::net::{IpAddr, TcpStream};
use std::time::{Duration, Instant};

use crate::connect::dial;
use crate::control::PORT as CONTROL_PORT;
use crate::transfer::protocol::{
    encode_msg, read_msg, write_msg, ClientMsg, ResumeEntry, ServerMsg, CHUNK_SIZE, HANDSHAKE_LINE,
};
use crate::trust::TrustList;
use payload::Payload;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const PAUSE_POLL: Duration = Duration::from_millis(200);
const MAX_ANSWER: usize = 1024;
type TransferStream<'a> = rustls::Stream<'a, rustls::ClientConnection, TcpStream>;

pub(super) struct Inputs<'a> {
    pub opts: &'a SendOptions,
    pub scan: &'a ScanResult,
    pub files: Vec<FileEntry>,
    pub cancel: &'a AtomicBool,
}

impl Inputs<'_> {
    fn check_pause(&self) -> Result<(), SendOutcome> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(SendOutcome::Paused);
        }
        Ok(())
    }

    fn stage(&self, id: &str, stage: String) {
        emit(
            self.opts.json,
            &SendEvent::Preparing {
                id: id.to_string(),
                stage,
            },
        );
    }

    fn manifest(
        &mut self,
        stream: &mut impl Write,
        record: &TransferRecord,
    ) -> Result<(), SendOutcome> {
        let frame = encode_msg(&ClientMsg::Init {
            transfer_id: record.id.clone(),
            title: record.title.clone(),
            roots: self.scan.roots.clone(),
            dirs: self.scan.dirs.clone(),
            files: std::mem::take(&mut self.files),
        })?;
        let mut reported = Instant::now();
        self.stage(&record.id, "正在发送文件清单".into());
        for (i, chunk) in frame.chunks(CHUNK_SIZE).enumerate() {
            self.check_pause()?;
            stream.write_all(chunk)?;
            if reported.elapsed() >= payload::PROGRESS_EMIT_INTERVAL {
                let percent = ((i + 1) * CHUNK_SIZE).min(frame.len()) * 100 / frame.len();
                self.stage(&record.id, format!("正在发送文件清单（{percent}%）"));
                reported = Instant::now();
            }
        }
        stream.flush()?;
        self.stage(&record.id, "等待接收端确认清单和断点".into());
        Ok(())
    }
}

pub(super) fn send(mut input: Inputs<'_>, record: &mut TransferRecord) -> Result<(), SendOutcome> {
    input.check_pause()?;
    let machine = &input.opts.machine;
    input.stage(&record.id, format!("正在连接 {machine}"));
    let addr = peer_control_addr(machine)?;
    let line = format!("{HANDSHAKE_LINE}\n");
    let (mut conn, mut sock, answer) = dial(machine, &addr, &line, MAX_ANSWER, HANDSHAKE_TIMEOUT)?;
    if let Some(reason) = answer.strip_prefix("error ") {
        return Err(SendOutcome::Failed(anyhow::anyhow!("{machine}：{reason}")));
    }
    if answer != "ok" {
        return Err(SendOutcome::Failed(anyhow::anyhow!(
            "{machine}（{addr}）返回了无法识别的内容"
        )));
    }
    sock.set_nodelay(true)?;
    sock.set_read_timeout(Some(IDLE_TIMEOUT))?;
    sock.set_write_timeout(Some(IDLE_TIMEOUT))?;
    let mut stream = rustls::Stream::new(&mut conn, &mut sock);
    let outcome = exchange(&mut input, &mut stream, record);
    // 文件正文没有帧边界。仅主动暂停和正常结束发送 TLS 关闭通知。
    if matches!(outcome, Ok(()) | Err(SendOutcome::Paused)) {
        conn.send_close_notify();
        if matches!(outcome, Err(SendOutcome::Paused)) {
            conn.complete_io(&mut sock)?;
        } else {
            // 对端已确认文件保存，关闭阶段的网络错误不应让用户重复发送。
            let _ = conn.complete_io(&mut sock);
        }
    }
    outcome
}

fn exchange(
    input: &mut Inputs<'_>,
    stream: &mut TransferStream<'_>,
    record: &mut TransferRecord,
) -> Result<(), SendOutcome> {
    input.manifest(stream, record)?;
    wait_for_plan(stream, input)?;
    let entries = resume_plan(stream, &record.peer)?;
    let mut resume_map = HashMap::new();
    for entry in entries {
        let index = match entry {
            ResumeEntry::Complete { index } => {
                let file = input.scan.files.get(index).context("断点文件索引越界")?;
                record.completed_files += 1;
                record.transferred_bytes += file.entry.size;
                index
            }
            ResumeEntry::Partial { index, .. } => index,
        };
        resume_map.insert(index, entry);
    }
    let mut payload = Payload::new(record, input);
    for (index, local) in input.scan.files.iter().enumerate() {
        input.check_pause()?;
        let resume = resume_map.get(&index);
        if matches!(resume, Some(ResumeEntry::Complete { .. })) {
            continue;
        }
        payload.file(
            stream,
            payload::Target {
                index,
                local,
                resume,
            },
        )?;
    }
    payload.flush_batch(stream)?;
    input.check_pause()?;
    input.stage(&record.id, "等待接收端保存文件".into());
    write_msg(stream, &ClientMsg::Finish)?;
    match read_msg(stream)? {
        ServerMsg::Finished { .. } => Ok(()),
        ServerMsg::Error { message } => Err(SendOutcome::Failed(anyhow::anyhow!(
            "{}：{message}",
            record.peer
        ))),
        other => Err(SendOutcome::Failed(anyhow::anyhow!(
            "收到意外的结束消息：{other:?}"
        ))),
    }
}

// 接收端可能正在检查大量断点。只在首字节到达前轮询，避免重读半个消息帧。
fn wait_for_plan(stream: &mut TransferStream<'_>, input: &Inputs<'_>) -> Result<(), SendOutcome> {
    stream.sock.set_read_timeout(Some(PAUSE_POLL))?;
    let start = Instant::now();
    loop {
        input.check_pause()?;
        match stream.fill_buf() {
            Ok(_) => break,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) && start.elapsed() < IDLE_TIMEOUT =>
            {
                continue
            }
            Err(err) => return Err(err.into()),
        }
    }
    stream.sock.set_read_timeout(Some(IDLE_TIMEOUT))?;
    Ok(())
}

fn resume_plan(stream: &mut impl Read, machine: &str) -> Result<Vec<ResumeEntry>> {
    match read_msg(stream)? {
        ServerMsg::ResumePlan { entries } => Ok(entries),
        ServerMsg::Error { message } => bail!("{machine}：{message}"),
        other => bail!("收到意外的断点续传响应：{other:?}"),
    }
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
