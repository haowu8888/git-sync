//! 本机在 gitsync 传输中的身份（DESIGN.md §11）：一对 Ed25519 密钥，
//! 首次使用时创建，按用户而不是按仓库保存。
//!
//! 只保存私钥。TLS 所需的自签名证书在加载时由私钥生成；对端固定的是公钥而
//! 不是证书，因此同一密钥换一张新证书没有任何影响。

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};

const KEY_FILE: &str = "identity.key";

/// gitsync 在本机的数据目录 `~/.gitsync`：身份、信任列表、各仓库的配置和日志。
/// 可用 `GITSYNC_CONFIG_DIR` 覆盖（测试中让每台“机器”各用一个）。
pub fn config_dir() -> Result<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(dir) = var("GITSYNC_CONFIG_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = var(home).with_context(|| format!("没有设置 {home}"))?;
    Ok(PathBuf::from(home).join(".gitsync"))
}

/// 本机的密钥，以及 TLS 为其出示的证书。
pub struct Identity {
    key_der: Vec<u8>,
    pub cert: CertificateDer<'static>,
    /// 对端固定、用户比对的内容（`7Q4K-M2XD-...`）。
    pub fingerprint: String,
}

impl Identity {
    /// 从 [`config_dir`] 加载身份，首次使用时创建。
    pub fn load_or_create() -> Result<Self> {
        Self::load_or_create_in(&config_dir()?)
    }

    pub fn load_or_create_in(dir: &Path) -> Result<Self> {
        let path = dir.join(KEY_FILE);
        let pem = match fs::read_to_string(&path) {
            Ok(pem) => pem,
            Err(err) if err.kind() == ErrorKind::NotFound => create_key(dir, &path)?,
            Err(err) => return Err(err).with_context(|| format!("读取 {} 失败", path.display())),
        };
        let key = KeyPair::from_pem(&pem)
            .with_context(|| format!("{} 不是有效的密钥", path.display()))?;
        let cert = CertificateParams::new(vec!["gitsync".to_string()])?
            .self_signed(&key)
            .context("生成本机证书失败")?;
        let cert = cert.der().clone();
        Ok(Self {
            key_der: key.serialize_der(),
            fingerprint: fingerprint_of_cert(&cert)?,
            cert,
        })
    }

    pub fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()))
    }
}

/// 在 `path` 创建新密钥。两个进程同时启动（例如 watch 和 fetch）时必须得到同一个
/// 密钥：先以私有名字写入文件，再链接到目标位置；如果另一个进程抢先，链接就会失败。
fn create_key(dir: &Path, path: &Path) -> Result<String> {
    fs::create_dir_all(dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
    let pem = KeyPair::generate_for(&PKCS_ED25519)
        .context("生成本机密钥失败")?
        .serialize_pem();
    let tmp = dir.join(format!("{KEY_FILE}.{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .with_context(|| format!("写入 {} 失败", tmp.display()))?;
    file.write_all(pem.as_bytes())?;
    file.sync_all()?;
    drop(file);
    let linked = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(pem),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(fs::read_to_string(path)?),
        Err(err) => Err(err).with_context(|| format!("写入 {} 失败", path.display())),
    }
}

/// 证书中公钥的指纹。
pub fn fingerprint_of_cert(cert: &CertificateDer<'_>) -> Result<String> {
    let cert = webpki::EndEntityCert::try_from(cert)
        .map_err(|err| anyhow::anyhow!("无法读取证书：{err:?}"))?;
    Ok(fingerprint(cert.subject_public_key_info().as_ref()))
}

/// 公钥（其 SubjectPublicKeyInfo）的 SHA-256，用 base32 表示，每 4 个字符一组。
pub fn fingerprint(spki_der: &[u8]) -> String {
    fingerprint_groups(&base32(&Sha256::digest(spki_der)))
}

/// 人工输入的指纹：去掉短横线和空格并转为大写。
/// 不是完整指纹则失败。
pub fn normalize(fingerprint: &str) -> Result<String> {
    let text: String = fingerprint
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let valid = text.len() == 52 && text.bytes().all(|b| ALPHABET.contains(&b));
    if !valid {
        bail!("{fingerprint:?} 不是 gitsync 密钥（用 `gitsync info` 查看）");
    }
    Ok(fingerprint_groups(&text))
}

fn fingerprint_groups(text: &str) -> String {
    let groups: Vec<&str> = text
        .as_bytes()
        .chunks(4)
        .map(|chunk| std::str::from_utf8(chunk).expect("ascii"))
        .collect();
    groups.join("-")
}

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32，不带填充。
fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_matches_rfc4648() {
        assert_eq!(base32(b""), "");
        assert_eq!(base32(b"f"), "MY");
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
    }

    #[test]
    fn fingerprints_are_grouped_and_normalized() {
        let fp = fingerprint(b"some key");
        assert_eq!(fp.len(), 52 + 12);
        assert_eq!(fp.split('-').count(), 13);
        assert_eq!(normalize(&fp).unwrap(), fp);
        assert_eq!(normalize(&fp.replace('-', "").to_lowercase()).unwrap(), fp);
        assert!(normalize("7Q4K-M2XD").is_err());
        assert!(normalize(&format!("1{}", &fp[1..])).is_err());
    }

    #[test]
    fn identity_is_created_once_and_kept() {
        let dir = tempfile::TempDir::new().unwrap();
        let first = Identity::load_or_create_in(dir.path()).unwrap();
        let again = Identity::load_or_create_in(dir.path()).unwrap();
        assert_eq!(first.fingerprint, again.fingerprint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let other = tempfile::TempDir::new().unwrap();
        let different = Identity::load_or_create_in(other.path()).unwrap();
        assert_ne!(first.fingerprint, different.fingerprint);
    }
}
