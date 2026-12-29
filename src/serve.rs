//! 通过 gitsync 传输向已配对的对端提供本仓库（DESIGN.md §11）。
//! `gitsync watch` 监听一个 TCP 端口；对每个连接：
//!
//! 1. TLS 1.3；对端密钥必须在信任列表中，否则在运行任何其他东西之前就断开连接。
//! 2. 一行请求 `gitsync/1 upload-pack <repo id>`，以 `ok` 或 `error <reason>`
//!    应答（这样拉取方可以说明出了什么问题）。
//! 3. 对本仓库运行 `git upload-pack`，并与连接对接。
//!
//! 另一种请求 `gitsync/1 changed <repo id>` 不传输数据，只表示“我有新内容，请来拉取”：
//! 用于 mDNS 到不了的网络（例如 Tailscale）。
//!
//! 只会启动 upload-pack（绝不启动 receive-pack 或 shell），因此已配对的对端
//! 只能读取本仓库，不能做其他任何事。

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use rustls::{Connection, ServerConnection};
use tracing::{debug, info, warn};

use crate::allow::Allowed;
use crate::discovery::repo_id;
use crate::git::Git;
use crate::identity::Identity;
use crate::text::{exit_text, io_text};
use crate::tls::{pump, server_config, Accept, Pinned};
use crate::trust::TrustList;

/// 协议名和版本。
pub const PROTOCOL: &str = "gitsync/1";
const MAX_CONNECTIONS: usize = 8;
pub(crate) const MAX_LINE: usize = 256;
/// 用于握手和请求行。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// git 开始运行之后：拉取停滞这么久就放弃。
const IDLE_TIMEOUT: Duration = Duration::from_secs(600);

/// 对端可以请求的事情。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// 拉取仓库。
    UploadPack,
    /// 通知本机：对端有新内容。
    Changed,
}

impl Request {
    fn word(self) -> &'static str {
        match self {
            Request::UploadPack => "upload-pack",
            Request::Changed => "changed",
        }
    }

    /// 针对 `repo` 的请求行。
    pub fn line(self, repo: &str) -> String {
        format!("{PROTOCOL} {} {repo}\n", self.word())
    }
}

/// 未配置端口时，某个仓库使用的监听端口。由仓库 id 推导，因此两台机器无需配置
/// 就能知道对方的端口，不同仓库也基本不会冲突。范围避开了系统的临时端口。
pub fn default_port(repo: &str) -> u16 {
    let id = repo.get(..8).unwrap_or(repo);
    let n = u32::from_str_radix(id, 16).unwrap_or(0);
    20_000 + (n % 10_000) as u16
}

/// 请求行中的请求类型和仓库 id，或该请求无效的原因。
pub fn parse_request(line: &str) -> Result<(Request, &str), String> {
    let parts: Vec<&str> = line.trim_end_matches(['\r', '\n']).split(' ').collect();
    match parts.as_slice() {
        [PROTOCOL, word @ ("upload-pack" | "changed"), repo]
            if (1..=64).contains(&repo.len()) && repo.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            let request = if *word == "changed" {
                Request::Changed
            } else {
                Request::UploadPack
            };
            Ok((request, repo))
        }
        [PROTOCOL, ..] => Err("不支持的请求".into()),
        _ => Err("协议版本不受支持，请在两台机器上都更新 gitsync".into()),
    }
}

/// 读取一行以 `\n` 结尾、最多 `max` 字节的内容；逐字节读取，
/// 以免消耗后面的数据。
pub fn read_line(stream: &mut impl Read, max: usize) -> std::io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while line.len() < max {
        if stream.read(&mut byte)? == 0 {
            break;
        }
        if byte[0] == b'\n' {
            return Ok(String::from_utf8_lossy(&line).into_owned());
        }
        line.push(byte[0]);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "没有收到完整的请求",
    ))
}

/// 收到对端“有新内容”的通知时调用，参数是对端的机器 id。
pub type OnChanged = Box<dyn Fn(&str) + Send + Sync>;

/// 开始监听并在后台提供服务，返回端口号。未指定 `port` 时使用 [`default_port`]，
/// 如果它已被占用或被系统保留，则先在 20000–29999 内寻找可用端口，最后再回退到系统分配端口。
pub fn start(git: &Git, port: Option<u16>, on_changed: OnChanged) -> Result<u16> {
    Allowed::load()?; // 配置有误时在启动时就报告
    let identity = Arc::new(Identity::load_or_create()?);
    let (listeners, port) = match (port, repo_id(git)?) {
        (Some(port), _) => listen(port)?,
        (None, None) => listen(0)?,
        (None, Some(repo)) => {
            let port = default_port(&repo);
            listen(port).or_else(|err| {
                let bound = bind_fallback(port)?;
                warn!(
                    "{err:#}；已改用端口 {}（已配对的新版 gitsync 会通过后台服务自动发现该端口）",
                    bound.1
                );
                Ok::<_, anyhow::Error>(bound)
            })?
        }
    };
    let server = Server {
        git: git.clone(),
        identity,
        gate: Gate::default(),
        on_changed,
    };
    accept(listeners, move |sock| server.handle(sock));
    Ok(port)
}

/// 默认端口不可用时，先在 20000–29999 内按 101 步进寻找可用端口（可快速跳出 Windows
/// Hyper-V / WSL 按 100 个端口一段划分的系统保留段），都失败时再回退到 `listen(0)`。
fn bind_fallback(default: u16) -> Result<(Vec<TcpListener>, u16)> {
    for step in 1..=30u16 {
        let port = 20_000 + ((default.saturating_sub(20_000) + step * 101) % 10_000);
        if let Ok(bound) = listen(port) {
            return Ok(bound);
        }
    }
    listen(0)
}

/// 在 `port`（0 表示任意空闲端口）上同时监听 IPv6 和 IPv4，返回监听器和端口。
/// 在 Linux 和 macOS 上，一个 `[::]` 套接字可同时接受两者；Windows 上 `[::]` 只接受 IPv6，
/// 因此在 Windows 上先确保 IPv4 绑定成功（避免 IPv4 端口被系统保留时静默退化成仅 IPv6），
/// 再在同一端口上尽力绑定 IPv6。
pub fn listen(port: u16) -> Result<(Vec<TcpListener>, u16)> {
    let v4 = |port| TcpListener::bind(SocketAddr::from(([0u8; 4], port)));
    let v6 = |port| TcpListener::bind(SocketAddr::from(([0u16; 8], port)));
    if cfg!(windows) {
        let v4 = v4(port).map_err(|err| anyhow!("监听 TCP 端口 {port} 失败：{}", io_text(&err)))?;
        let port = v4.local_addr()?.port();
        let mut listeners = vec![v4];
        if let Ok(v6) = v6(port) {
            listeners.push(v6);
        }
        return Ok((listeners, port));
    }
    match v6(port) {
        Ok(v6) => {
            let port = v6.local_addr()?.port();
            let mut listeners = vec![v6];
            // 如果 [::] 已经覆盖 IPv4，这里会失败（地址已被占用）。
            if let Ok(v4) = v4(port) {
                listeners.push(v4);
            }
            Ok((listeners, port))
        }
        // 本机没有 IPv6。
        Err(_) => {
            let v4 =
                v4(port).map_err(|err| anyhow!("监听 TCP 端口 {port} 失败：{}", io_text(&err)))?;
            let port = v4.local_addr()?.port();
            Ok((vec![v4], port))
        }
    }
}

/// 接受连接，每个用一个线程交给 `handle`；同时最多 [`MAX_CONNECTIONS`] 个，多余的丢弃。
pub(crate) fn accept(
    listeners: Vec<TcpListener>,
    handle: impl Fn(TcpStream) -> Result<()> + Send + Sync + 'static,
) {
    accept_with_limit(listeners, MAX_CONNECTIONS, handle);
}

/// 接受连接，同时最多 `limit` 个并发处理线程，多余的丢弃。
pub(crate) fn accept_with_limit(
    listeners: Vec<TcpListener>,
    limit: usize,
    handle: impl Fn(TcpStream) -> Result<()> + Send + Sync + 'static,
) {
    /// 占用的名额，处理完（包括 panic）后归还。
    struct Slot(Arc<AtomicUsize>);
    impl Drop for Slot {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let active = Arc::new(AtomicUsize::new(0));
    let handle = Arc::new(handle);
    for listener in listeners {
        let (active, handle) = (active.clone(), handle.clone());
        thread::spawn(move || {
            for sock in listener.incoming().flatten() {
                let slot = Slot(active.clone());
                if active.fetch_add(1, Ordering::SeqCst) >= limit {
                    debug!("连接过多，丢弃一个");
                    continue;
                }
                let handle = handle.clone();
                let started = thread::Builder::new().spawn(move || {
                    let _slot = slot;
                    let peer = sock.peer_addr().map(|a| a.to_string()).unwrap_or_default();
                    if let Err(err) = handle(sock) {
                        debug!("来自 {peer} 的连接：{err:#}");
                    }
                });
                if let Err(err) = started {
                    debug!("无法处理连接：{err}");
                }
            }
        });
    }
}

/// 在 `deadline` 之前读取：逐次的超时挡不住每隔几秒只发一个字节的连接。
struct Until<'a> {
    sock: &'a TcpStream,
    deadline: Instant,
}

impl Read for Until<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.sock.set_read_timeout(Some(left))?;
        self.sock.read(buf)
    }
}

impl Write for Until<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.sock.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.sock.flush()
    }
}

struct Server {
    git: Git,
    identity: Arc<Identity>,
    gate: Gate,
    on_changed: OnChanged,
}

impl Server {
    fn handle(&self, sock: TcpStream) -> Result<()> {
        let Some(visitor) = self.gate.admit(sock, &self.identity, MAX_LINE)? else {
            return Ok(());
        };
        let Visitor {
            mut conn,
            mut sock,
            machine,
            line,
            refused,
        } = visitor;
        let answer = match (refused, parse_request(&line)) {
            (Some(reason), _) | (None, Err(reason)) => Err(reason),
            (None, Ok((request, repo))) if Some(repo) == repo_id(&self.git)?.as_deref() => {
                Ok(request)
            }
            _ => Err("该机器没有在此端口同步这个仓库".to_string()),
        };
        let mut stream = rustls::Stream::new(&mut conn, &mut sock);
        match &answer {
            Ok(_) => stream.write_all(b"ok\n")?,
            Err(reason) => stream.write_all(format!("error {reason}\n").as_bytes())?,
        }
        stream.flush()?;
        if answer != Ok(Request::UploadPack) {
            conn.send_close_notify();
            let _ = conn.complete_io(&mut sock);
        }
        let request = match answer {
            Ok(request) => request,
            Err(reason) => bail!("已拒绝：{reason}"),
        };

        let conn = Connection::Server(conn);
        if request == Request::Changed {
            debug!("{machine} 有新内容");
            (self.on_changed)(&machine);
            return Ok(());
        }
        debug!("正在为 {machine} 提供数据");
        sock.set_read_timeout(Some(IDLE_TIMEOUT))?;
        sock.set_write_timeout(Some(IDLE_TIMEOUT))?;

        let git_dir = self.git.git_dir()?;
        let mut child = Command::new("git")
            .arg("-C")
            .arg(self.git.workdir())
            .args([
                // 不提供从其他机器拉取来的内容以及本机的同步记录。
                "-c",
                "uploadpack.hideRefs=refs/gitsync-peers",
                "-c",
                "uploadpack.hideRefs=refs/gitsync-state",
                "upload-pack",
                "--strict",
            ])
            .arg(&git_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("启动 git upload-pack 失败")?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let pumped = pump(conn, sock, stdout, stdin, true);
        // 对端已离开或 upload-pack 已完成；无论哪种情况都到此结束。
        let status = child.wait()?;
        pumped?;
        if !status.success() {
            warn!(
                "为 {machine} 运行 git upload-pack 失败（{}）",
                exit_text(status)
            );
        }
        Ok(())
    }
}

/// 接受连接前后的检查，同步端口和控制端口共用。
#[derive(Default)]
pub(crate) struct Gate {
    /// 已记录过日志的被拒绝的密钥和 IP，每个只记录一次。
    warned: Mutex<HashSet<String>>,
}

/// 一台已配对的机器，以及它发来的请求行。
pub(crate) struct Visitor {
    pub conn: ServerConnection,
    pub sock: TcpStream,
    pub machine: String,
    pub line: String,
    /// 不允许它使用本机的原因，应答时告诉它。
    pub refused: Option<String>,
}

impl Gate {
    /// 检查来源 IP 和密钥，并读取一行请求。来源 IP 不被允许时返回 `None`。
    pub fn admit(
        &self,
        sock: TcpStream,
        identity: &Identity,
        max: usize,
    ) -> Result<Option<Visitor>> {
        let from = sock.peer_addr()?.ip().to_canonical();
        let allowed = Allowed::load().inspect_err(|err| {
            if self.first_time("config.toml") {
                warn!("已拒绝所有连接：{err:#}");
            }
        })?;
        if !allowed.source(from) {
            if self.first_time(&from.to_string()) {
                warn!("已拒绝来自 {from} 的连接：不在 allow_hosts 中");
            }
            return Ok(None);
        }
        sock.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        sock.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
        let verifier = Pinned::new(Accept::TrustList);
        let mut conn = ServerConnection::new(server_config(identity, verifier.clone())?)?;
        let mut until = Until {
            sock: &sock,
            deadline: Instant::now() + HANDSHAKE_TIMEOUT,
        };
        let line = match read_line(&mut rustls::Stream::new(&mut conn, &mut until), max) {
            Ok(line) => line,
            Err(err) => {
                if let Some(key) = verifier.seen() {
                    self.warn_unpaired(&key);
                }
                return Err(err.into());
            }
        };
        sock.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        let key = verifier.seen().unwrap_or_default();
        let trusted = TrustList::load()?;
        let Some(machine) = trusted.machine_for(&key).map(str::to_string) else {
            bail!("对方刚刚被取消配对");
        };
        let permitted = allowed.machine(from, &key, &trusted);
        if !permitted && self.first_time(&key) {
            warn!("已拒绝 {machine} 的连接：它的 IP 不在 allow_hosts 中（来源 {from}）");
        }
        Ok(Some(Visitor {
            conn,
            sock,
            machine,
            line,
            refused: (!permitted).then(|| "该机器的 allow_hosts 不允许本机连接".to_string()),
        }))
    }

    /// 是否第一次因为 `what`（IP 或密钥）拒绝连接；每个只记录一次日志。
    fn first_time(&self, what: &str) -> bool {
        let mut warned = self.warned.lock().unwrap_or_else(|p| p.into_inner());
        // 避免一直增长。
        if warned.len() >= 1000 {
            warned.clear();
        }
        warned.insert(what.into())
    }

    fn warn_unpaired(&self, key: &str) {
        let paired = TrustList::load()
            .map(|list| list.machine_for(key).is_some())
            .unwrap_or(true);
        if !paired && self.first_time(key) {
            info!(
                "有一台未配对的机器尝试拉取（密钥 {key}）；要与它同步，请在本机运行 `gitsync pair`，再在它上面运行 `gitsync pair <配对码>`"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_bad_ones_are_refused() {
        for request in [Request::UploadPack, Request::Changed] {
            assert_eq!(
                parse_request(&request.line("abc123")),
                Ok((request, "abc123"))
            );
        }
        for bad in [
            "gitsync/1 receive-pack abc123",
            "gitsync/1 changed ../x",
            "gitsync/2 changed abc123",
            "",
        ] {
            assert!(parse_request(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn default_port_is_fixed_per_repo() {
        // 永远固定不变：两台机器必须算出相同的端口。
        assert_eq!(
            default_port("4aa7e03d86a1221ca2d69c6db011595e7a854ee1"),
            PORT
        );
        assert!((20_000..30_000).contains(&default_port("ffffffffffff")));
    }
    const PORT: u16 = 20_000 + (0x4aa7_e03d_u32 % 10_000) as u16;
}
