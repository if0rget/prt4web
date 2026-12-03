//! HTTPS / WSS 监听：用户导入自己域名（解析到 127.0.0.1）的证书后，
//! 在 [`TLS_PORTS`] 上提供与 HTTP 完全相同的接口，供 HTTPS 网页访问。
//!
//! 私钥只在内存里交给 rustls，本模块的错误信息和日志都不包含私钥内容。

use crate::security::HostPolicy;
use crate::{routes, AppState};
use axum::serve::Listener;
use serde::Serialize;
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::rustls::crypto::ring::{default_provider, sign::any_supported_type};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::sign::CertifiedKey;
use tokio_rustls::rustls::InconsistentKeys;
use tokio_rustls::rustls::{self, version, ServerConfig};
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

/// 依次尝试的 HTTPS 端口。
pub const TLS_PORTS: [u16; 3] = [17531, 17532, 17533];

/// TLS 握手的时限，超时的连接直接丢弃。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// 同时进行中的握手数量上限，超过时新连接直接关闭。
const MAX_HANDSHAKES: usize = 64;
/// 关闭监听时等待现有连接结束的时长，超时后强制断开。
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// PEM 格式的证书（可含证书链，第一张是本机证书）和私钥。
pub struct TlsIdentity {
    pub cert_pem: Vec<u8>,
    pub key_pem: Vec<u8>,
}

impl fmt::Debug for TlsIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsIdentity").finish_non_exhaustive()
    }
}

/// 证书摘要，可以交给设置页显示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CertInfo {
    /// 证书上的 DNS 名称（小写），可能含 `*.example.com` 形式的通配名。
    pub dns_names: Vec<String>,
    /// 到期时间，RFC 3339（UTC），例如 `2027-03-01T08:00:00Z`。
    pub not_after: String,
    pub expired: bool,
}

/// 证书或私钥不可用的原因。`Display` 是给用户看的中文说明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsError {
    InvalidCertificate(String),
    InvalidKey(String),
    KeyMismatch,
    Expired,
    NoDnsName,
}

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TlsError::InvalidCertificate(why) => write!(f, "证书文件无效：{why}"),
            TlsError::InvalidKey(why) => write!(f, "私钥文件无效：{why}"),
            TlsError::KeyMismatch => f.write_str("私钥与证书不匹配"),
            TlsError::Expired => f.write_str("证书已过期"),
            TlsError::NoDnsName => {
                f.write_str("证书里没有域名（DNS 名称），浏览器无法用它访问本机")
            }
        }
    }
}

impl std::error::Error for TlsError {}

/// 启动 HTTPS 监听失败的原因。
#[derive(Debug)]
pub enum ServeTlsError {
    Tls(TlsError),
    Io(io::Error),
}

impl fmt::Display for ServeTlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServeTlsError::Tls(e) => e.fmt(f),
            ServeTlsError::Io(e) => write!(f, "无法监听 HTTPS 端口：{e}"),
        }
    }
}

impl std::error::Error for ServeTlsError {}

impl From<TlsError> for ServeTlsError {
    fn from(e: TlsError) -> Self {
        ServeTlsError::Tls(e)
    }
}

impl From<io::Error> for ServeTlsError {
    fn from(e: io::Error) -> Self {
        ServeTlsError::Io(e)
    }
}

/// 解析好的证书与私钥，可以直接交给 rustls。
struct Parsed {
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    info: CertInfo,
}

/// 解析并检查：证书链能解析、私钥能解析、私钥与证书匹配、证书里至少有一个 DNS 名称。
/// 过期不算错误，只在 [`CertInfo::expired`] 里标出。
pub fn inspect_identity(id: &TlsIdentity) -> Result<CertInfo, TlsError> {
    parse_identity(id).map(|p| p.info)
}

fn parse_identity(id: &TlsIdentity) -> Result<Parsed, TlsError> {
    let chain = CertificateDer::pem_slice_iter(&id.cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| TlsError::InvalidCertificate("无法解析 PEM 格式的证书".into()))?;
    let Some(leaf) = chain.first() else {
        return Err(TlsError::InvalidCertificate(
            "文件里没有 PEM 格式的证书（应以 -----BEGIN CERTIFICATE----- 开头）".into(),
        ));
    };
    let info = cert_info(leaf)?;

    let key = parse_key(&id.key_pem)?;
    let signing_key = any_supported_type(&key).map_err(|_| {
        TlsError::InvalidKey("不支持这种私钥类型（支持 RSA、ECDSA、Ed25519）".into())
    })?;
    match CertifiedKey::new(chain.clone(), signing_key).keys_match() {
        Ok(()) => {}
        Err(rustls::Error::InconsistentKeys(InconsistentKeys::KeyMismatch)) => {
            return Err(TlsError::KeyMismatch)
        }
        Err(_) => return Err(TlsError::InvalidCertificate("无法读取证书里的公钥".into())),
    }
    if info.dns_names.is_empty() {
        return Err(TlsError::NoDnsName);
    }
    Ok(Parsed { chain, key, info })
}

fn parse_key(pem: &[u8]) -> Result<PrivateKeyDer<'static>, TlsError> {
    let text = String::from_utf8_lossy(pem);
    if text.contains("ENCRYPTED PRIVATE KEY") || text.contains("Proc-Type: 4,ENCRYPTED") {
        return Err(TlsError::InvalidKey(
            "私钥设置了密码（已加密），请先去掉密码再导入，例如 openssl pkey -in 原文件 -out 新文件".into(),
        ));
    }
    // 不透传底层错误，以免把私钥内容带进错误信息。
    PrivateKeyDer::from_pem_slice(pem).map_err(|_| {
        TlsError::InvalidKey(
            "无法解析 PEM 格式的私钥（支持 PKCS#8、PKCS#1 RSA、SEC1 EC 格式）".into(),
        )
    })
}

fn cert_info(der: &CertificateDer<'_>) -> Result<CertInfo, TlsError> {
    let (_, cert) = X509Certificate::from_der(der.as_ref())
        .map_err(|_| TlsError::InvalidCertificate("无法解析证书内容".into()))?;
    let mut dns_names = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for name in &san.value.general_names {
            if let GeneralName::DNSName(dns) = name {
                let dns = dns.to_ascii_lowercase();
                if !dns.is_empty() && !dns_names.contains(&dns) {
                    dns_names.push(dns);
                }
            }
        }
    }
    let not_after = cert.validity().not_after;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let t = not_after.to_datetime();
    Ok(CertInfo {
        dns_names,
        not_after: format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second()
        ),
        expired: not_after.timestamp() < now,
    })
}

/// 运行中的 HTTPS 监听。丢弃它与调用 [`TlsHandle::shutdown`] 一样会停止监听，只是不等待。
pub struct TlsHandle {
    port: u16,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl TlsHandle {
    /// 实际监听的端口。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 停止接受新连接并释放端口，最多等 2 秒让服务任务退出。
    /// 已经建立的 WSS 连接不受影响，直到客户端自己断开。
    pub async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let task = &mut self.task;
        if tokio::time::timeout(SHUTDOWN_GRACE, &mut *task)
            .await
            .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

impl fmt::Debug for TlsHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsHandle")
            .field("port", &self.port)
            .finish()
    }
}

/// 在 127.0.0.1 上依次尝试 `ports`，提供与 HTTP 相同的全部接口（含 WebSocket）。
///
/// Host 只接受 `127.0.0.1`、`localhost` 和证书上的 DNS 名称（`*.example.com` 只通配一级），
/// 端口必须是实际监听的端口。与 HTTP 监听共用 `state`，因此令牌和任务互通。
pub async fn serve_tls(
    state: AppState,
    id: TlsIdentity,
    ports: &[u16],
) -> Result<TlsHandle, ServeTlsError> {
    let parsed = parse_identity(&id)?;
    let mut config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
        .with_protocol_versions(&[&version::TLS13, &version::TLS12])
        .map_err(|_| TlsError::InvalidKey("不支持这种私钥类型".into()))?
        .with_no_client_auth()
        .with_single_cert(parsed.chain, parsed.key)
        .map_err(|_| TlsError::InvalidKey("不支持这种私钥类型".into()))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));

    let tcp = bind_first(ports).await?;
    let port = tcp.local_addr()?.port();
    let hosts = parsed
        .info
        .dns_names
        .iter()
        .fold(HostPolicy::loopback(Some(port)), |p, name| {
            p.with_hostname(name)
        });
    let app = routes::build(state, hosts);
    let listener = TlsListener {
        tcp,
        acceptor,
        handshakes: JoinSet::new(),
    };
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let result = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stopped.await;
            })
            .await;
        if let Err(e) = result {
            eprintln!("HTTPS 服务异常退出：{e}");
        }
    });
    Ok(TlsHandle {
        port,
        stop: Some(stop),
        task,
    })
}

async fn bind_first(ports: &[u16]) -> io::Result<TcpListener> {
    let mut last_err = None;
    for &port in ports {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => return Ok(listener),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "没有可尝试的端口")))
}

/// 接受 TCP 连接并在后台完成 TLS 握手；慢的握手不会挡住其他连接。
struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    handshakes: JoinSet<Option<(TlsStream<TcpStream>, SocketAddr)>>,
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                accepted = self.tcp.accept() => match accepted {
                    Ok((stream, addr)) => {
                        if self.handshakes.len() >= MAX_HANDSHAKES {
                            continue; // 丢弃 stream 即关闭连接
                        }
                        let acceptor = self.acceptor.clone();
                        self.handshakes.spawn(async move {
                            match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                                Ok(Ok(tls)) => Some((tls, addr)),
                                _ => None,
                            }
                        });
                    }
                    // 与 axum 自带的 TcpListener 一样：出错（例如文件描述符用尽）时稍等再试。
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                },
                Some(done) = self.handshakes.join_next(), if !self.handshakes.is_empty() => {
                    if let Ok(Some(conn)) = done {
                        return conn;
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}
