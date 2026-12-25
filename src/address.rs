//! 本机的 IP，只用于显示，以及提示另一台机器配对时该填什么。
//!
//! 对方连接本机所用的 IP 不一定在本机的网卡上：Tailscale 由 Surge 等代理程序接管时，
//! 本机只看得到代理的虚拟地址。因此以配对时另一台机器填写的为准（见 [`crate::pair`]），
//! 也可以用 `gitsync address <IP>` 设置。

use std::fs;
use std::net::{IpAddr, UdpSocket};

use anyhow::Result;

use crate::identity::config_dir;
use crate::lock::replace_file;
use crate::trust::TrustList;

/// 不放在 `trusted_peers.toml` 中：旧版会拒绝含有未知内容的文件。
const FILE: &str = "address";

/// 记住本机的 IP。
pub fn save(ip: IpAddr) -> Result<()> {
    let dir = config_dir()?;
    fs::create_dir_all(&dir)?;
    replace_file(&dir.join(FILE), &format!("{}\n", ip.to_canonical()))
}

/// 本机的 IP：记住的，否则是系统连接已配对机器时使用的。不知道时返回 `None`。
pub fn own() -> Option<IpAddr> {
    let saved = config_dir().ok().map(|dir| dir.join(FILE));
    let saved = saved.and_then(|file| fs::read_to_string(file).ok());
    if let Some(ip) = saved.and_then(|text| text.trim().parse().ok()) {
        return Some(ip);
    }
    let peers = TrustList::load().ok()?.peers;
    let mut hosts = peers.iter().filter_map(|peer| peer.host.as_ref());
    hosts.find_map(|host| used_for(host.parse().ok()?))
}

/// 系统连接 `peer` 时使用的本机 IP。只查询路由，不发送数据。
fn used_for(peer: IpAddr) -> Option<IpAddr> {
    let any = if peer.is_ipv4() { "0.0.0.0" } else { "::" };
    let socket = UdpSocket::bind((any, 0)).ok()?;
    socket.connect((peer, 9)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    is_reachable(&ip).then_some(ip)
}

/// 其他机器是否可能用 `ip` 连接本机：不是回环、链路本地地址，也不是代理程序常用的
/// 虚拟地址（198.18.0.0/15）。
pub fn is_reachable(ip: &IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            let virtual_ip = a == 198 && b & 0xfe == 18;
            !(v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || virtual_ip)
        }
        IpAddr::V6(v6) => {
            let link_local = v6.segments()[0] & 0xffc0 == 0xfe80;
            !(v6.is_loopback() || v6.is_unspecified() || link_local)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_and_local_addresses_are_not_ours() {
        for (ip, expected) in [
            ("100.110.10.1", true),
            ("192.168.1.12", true),
            ("fd7a:115c:a1e0::1", true),
            ("198.18.0.1", false),
            ("198.19.255.1", false),
            ("198.20.0.1", true),
            ("127.0.0.1", false),
            ("::ffff:127.0.0.1", false),
            ("169.254.1.1", false),
            ("0.0.0.0", false),
            ("::1", false),
            ("fe80::1", false),
        ] {
            assert_eq!(is_reachable(&ip.parse().unwrap()), expected, "{ip}");
        }
    }
}
