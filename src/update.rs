//! `gitsync update`：从自建 Cloudreve 网盘分享（[`UPDATE_SERVER`]）检查并下载新版，
//! 校验 Ed25519 签名（`<文件名>.sig`）后替换当前程序。
//!
//! 签名格式与桌面端及 `deploy/sign` 一致：
//! `"gitsync-update\n<文件名>\n<小写十六进制 SHA-256>\n"`，签名为 Base64 编码的 64 字节
//! Ed25519 签名。签名不对或缺少 `.sig` 文件时拒绝安装。
//! 下载交给系统自带的 curl，它会使用用户的代理设置。

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use ring::digest::{digest, SHA256};
use ring::signature::{UnparsedPublicKey, ED25519};
use serde::Deserialize;
use tracing::{debug, info};

use crate::allow::Allowed;
use crate::identity::config_dir;
use crate::log_file::modified;
use crate::ui;

/// 流水线构建时由 `GITSYNC_VERSION` 指定（主版本.次版本.构建号），否则取自 Cargo.toml。
pub const VERSION: &str = match option_env!("GITSYNC_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Cloudreve v4 服务地址和公开分享码（由 Flow 流水线上传到 `/builds/gitsync`）。
/// 支持环境变量 `GITSYNC_UPDATE_SERVER` / `GITSYNC_UPDATE_SHARE` 覆盖。
const UPDATE_SERVER: &str = "https://cloudreve.haowu.fun";
const UPDATE_SHARE: &str = "BWS7";

/// Ed25519 公钥（Base64），对应流水线密钥 `GITSYNC_SIGN_KEY`（私钥另保存在 `%USERPROFILE%\.gitsync-signing`）。
const PUBLIC_KEY: &str = "t+LqE5Y8e11cgjjUUGyMI2oFy5zjgBaZKgZsto/nVpw=";

/// 后台服务多久检查一次新版本。
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    file_name: String,
    file_path: String,
    sig_path: Option<String>,
    size: u64,
}

#[derive(Debug, Deserialize)]
struct CloudreveResp<T> {
    code: i32,
    #[serde(default)]
    msg: String,
    data: Option<T>,
}

#[derive(Debug, Deserialize)]
struct ListData {
    #[serde(default)]
    files: Vec<ShareFile>,
}

#[derive(Debug, Clone, Deserialize)]
struct ShareFile {
    #[serde(rename = "type")]
    kind: i32,
    name: String,
    #[serde(default)]
    size: u64,
    path: String,
}

#[derive(Debug, Deserialize)]
struct UrlData {
    #[serde(default)]
    urls: Vec<UrlItem>,
}

#[derive(Debug, Deserialize)]
struct UrlItem {
    url: String,
}

impl Manifest {
    pub fn is_newer(&self) -> bool {
        newer(&self.version, VERSION)
    }

    /// 从分享目录文件列表中选出适合当前平台（`platform`）的最新版本。
    fn pick(files: &[ShareFile], platform: &str) -> Result<Self> {
        let mut best: Option<(&ShareFile, String)> = None;
        for file in files {
            if file.kind != 0 {
                continue;
            }
            let Some(version) = parse_cli_version(&file.name, platform) else {
                continue;
            };
            if best
                .as_ref()
                .is_none_or(|(_, best_v)| newer(&version, best_v))
            {
                best = Some((file, version));
            }
        }
        let Some((file, version)) = best else {
            bail!("网盘里没有找到适用于 {platform} 的 gitsync 程序");
        };
        let sig_name = format!("{}.sig", file.name);
        let sig_path = files
            .iter()
            .find(|f| f.kind == 0 && f.name == sig_name)
            .map(|f| f.path.clone());
        Ok(Self {
            version,
            file_name: file.name.clone(),
            file_path: file.path.clone(),
            sig_path,
            size: file.size,
        })
    }
}

/// 解析 CLI 发布文件名中的版本号，格式为 `gitsync-<version>-<platform>[.exe]`。
fn parse_cli_version(name: &str, platform: &str) -> Option<String> {
    let suffix = match platform {
        p if p.starts_with("windows-") => format!("-{p}.exe"),
        p => format!("-{p}"),
    };
    let rest = name
        .strip_prefix("gitsync-")?
        .strip_suffix(&suffix)?;
    if rest.is_empty()
        || !rest
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some(rest.to_string())
}

/// 从 Cloudreve 公开分享检查最新版本，同时记下版本号供 [`available`] 使用。
pub fn check() -> Result<Manifest> {
    let share = update_share()?;
    let url = format!(
        "{}/api/v4/file?uri=cloudreve%3A%2F%2F{}%40share%2F&page=0&page_size=100",
        update_server(),
        share
    );
    let data: ListData = cloudreve_get(&url).context("检查更新失败")?;
    let manifest = Manifest::pick(&data.files, platform())?;
    let dir = work_dir()?;
    fs::write(dir.join("latest"), &manifest.version).context("记录最新版本失败")?;
    Ok(manifest)
}

/// 最近一次检查到的新版本；没有则为 `None`。不访问网络。
pub fn available() -> Option<String> {
    let latest = fs::read_to_string(config_dir().ok()?.join("update/latest")).ok()?;
    newer(&latest, VERSION).then_some(latest)
}

/// 下载 `manifest` 中的新版并验证 Ed25519 签名，替换当前程序，并返回程序的位置。
pub fn install(manifest: &Manifest) -> Result<PathBuf> {
    let Some(sig_path) = manifest.sig_path.as_deref() else {
        bail!("网盘里的新版本没有签名，不能自动更新");
    };
    let dir = work_dir()?;
    let sig_file = dir.join(format!("{}.sig", manifest.file_name));
    let new = dir.join(if cfg!(windows) {
        "gitsync.exe"
    } else {
        "gitsync"
    });
    let sig_url = download_url(sig_path).context("获取签名下载地址失败")?;
    download(&sig_url, &sig_file, 30).context("下载签名失败")?;
    let sig_text = fs::read_to_string(&sig_file).context("读取签名文件失败")?;
    let _ = fs::remove_file(&sig_file);

    let bin_url = download_url(&manifest.file_path).context("获取新版本下载地址失败")?;
    download(&bin_url, &new, 600).context("下载新版本失败")?;
    let key = env::var("GITSYNC_UPDATE_PUBLIC_KEY").unwrap_or_else(|_| PUBLIC_KEY.to_string());
    let result = verify(&new, manifest, &sig_text, &key).and_then(|()| {
        // 通过符号链接运行时，替换它指向的文件。
        let exe = env::current_exe().context("找不到 gitsync 程序")?;
        let exe = if cfg!(windows) {
            exe
        } else {
            exe.canonicalize()?
        };
        replace(&new, &exe).with_context(|| format!("替换 {} 失败", exe.display()))?;
        Ok(exe)
    });
    let _ = fs::remove_file(&new);
    result
}

/// 构造被签名的消息：`"gitsync-update\n<文件名>\n<SHA-256 十六进制>\n"`。
fn signature_message(file_name: &str, sha256_bytes: &[u8]) -> String {
    let hex: String = sha256_bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("gitsync-update\n{file_name}\n{hex}\n")
}

/// 验证 Ed25519 签名，并确认新程序能在本机运行且版本号一致。
fn verify(file: &Path, manifest: &Manifest, sig_b64: &str, pub_b64: &str) -> Result<()> {
    let bytes = fs::read(file).context("读取下载的文件失败")?;
    if manifest.size > 0 && bytes.len() as u64 != manifest.size {
        bail!(
            "下载的文件不完整（{} / {} 字节），请重试",
            bytes.len(),
            manifest.size
        );
    }
    verify_signature(&bytes, &manifest.file_name, sig_b64, pub_b64)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(file, fs::Permissions::from_mode(0o755))?;
    }
    let out = Command::new(file).arg("--version").output();
    let out = out.context("新版本无法在本机运行")?;
    if String::from_utf8_lossy(&out.stdout).trim() != format!("gitsync {}", manifest.version) {
        bail!("新版本无法在本机运行");
    }
    Ok(())
}

fn verify_signature(bytes: &[u8], file_name: &str, sig_b64: &str, pub_b64: &str) -> Result<()> {
    let pub_key = decode_base64(pub_b64.trim()).context("更新公钥有误")?;
    let sig = decode_base64(sig_b64.trim()).context("签名文件不对")?;
    if pub_key.len() != 32 {
        bail!("更新公钥有误");
    }
    if sig.len() != 64 {
        bail!("签名文件不对");
    }
    let sum = digest(&SHA256, bytes);
    let msg = signature_message(file_name, sum.as_ref());
    if UnparsedPublicKey::new(&ED25519, pub_key)
        .verify(msg.as_bytes(), &sig)
        .is_err()
    {
        bail!("签名对不上，文件可能在下载途中被改过，已停止更新");
    }
    Ok(())
}

/// 正在运行的程序不能原地覆盖：先复制到同一目录，再改名。
fn replace(new: &Path, exe: &Path) -> Result<()> {
    let staged = beside(exe, ".new");
    let result = fs::copy(new, &staged)
        .and_then(|_| {
            if cfg!(windows) {
                // Windows 不能替换正在运行的程序，但可以给它改名；之后由 remove_old 删除。
                let old = beside(exe, ".old");
                remove_old(exe)?;
                fs::rename(exe, &old)?;
                fs::rename(&staged, exe).inspect_err(|_| {
                    let _ = fs::rename(&old, exe);
                })
            } else {
                fs::rename(&staged, exe)
            }
        })
        .inspect_err(|_| {
            let _ = fs::remove_file(&staged);
        });
    match result {
        Err(err) if err.kind() == ErrorKind::PermissionDenied && cfg!(unix) => {
            ui::note(&format!("需要管理员权限写入 {}", exe.display()));
            let status = Command::new("sudo")
                .args(["install", "-m", "755"])
                .args([new, exe])
                .status()
                .context("无法运行 sudo")?;
            if !status.success() {
                bail!("没有获得管理员权限");
            }
            Ok(())
        }
        other => Ok(other?),
    }
}

/// 删除 Windows 上更新时留下的旧程序；它还在运行时会失败。
fn remove_old(exe: &Path) -> std::io::Result<()> {
    match fs::remove_file(beside(exe, ".old")) {
        Err(err) if err.kind() != ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn beside(exe: &Path, suffix: &str) -> PathBuf {
    let mut path = exe.as_os_str().to_os_string();
    path.push(suffix);
    path.into()
}

/// 在后台服务中定期检查新版本。只记录，不安装。
pub fn watch_for_updates() {
    std::thread::spawn(|| loop {
        // 先等待：避免登录时网络还没有连接。
        std::thread::sleep(Duration::from_secs(60));
        if cfg!(windows) {
            let _ = env::current_exe().map(|exe| remove_old(&exe));
        }
        if due() {
            match check() {
                Ok(manifest) if manifest.is_newer() => {
                    info!("有新版本 {}，运行 gitsync update 更新", manifest.version);
                }
                Ok(_) => {}
                Err(err) => debug!("{err:#}"),
            }
        }
        std::thread::sleep(Duration::from_secs(60 * 60));
    });
}

fn due() -> bool {
    if !Allowed::load().is_ok_and(|config| config.check_update) {
        return false;
    }
    if update_share().is_err() {
        return false;
    }
    let last = config_dir()
        .ok()
        .and_then(|dir| modified(&dir.join("update/latest")));
    last.is_none_or(|at| at.elapsed().is_ok_and(|age| age >= CHECK_EVERY))
}

fn cloudreve_get<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T> {
    let out = Command::new("curl")
        .args(["-fsSL", "--retry", "2", "--connect-timeout", "10", "--max-time", "20"])
        .arg(url)
        .output()
        .context("无法运行 curl")?;
    if !out.status.success() {
        bail!("连不上网盘：{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    parse_cloudreve(&out.stdout)
}

fn download_url(path: &str) -> Result<String> {
    let body = serde_json::json!({ "uris": [path], "download": true }).to_string();
    let url = format!("{}/api/v4/file/url", update_server());
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--retry",
            "2",
            "--connect-timeout",
            "10",
            "--max-time",
            "20",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            &body,
        ])
        .arg(&url)
        .output()
        .context("无法运行 curl")?;
    if !out.status.success() {
        bail!("连不上网盘：{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let data: UrlData = parse_cloudreve(&out.stdout)?;
    data.urls
        .into_iter()
        .map(|u| u.url)
        .find(|u| !u.is_empty())
        .context("网盘没有给出下载地址")
}

fn parse_cloudreve<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T> {
    let resp: CloudreveResp<T> = serde_json::from_slice(bytes).context("无法解析网盘返回内容")?;
    if resp.code != 0 {
        bail!("网盘：{}（{}）", resp.msg, resp.code);
    }
    resp.data.context("网盘返回数据为空")
}

fn download(url: &str, to: &Path, max_secs: u32) -> Result<()> {
    let out = Command::new("curl")
        .args(["-fsSL", "--retry", "2", "--connect-timeout", "10"])
        .args(["--max-time", &max_secs.to_string(), "-o"])
        .arg(to)
        .arg(url)
        .output()
        .context("无法运行 curl")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// 测试或部署时可用环境变量覆盖网盘地址和分享码。
fn update_server() -> String {
    env::var("GITSYNC_UPDATE_SERVER")
        .unwrap_or_else(|_| UPDATE_SERVER.to_string())
        .trim_end_matches('/')
        .to_string()
}

fn update_share() -> Result<String> {
    let share = env::var("GITSYNC_UPDATE_SHARE").unwrap_or_else(|_| UPDATE_SHARE.to_string());
    let share = share.trim();
    if share.is_empty() {
        bail!("尚未配置更新网盘分享码，请先运行 Flow 流水线获取分享码后再更新");
    }
    Ok(share.to_string())
}

fn work_dir() -> Result<PathBuf> {
    let dir = config_dir()?.join("update");
    fs::create_dir_all(&dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
    Ok(dir)
}

/// 与流水线中的制品名一致。
fn platform() -> &'static str {
    match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => "macos-arm64",
        ("windows", "x86_64") => "windows-x64",
        _ => "本机系统",
    }
}

fn newer(a: &str, b: &str) -> bool {
    let parts = |version: &str| -> Option<Vec<u64>> {
        version.trim().split('.').map(|n| n.parse().ok()).collect()
    };
    let (Some(a), Some(b)) = (parts(a), parts(b)) else {
        return false;
    };
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

/// 标准 Base64 解码（忽略空白，支持 `=` 填充）。
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for (idx, chunk) in clean.chunks_exact(4).enumerate() {
        let last = idx + 1 == clean.len() / 4;
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' {
            if !last || chunk[3] != b'=' {
                return None;
            }
            break;
        }
        let c = val(chunk[2])?;
        out.push((b << 4) | (c >> 2));
        if chunk[3] == b'=' {
            if !last {
                return None;
            }
            break;
        }
        let d = val(chunk[3])?;
        out.push((c << 6) | d);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn encode_base64(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0];
            let b1 = chunk.get(1).copied().unwrap_or(0);
            let b2 = chunk.get(2).copied().unwrap_or(0);
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            if chunk.len() > 1 {
                out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(TABLE[(b2 & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    fn key() -> Ed25519KeyPair {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
    }

    #[test]
    fn picks_newest_matching_cli_artifact_with_signature() {
        let files = vec![
            ShareFile {
                kind: 0,
                name: "gitsync-setup-0.2.9-amd64.exe".into(),
                size: 100,
                path: "cloudreve://x@share/gitsync-setup-0.2.9-amd64.exe".into(),
            },
            ShareFile {
                kind: 0,
                name: "gitsync-0.7.9-windows-x64.exe".into(),
                size: 100,
                path: "cloudreve://x@share/gitsync-0.7.9-windows-x64.exe".into(),
            },
            ShareFile {
                kind: 0,
                name: "gitsync-0.7.10-windows-x64.exe".into(),
                size: 200,
                path: "cloudreve://x@share/gitsync-0.7.10-windows-x64.exe".into(),
            },
            ShareFile {
                kind: 0,
                name: "gitsync-0.7.10-windows-x64.exe.sig".into(),
                size: 90,
                path: "cloudreve://x@share/gitsync-0.7.10-windows-x64.exe.sig".into(),
            },
        ];
        let manifest = Manifest::pick(&files, "windows-x64").unwrap();
        assert_eq!(manifest.version, "0.7.10");
        assert_eq!(manifest.file_name, "gitsync-0.7.10-windows-x64.exe");
        assert_eq!(
            manifest.sig_path.as_deref(),
            Some("cloudreve://x@share/gitsync-0.7.10-windows-x64.exe.sig")
        );
    }

    #[test]
    fn verifies_ed25519_signature_and_rejects_tampering() {
        let ours = key();
        let pub_b64 = encode_base64(ours.public_key().as_ref());
        let data = b"binary payload";
        let name = "gitsync-0.7.24-windows-x64.exe";
        let sum = digest(&SHA256, data);
        let msg = signature_message(name, sum.as_ref());
        let sig_b64 = encode_base64(ours.sign(msg.as_bytes()).as_ref());

        verify_signature(data, name, &sig_b64, &pub_b64).unwrap();
        assert!(verify_signature(b"tampered", name, &sig_b64, &pub_b64).is_err());
        assert!(verify_signature(data, "other.exe", &sig_b64, &pub_b64).is_err());
        let other = key();
        let other_pub = encode_base64(other.public_key().as_ref());
        assert!(verify_signature(data, name, &sig_b64, &other_pub).is_err());
        assert_eq!(decode_base64(PUBLIC_KEY).unwrap().len(), 32);
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("0.7.10", "0.7.9"));
        assert!(newer("0.7.23.2", "0.7.23"));
        assert!(newer("1.0.0\n", "0.99.99"));
        assert!(!newer("0.7.9", "0.7.9"));
        assert!(!newer("0.7.9", "0.7.10"));
        assert!(!newer("bad", "0.1.0"));
    }
}
