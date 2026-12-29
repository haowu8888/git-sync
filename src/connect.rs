//! `gitsync connect`：gitsync 传输的拉取端（DESIGN.md §11）。`git fetch` 通过 git 的
//! `ext::` 传输运行它，并在它的标准输入输出上使用 git 协议；它先确认对端出示的
//! 密钥就是以该名字配对的密钥，再通过 TLS 把数据转发给对端的 `gitsync watch`。

use std::io::{self, ErrorKind, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use rustls::pki_types::ServerName;
use rustls::{AlertDescription, ClientConnection, Connection};

use crate::identity::Identity;
use crate::serve::{read_line, Request, MAX_LINE};
use crate::text::io_text;
use crate::tls::{client_config, pump, Accept, Pinned, SERVER_NAME};
use crate::trust::TrustList;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 数据传输期间静默超过这么久就断开，避免 Tailscale/中继静默断流导致拉取线程永久卡死。
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// 连接位于 `addr`（`host:port`）的 `machine`，请求仓库 `repo`，并转发
/// 标准输入输出，直到对端关闭连接。
pub fn connect(machine: &str, addr: &str, repo: &str, service: &str) -> Result<()> {
    if service != "git-upload-pack" {
        bail!("gitsync 传输只支持拉取");
    }
    let (conn, sock) = open(machine, addr, repo, Request::UploadPack)?;
    sock.set_read_timeout(Some(IDLE_TIMEOUT))?;
    sock.set_write_timeout(Some(IDLE_TIMEOUT))?;
    pump(
        Connection::Client(conn),
        sock,
        io::stdin(),
        io::stdout().lock(),
        false,
    )
}

/// 告诉位于 `addr` 的 `machine`：本机的 `repo` 有新内容，请来拉取。
pub fn notify(machine: &str, addr: &str, repo: &str) -> Result<()> {
    open(machine, addr, repo, Request::Changed).map(drop)
}

/// 连接对端，发送请求，并等待它同意。
fn open(
    machine: &str,
    addr: &str,
    repo: &str,
    request: Request,
) -> Result<(ClientConnection, TcpStream)> {
    let (conn, sock, answer) = dial(
        machine,
        addr,
        &request.line(repo),
        MAX_LINE,
        CONNECT_TIMEOUT,
    )?;
    if let Some(reason) = answer.strip_prefix("error ") {
        bail!("{machine}：{reason}");
    }
    if answer != "ok" {
        bail!("{machine}（{addr}）返回了无法识别的内容");
    }
    Ok((conn, sock))
}

/// 连接对端，确认其密钥，发送一行请求，返回连接和它的应答（最多 `max` 字节）。
pub(crate) fn dial(
    machine: &str,
    addr: &str,
    line: &str,
    max: usize,
    answer_timeout: Duration,
) -> Result<(ClientConnection, TcpStream, String)> {
    dial_with_timeout(machine, addr, line, max, CONNECT_TIMEOUT, answer_timeout)
}

/// 与 [`dial`] 相同，但允许自定义 TCP 建连超时（用于非关键探测，避免对端离线时久等）。
pub(crate) fn dial_with_timeout(
    machine: &str,
    addr: &str,
    line: &str,
    max: usize,
    connect_timeout: Duration,
    answer_timeout: Duration,
) -> Result<(ClientConnection, TcpStream, String)> {
    let Some(key) = TrustList::load()?.key_for(machine).map(str::to_string) else {
        bail!("未与 {machine} 配对（gitsync pair）");
    };
    let identity = Identity::load_or_create()?;

    let target = addr
        .to_socket_addrs()
        .with_context(|| format!("地址 {addr:?} 无效"))?
        .next()
        .with_context(|| format!("找不到 {addr:?} 对应的地址"))?;
    let mut sock = TcpStream::connect_timeout(&target, connect_timeout)
        .map_err(|err| anyhow!(unreachable(&err, machine, addr)))?;
    sock.set_read_timeout(Some(answer_timeout))?;
    sock.set_write_timeout(Some(connect_timeout))?;

    let verifier = Pinned::new(Accept::Key(key.clone()));
    let server = ServerName::try_from(SERVER_NAME).expect("valid name");
    let mut conn = ClientConnection::new(client_config(&identity, verifier.clone())?, server)?;
    let mut stream = rustls::Stream::new(&mut conn, &mut sock);
    let answer = stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.flush())
        .and_then(|()| read_line(&mut stream, max));
    match answer {
        Ok(answer) => Ok((conn, sock, answer)),
        Err(err) => bail!(explain(&err, machine, addr, &key, verifier.seen())),
    }
}

/// 用文字说明连接时出了什么问题。
fn explain(
    err: &io::Error,
    machine: &str,
    addr: &str,
    paired_key: &str,
    seen: Option<String>,
) -> String {
    if seen.is_some_and(|seen| seen != paired_key) {
        return format!("{machine} 的密钥与配对时不同，请重新配对（gitsync pair）");
    }
    let tls = err
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>());
    if let Some(rustls::Error::AlertReceived(
        AlertDescription::CertificateUnknown
        | AlertDescription::AccessDenied
        | AlertDescription::BadCertificate
        | AlertDescription::CertificateRequired
        | AlertDescription::UnknownCA
        | AlertDescription::DecryptError,
    )) = tls
    {
        return format!("{machine} 不信任本机，请重新配对（gitsync pair）");
    }
    unreachable(err, machine, addr)
}

fn unreachable(err: &io::Error, machine: &str, addr: &str) -> String {
    let hint = match err.kind() {
        ErrorKind::ConnectionRefused
        | ErrorKind::UnexpectedEof
        | ErrorKind::ConnectionReset
        | ErrorKind::TimedOut
        | ErrorKind::WouldBlock => "，请检查对方的 gitsync 和防火墙",
        _ => "",
    };
    format!("连不上 {machine}（{addr}）：{}{hint}", io_text(err))
}
