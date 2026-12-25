//! gitsync 传输所用的 TLS（DESIGN.md §11）：仅 TLS 1.3，双方都出示证书，
//! 信任来自固定的密钥（信任列表），而不是证书颁发机构或主机名。

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, ClientConfig, Connection, DigitallySignedStruct, DistinguishedName, Error,
    ServerConfig, SignatureScheme,
};

use crate::identity::{fingerprint_of_cert, Identity};
use crate::trust::TrustList;

mod receive;

const TRANSFER_BUFFER_SIZE: usize = 64 * 1024;

/// 客户端请求的名字。不会用它来校验证书。
pub const SERVER_NAME: &str = "gitsync";

pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// 校验器接受哪些密钥。
#[derive(Debug, Clone)]
pub enum Accept {
    /// 只接受这个密钥（客户端确认连上的就是目标对端）。
    Key(String),
    /// 接受信任列表中的任意密钥，在握手时读取（服务端）。
    TrustList,
    /// 接受任何密钥：仅在配对时使用，配对流程会自行校验密钥。
    Any,
}

/// 如果对端证书的密钥在接受范围内则接受，并记住所见到的密钥，
/// 以便在报错时说明是哪个密钥。
#[derive(Debug)]
pub struct Pinned {
    accept: Accept,
    provider: Arc<CryptoProvider>,
    seen: Mutex<Option<String>>,
}

impl Pinned {
    pub fn new(accept: Accept) -> Arc<Self> {
        Arc::new(Self {
            accept,
            provider: provider(),
            seen: Mutex::new(None),
        })
    }

    /// 对端出示的密钥的指纹（如果出示了）。
    pub fn seen(&self) -> Option<String> {
        self.seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), Error> {
        let key = fingerprint_of_cert(cert)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        *self.seen.lock().unwrap_or_else(|p| p.into_inner()) = Some(key.clone());
        let ok = match &self.accept {
            Accept::Key(expected) => *expected == key,
            Accept::TrustList => TrustList::load()
                .map(|list| list.machine_for(&key).is_some())
                .unwrap_or(false),
            Accept::Any => true,
        };
        if ok {
            Ok(())
        } else {
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify13(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(end_entity)
            .map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("不使用 TLS 1.2".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.verify13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for Pinned {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(end_entity)
            .map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("不使用 TLS 1.2".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.verify13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

pub fn client_config(identity: &Identity, verifier: Arc<Pinned>) -> Result<Arc<ClientConfig>> {
    let config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.cert.clone()], identity.private_key())
        .context("设置 TLS 失败")?;
    Ok(Arc::new(config))
}

pub fn server_config(identity: &Identity, verifier: Arc<Pinned>) -> Result<Arc<ServerConfig>> {
    let config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.cert.clone()], identity.private_key())
        .context("设置 TLS 失败")?;
    Ok(Arc::new(config))
}

/// 在 TLS 连接与本地程序之间双向复制数据（`input` 是要发送的内容，
/// `output` 接收到达的内容），直到对端关闭连接。
///
/// 使用两个线程：当前线程阻塞在套接字上，另一个阻塞在 `input` 上，因此两个方向
/// 互不等待。连接状态只会短暂加锁，绝不在网络 I/O 期间持锁。设置
/// `close_when_input_ends` 时，`input` 结束就关闭连接（服务端，upload-pack 完成时）；
/// 否则只由对端关闭。
pub fn pump(
    conn: Connection,
    sock: TcpStream,
    input: impl Read + Send + 'static,
    mut output: impl Write,
    close_when_input_ends: bool,
) -> Result<()> {
    let conn = Arc::new(Mutex::new(conn));
    // 加密后的记录必须按生成的顺序写入套接字。
    let send = Arc::new(Mutex::new(sock.try_clone()?));

    {
        let (conn, send) = (conn.clone(), send.clone());
        thread::spawn(move || {
            let _ = send_all(&conn, &send, input, close_when_input_ends);
        });
    }

    let mut sock = sock;
    let mut buf = vec![0u8; TRANSFER_BUFFER_SIZE];
    // 首轮只取出握手时已经收到的明文。
    let mut received = 0;
    loop {
        let batch = receive::decode(&conn, &buf[..received])?;
        if !batch.plain.is_empty() {
            output.write_all(&batch.plain)?;
            output.flush()?;
        }
        if batch.closed {
            return Ok(());
        }
        if batch.wants_write {
            flush_tls(&conn, &send)?;
        }
        received = match sock.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => 0,
            Err(err) => return Err(err.into()),
        };
    }
}

fn send_all(
    conn: &Mutex<Connection>,
    send: &Mutex<TcpStream>,
    mut input: impl Read,
    close_when_input_ends: bool,
) -> Result<()> {
    let mut buf = vec![0u8; TRANSFER_BUFFER_SIZE];
    loop {
        let n = match input.read(&mut buf) {
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => 0,
        };
        if n == 0 {
            if close_when_input_ends {
                lock(conn).send_close_notify();
                flush_tls(conn, send)?;
                let _ = lock(send).shutdown(Shutdown::Write);
            }
            return Ok(());
        }
        lock(conn).writer().write_all(&buf[..n])?;
        flush_tls(conn, send)?;
    }
}

/// 发送连接中排队的所有加密数据。
fn flush_tls(conn: &Mutex<Connection>, send: &Mutex<TcpStream>) -> Result<()> {
    let mut sock = lock(send);
    let mut records = Vec::new();
    {
        let mut conn = lock(conn);
        while conn.wants_write() {
            conn.write_tls(&mut records)?;
        }
    }
    sock.write_all(&records)?;
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}
