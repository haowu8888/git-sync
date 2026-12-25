//! `gitsync pair`：两台机器通过一个短配对码建立互信，只需一次（DESIGN.md §11）。
//!
//! 一台机器带着配对码等待，另一台用同一配对码连接。在一条尚未校验证书的 TLS
//! 连接上，双方以配对码为口令运行 SPAKE2：只有配对码相同，双方才会得到相同的密钥，
//! 窃听者则得不到关于配对码的任何信息。然后，双方各自用一个 HMAC 证明自己持有该
//! 密钥，HMAC 覆盖*各自看到的*两张证书指纹。中间人必然替换了证书，指纹就会不同，
//! 配对随之失败。等待方只接受一次尝试，因此攻击者只有百万分之一的机会猜中。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use hmac::{Hmac, KeyInit, Mac};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, ServerConnection};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity as SpakeId, Password, Spake2};

use crate::address;
use crate::allow::Allowed;
use crate::discovery::{best_address, instance_label, mdns_hostname};
use crate::identity::{fingerprint_of_cert, Identity};
use crate::serve::listen;
use crate::snapshot::validate_machine_id;
use crate::text::io_text;
use crate::tls::{client_config, provider, server_config, Accept, Pinned, SERVER_NAME};
use crate::trust::TrustList;
use crate::ui::{self, bold, cyan, dim, green, label, println};

pub const SERVICE_TYPE: &str = "_gitsync-pair._tcp.local.";
/// 等待配对时默认使用的端口，这样 `--host` 只需要填写 IP。
pub const DEFAULT_PORT: u16 = 7430;
const WAIT: Duration = Duration::from_secs(120);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
const LABEL: &[u8] = b"gitsync-pair-v1";

/// 与本机配对的一台机器。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paired {
    pub machine: String,
    pub key: String,
    /// 记住的对方 IP，在局域网中发现不到它时使用。
    pub host: Option<String>,
    /// 信任列表中被此次配对替换掉的条目。
    pub replaced: Vec<String>,
}

/// 新的随机配对码，如 `482-913`。
pub fn new_code() -> Result<String> {
    let random = provider().secure_random;
    loop {
        let mut bytes = [0u8; 4];
        random
            .fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("无法从操作系统获取随机数"))?;
        let n = u32::from_be_bytes(bytes);
        // 拒绝采样：每个配对码的概率相同。
        if n < u32::MAX - u32::MAX % 1_000_000 {
            let n = n % 1_000_000;
            return Ok(format!("{:03}-{:03}", n / 1000, n % 1000));
        }
    }
}

/// 用户输入的配对码中的六位数字（`482-913`、`482913`、`482 913`）。
pub fn parse_code(code: &str) -> Result<String> {
    let digits: String = code.chars().filter(|c| !matches!(c, '-' | ' ')).collect();
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        bail!("{code:?} 不是有效的配对码（应为六位数字，如 482-913）");
    }
    Ok(digits)
}

/// 等待方：打印配对码，等待另一台机器（最多两分钟、一次尝试），
/// 配对码一致则信任对方。
pub fn wait(machine: &str, port: Option<u16>, announce: bool) -> Result<Paired> {
    let identity = Identity::load_or_create()?;
    let allowed = Allowed::load()?;
    let code = new_code()?;
    let (listeners, port) = match port {
        Some(port) => listen(port)?,
        None => listen(DEFAULT_PORT).or_else(|_| listen(0))?,
    };
    // 等待期间保持公布；释放守护对象会结束公布。
    let _mdns = if announce {
        match announce_pairing(machine, &identity.fingerprint, port) {
            Ok(mdns) => Some(mdns),
            Err(err) => {
                ui::note(&format!(
                    "无法通过 mDNS 公布本机（{err:#}），请在另一台机器上使用 --host"
                ));
                None
            }
        }
    } else {
        None
    };

    println!("{}{machine}", label("本机", 8));
    println!("{}{}", label("配对码", 8), bold(&green(&code.to_string())));
    println!("\n请在另一台机器上运行：");
    println!("  {}", cyan(&format!("gitsync pair {code}")));
    let host = match (address::own(), port) {
        (Some(ip), DEFAULT_PORT) => ip.to_string(),
        (Some(ip), _) => SocketAddr::new(ip, port).to_string(),
        (None, DEFAULT_PORT) => "<本机 IP>".to_string(),
        (None, _) => format!("<本机 IP>:{port}"),
    };
    println!(
        "  {}    {}",
        cyan(&format!("gitsync pair {code} --host {host}")),
        dim("# 不在同一局域网")
    );
    println!("\n{}", dim("等待配对（2 分钟内有效）……"));
    let _ = std::io::stdout().flush();

    for listener in &listeners {
        listener.set_nonblocking(true)?;
    }
    let deadline = Instant::now() + WAIT;
    let sock = 'wait: loop {
        for listener in &listeners {
            match listener.accept() {
                Ok((sock, from)) if allowed.source(from.ip()) => break 'wait sock,
                Ok((_, from)) => {
                    let ip = from.ip().to_canonical();
                    ui::note(&format!("已拒绝来自 {ip} 的连接：不在 allow_hosts 中"));
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => return Err(err.into()),
            }
        }
        if Instant::now() > deadline {
            bail!("配对超时，请重新运行 gitsync pair");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    drop(listeners); // 只允许一次尝试
    let from = sock.peer_addr()?.ip();
    let peer = serve_exchange(sock, &identity, machine, &parse_code(&code)?, from)
        .context("配对失败，请重新运行 gitsync pair")?;
    trust(peer, from, false)
}

/// 加入方：找到等待中的机器（通过 mDNS，或直接用 `host`），
/// 并用 `code` 与其配对。
pub fn join(machine: &str, code: &str, host: Option<&str>) -> Result<Paired> {
    let digits = parse_code(code)?;
    let identity = Identity::load_or_create()?;
    let target = match host {
        Some(host) => host_address(host)?,
        None => find_waiting(machine)?,
    };
    let sock = TcpStream::connect_timeout(&target, Duration::from_secs(10))
        .map_err(|err| anyhow::anyhow!("无法连接 {target}：{}", io_text(&err)))?;
    let peer = join_exchange(sock, &identity, machine, &digits, target.ip()).context("配对失败")?;
    trust(peer, target.ip(), true)
}

/// `--host` 的地址：IP 或主机名，端口可省略（默认 [`DEFAULT_PORT`]）。
fn host_address(host: &str) -> Result<SocketAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, DEFAULT_PORT));
    }
    let found = if host.contains(':') {
        host.to_socket_addrs()
    } else {
        (host, DEFAULT_PORT).to_socket_addrs()
    };
    found
        .with_context(|| format!("地址 {host:?} 无效"))?
        .next()
        .with_context(|| format!("找不到 {host:?} 对应的地址"))
}

/// 信任 `peer`，并记住它的 IP `ip`。链路本地地址离开当前网卡就没有意义，不记录。
/// 本机的代理或转发程序会让对方的连接看起来来自回环地址，此时也不知道对方的真实 IP；
/// 只有用户自己指定（`chosen`）时才记录回环地址。
fn trust(peer: Peer, ip: IpAddr, chosen: bool) -> Result<Paired> {
    let ip = ip.to_canonical();
    let link_local = match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.segments()[0] & 0xffc0 == 0xfe80,
    };
    let usable = !link_local && (chosen || !ip.is_loopback());
    let host = usable.then(|| ip.to_string());
    let replaced = TrustList::update(|list| list.add_at(&peer.machine, &peer.key, host.clone()))?;
    if let Some(ours) = peer.our_ip {
        address::save(ours)?;
    }
    Ok(Paired {
        machine: peer.machine,
        key: peer.key,
        host,
        replaced: replaced
            .into_iter()
            .map(|t| format!("{} ({})", t.machine, t.key))
            .collect(),
    })
}

/// 配对过程中得知的另一台机器的信息。
struct Peer {
    machine: String,
    key: String,
    /// 对方看到的本机 IP。
    our_ip: Option<IpAddr>,
}

/// 配对成功之后，双方告诉对方自己看到的 IP。旧版没有这一步，会直接关闭连接，
/// 因此失败时忽略。
fn tell_ip(stream: &mut impl Write, ip: IpAddr) {
    if address::is_reachable(&ip) {
        let _ = write_frame(stream, ip.to_canonical().to_string().as_bytes());
    } else {
        let _ = write_frame(stream, b"");
    }
}

fn told_ip(stream: &mut impl Read) -> Option<IpAddr> {
    let text = String::from_utf8(read_frame(stream).ok()?).ok()?;
    text.parse().ok().filter(address::is_reachable)
}

fn serve_exchange(
    mut sock: TcpStream,
    identity: &Identity,
    ours: &str,
    code: &str,
    their_ip: IpAddr,
) -> Result<Peer> {
    sock.set_nonblocking(false)?;
    sock.set_read_timeout(Some(EXCHANGE_TIMEOUT))?;
    sock.set_write_timeout(Some(EXCHANGE_TIMEOUT))?;
    let mut conn = ServerConnection::new(server_config(identity, Pinned::new(Accept::Any))?)?;
    let mut stream = rustls::Stream::new(&mut conn, &mut sock);

    let (spake, our_msg) = start(code);
    let their_msg = read_frame(&mut stream)?;
    let their_name = name(read_frame(&mut stream)?, ours)?;
    write_frame(&mut stream, &our_msg)?;
    write_frame(&mut stream, ours.as_bytes())?;
    let key = spake
        .finish(&their_msg)
        .map_err(|_| anyhow::anyhow!("密钥交换失败"))?;
    let their_key = seen_key(stream.conn.peer_certificates())?;
    let transcript = transcript(&identity.fingerprint, &their_key, ours, &their_name);

    write_frame(&mut stream, &tag(&key, b"server", &transcript))?;
    let their_tag = read_frame(&mut stream)?;
    if their_tag.is_empty() {
        bail!("配对码不一致");
    }
    verify(&key, b"client", &transcript, &their_tag)?;
    write_frame(&mut stream, b"ok")?;
    let our_ip = told_ip(&mut stream);
    tell_ip(&mut stream, their_ip);
    stream.conn.send_close_notify();
    let _ = stream.flush();
    Ok(Peer {
        machine: their_name,
        key: their_key,
        our_ip,
    })
}

fn join_exchange(
    mut sock: TcpStream,
    identity: &Identity,
    ours: &str,
    code: &str,
    their_ip: IpAddr,
) -> Result<Peer> {
    sock.set_read_timeout(Some(EXCHANGE_TIMEOUT))?;
    sock.set_write_timeout(Some(EXCHANGE_TIMEOUT))?;
    let server = ServerName::try_from(SERVER_NAME).expect("valid name");
    let mut conn =
        ClientConnection::new(client_config(identity, Pinned::new(Accept::Any))?, server)?;
    let mut stream = rustls::Stream::new(&mut conn, &mut sock);

    let (spake, our_msg) = start(code);
    write_frame(&mut stream, &our_msg)?;
    write_frame(&mut stream, ours.as_bytes())?;
    let their_msg = read_frame(&mut stream)?;
    let their_name = name(read_frame(&mut stream)?, ours)?;
    let key = spake
        .finish(&their_msg)
        .map_err(|_| anyhow::anyhow!("密钥交换失败"))?;
    let their_key = seen_key(stream.conn.peer_certificates())?;
    let transcript = transcript(&their_key, &identity.fingerprint, &their_name, ours);

    let their_tag = read_frame(&mut stream)?;
    if let Err(err) = verify(&key, b"server", &transcript, &their_tag) {
        // 告知等待方，让它也能显示结果。
        let _ = write_frame(&mut stream, b"");
        return Err(err);
    }
    write_frame(&mut stream, &tag(&key, b"client", &transcript))?;
    if read_frame(&mut stream)? != b"ok" {
        bail!("对方没有确认配对");
    }
    tell_ip(&mut stream, their_ip);
    let our_ip = told_ip(&mut stream);
    Ok(Peer {
        machine: their_name,
        key: their_key,
        our_ip,
    })
}

fn start(code: &str) -> (Spake2<Ed25519Group>, Vec<u8>) {
    Spake2::<Ed25519Group>::start_symmetric(&Password::new(code.as_bytes()), &SpakeId::new(LABEL))
}

/// 某一方所看到的双方指纹和名字（服务端在前）。
fn transcript(server_key: &str, client_key: &str, server: &str, client: &str) -> Vec<u8> {
    let mut out = LABEL.to_vec();
    for part in [server_key, client_key, server, client] {
        out.extend_from_slice(&(part.len() as u16).to_be_bytes());
        out.extend_from_slice(part.as_bytes());
    }
    out
}

fn mac(key: &[u8], role: &[u8], transcript: &[u8]) -> Hmac<Sha256> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    mac.update(role);
    mac.update(transcript);
    mac
}

fn tag(key: &[u8], role: &[u8], transcript: &[u8]) -> Vec<u8> {
    mac(key, role, transcript).finalize().into_bytes().to_vec()
}

fn verify(key: &[u8], role: &[u8], transcript: &[u8], tag: &[u8]) -> Result<()> {
    mac(key, role, transcript)
        .verify_slice(tag)
        .map_err(|_| anyhow::anyhow!("配对码不一致"))
}

fn seen_key(certs: Option<&[rustls::pki_types::CertificateDer<'static>]>) -> Result<String> {
    let cert = certs.and_then(|c| c.first()).context("对方没有出示证书")?;
    fingerprint_of_cert(cert)
}

fn name(bytes: Vec<u8>, ours: &str) -> Result<String> {
    let name = String::from_utf8(bytes).context("机器名无效")?;
    validate_machine_id(&name).context("对方的机器名")?;
    if name == ours {
        bail!("两台机器同名（{name:?}），请在一台的配置文件中设置 machine_id");
    }
    Ok(name)
}

fn write_frame(stream: &mut impl Write, data: &[u8]) -> Result<()> {
    stream.write_all(&(data.len() as u16).to_be_bytes())?;
    stream.write_all(data)?;
    stream.flush()?;
    Ok(())
}

fn read_frame(stream: &mut impl Read) -> Result<Vec<u8>> {
    let mut len = [0u8; 2];
    stream.read_exact(&mut len).context("对方关闭了连接")?;
    let len = u16::from_be_bytes(len) as usize;
    if len > 1024 {
        bail!("消息过长");
    }
    let mut data = vec![0u8; len];
    stream.read_exact(&mut data)?;
    Ok(data)
}

fn announce_pairing(machine: &str, key: &str, port: u16) -> Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new().context("启动 mDNS 失败")?;
    let txt = HashMap::from([
        ("machine".to_string(), machine.to_string()),
        ("key".to_string(), key.to_string()),
    ]);
    let name = instance_label(machine);
    let info = ServiceInfo::new(SERVICE_TYPE, &name, &mdns_hostname(), "", port, txt)
        .context("生成 mDNS 公布信息失败")?
        .enable_addr_auto();
    daemon.register(info).context("通过 mDNS 公布失败")?;
    Ok(daemon)
}

/// 通过 mDNS 找到正在运行 `gitsync pair` 等待的机器。
fn find_waiting(ours: &str) -> Result<SocketAddr> {
    let daemon = ServiceDaemon::new().context("启动 mDNS 失败")?;
    let events = daemon.browse(SERVICE_TYPE).context("通过 mDNS 查找失败")?;
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut found: HashMap<String, (String, SocketAddr)> = HashMap::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match events.recv_timeout(left) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let machine = info
                    .txt_properties
                    .get_property_val_str("machine")
                    .unwrap_or_default()
                    .to_string();
                let addresses: Vec<IpAddr> =
                    info.addresses.iter().map(|a| a.to_ip_addr()).collect();
                if machine == ours {
                    continue;
                }
                if let Some(ip) = best_address(&addresses) {
                    found.insert(
                        info.fullname.clone(),
                        (machine, SocketAddr::new(ip, info.port)),
                    );
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let _ = daemon.shutdown();
    let mut found: Vec<_> = found.into_values().collect();
    match found.len() {
        0 => bail!("局域网中没有等待配对的机器，请用 --host 指定对方的 IP"),
        1 => Ok(found.remove(0).1),
        _ => {
            found.sort();
            let list: Vec<String> = found.iter().map(|(m, a)| format!("{m} ({a})")).collect();
            bail!(
                "有多台机器在等待配对：{}，请用 --host 指定",
                list.join(", ")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_side_learns_the_ip_the_other_one_used() {
        let sent = |ip: &str| {
            let mut wire = Vec::new();
            super::tell_ip(&mut wire, ip.parse().unwrap());
            super::told_ip(&mut wire.as_slice()).map(|ip| ip.to_string())
        };
        assert_eq!(sent("100.110.10.1").as_deref(), Some("100.110.10.1"));
        assert_eq!(sent("::ffff:10.0.0.5").as_deref(), Some("10.0.0.5"));
        assert_eq!(sent("198.18.0.1"), None, "a proxy's address is no use");
        assert_eq!(sent("127.0.0.1"), None);
        // 旧版直接关闭连接；内容不对时也忽略。
        assert_eq!(super::told_ip(&mut [].as_slice()), None);
        assert_eq!(super::told_ip(&mut [0, 2, b'h', b'i'].as_slice()), None);
    }

    #[test]
    fn codes_look_right_and_parse() {
        for _ in 0..20 {
            let code = new_code().unwrap();
            assert_eq!(code.len(), 7);
            assert_eq!(&code[3..4], "-");
            assert_eq!(parse_code(&code).unwrap(), code.replace('-', ""));
        }
        assert_eq!(parse_code("482 913").unwrap(), "482913");
        assert!(parse_code("48291").is_err());
        assert!(parse_code("abc-def").is_err());
    }

    #[test]
    fn host_port_is_optional() {
        for (host, expected) in [
            ("100.101.1.2", "100.101.1.2:7430"),
            ("100.101.1.2:9000", "100.101.1.2:9000"),
            ("fd7a:115c:a1e0::5", "[fd7a:115c:a1e0::5]:7430"),
            ("[fd7a:115c:a1e0::5]:9000", "[fd7a:115c:a1e0::5]:9000"),
        ] {
            assert_eq!(host_address(host).unwrap().to_string(), expected);
        }
    }

    #[test]
    fn tags_bind_role_and_transcript() {
        let key = b"shared key";
        let t = transcript("A", "B", "desktop", "laptop");
        let server = tag(key, b"server", &t);
        assert!(verify(key, b"server", &t, &server).is_ok());
        // 反射回来的标签，或基于其他指纹计算的标签，都无法通过。
        assert!(verify(key, b"client", &t, &server).is_err());
        let swapped = transcript("X", "B", "desktop", "laptop");
        assert!(verify(key, b"server", &swapped, &server).is_err());
        assert!(verify(b"other key", b"server", &t, &server).is_err());
    }
}
