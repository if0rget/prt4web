//! HTTPS / WSS 监听与证书检查。证书用 rcgen 现场生成，客户端把它当作信任根，
//! 并把证书上的域名解析到 127.0.0.1。

use async_trait::async_trait;
use prt_print::{PrintBackend, PrintError, PrintOptions, Printer};
use prt_server::{
    inspect_identity, serve_tls, serve_with_state, Allowlist, AppState, Authorizer, HtmlRenderer,
    ServerDeps, TlsError, TlsIdentity,
};
use rcgen::{date_time_ymd, CertificateParams, KeyPair, SanType};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tempfile::TempDir;
use tokio_rustls::rustls;

const ORIGIN: &str = "https://shop.example";

struct AllowAll;

#[async_trait]
impl Authorizer for AllowAll {
    async fn ask(&self, _origin: &str) -> bool {
        true
    }
}

struct FakeBackend;

impl PrintBackend for FakeBackend {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError> {
        Ok(vec![Printer {
            name: "PDF".into(),
            is_default: true,
        }])
    }

    fn print_pdf(&self, _pdf: &[u8], _opts: &PrintOptions) -> Result<String, PrintError> {
        Err(PrintError::Unsupported)
    }
}

struct FakeHtml;

#[async_trait]
impl HtmlRenderer for FakeHtml {
    async fn html_to_pdf(
        &self,
        _html: &str,
        _page: &prt_core::HtmlPage,
    ) -> Result<Vec<u8>, String> {
        Err("not used".into())
    }
}

fn state() -> (TempDir, AppState) {
    let dir = TempDir::new().unwrap();
    let deps = ServerDeps {
        backend: Arc::new(FakeBackend),
        authorizer: Arc::new(AllowAll),
        html: Arc::new(FakeHtml),
        allowlist: Arc::new(Allowlist::load(dir.path().join("allowlist.json"))),
    };
    (dir, AppState::new(deps))
}

struct Generated {
    cert_pem: String,
    key_pem: String,
}

impl Generated {
    fn identity(&self) -> TlsIdentity {
        TlsIdentity {
            cert_pem: self.cert_pem.clone().into_bytes(),
            key_pem: self.key_pem.clone().into_bytes(),
        }
    }
}

fn generate(params: CertificateParams) -> Generated {
    let key = KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    Generated {
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    }
}

fn cert_for(names: &[&str]) -> Generated {
    generate(
        CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).unwrap(),
    )
}

/// 信任 `cert` 的 HTTPS 客户端，把 `names` 都解析到 127.0.0.1:`port`。
fn client(cert: &Generated, names: &[&str], port: u16) -> reqwest::Client {
    let mut roots = rustls::RootCertStore::empty();
    let der = rustls::pki_types::CertificateDer::from_pem_slice(cert.cert_pem.as_bytes()).unwrap();
    roots.add(der).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let mut builder = reqwest::Client::builder().tls_backend_preconfigured(config);
    for name in names {
        builder = builder.resolve(name, SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    }
    builder.build().unwrap()
}

use rustls::pki_types::pem::PemObject;

/// 用 `url_host` 建立 TLS 连接（证书按它校验），但请求头里的 Host 是 `host_header`。
async fn get_status(client: &reqwest::Client, url_host: &str, port: u16, host_header: &str) -> u16 {
    client
        .get(format!("https://{url_host}:{port}/v1/ping"))
        .header("host", host_header)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[test]
fn inspect_reports_names_and_expiry() {
    let info = inspect_identity(&cert_for(&["print.test"]).identity()).unwrap();
    assert_eq!(info.dns_names, vec!["print.test".to_string()]);
    assert!(!info.expired);
    // RFC 3339，UTC
    assert!(info.not_after.ends_with('Z'), "{}", info.not_after);
    assert_eq!(
        info.not_after.len(),
        "2026-01-01T00:00:00Z".len(),
        "{}",
        info.not_after
    );
    let json = serde_json::to_value(&info).unwrap();
    assert_eq!(json["dnsNames"][0], "print.test");
    assert_eq!(json["expired"], false);
    assert!(json["notAfter"].is_string());
}

#[test]
fn inspect_flags_expired_certificate() {
    let mut params = CertificateParams::new(vec!["print.test".to_string()]).unwrap();
    params.not_before = date_time_ymd(2000, 1, 1);
    params.not_after = date_time_ymd(2001, 1, 1);
    let info = inspect_identity(&generate(params).identity()).unwrap();
    assert!(info.expired);
    assert_eq!(info.not_after, "2001-01-01T00:00:00Z");
}

#[test]
fn inspect_rejects_garbage() {
    let good = cert_for(&["print.test"]);
    let bad_cert = TlsIdentity {
        cert_pem: b"hello".to_vec(),
        key_pem: good.key_pem.clone().into_bytes(),
    };
    assert!(matches!(
        inspect_identity(&bad_cert),
        Err(TlsError::InvalidCertificate(_))
    ));
    let bad_key = TlsIdentity {
        cert_pem: good.cert_pem.clone().into_bytes(),
        key_pem: b"hello".to_vec(),
    };
    assert!(matches!(
        inspect_identity(&bad_key),
        Err(TlsError::InvalidKey(_))
    ));
}

#[test]
fn inspect_rejects_encrypted_key() {
    let good = cert_for(&["print.test"]);
    let encrypted = TlsIdentity {
        cert_pem: good.cert_pem.into_bytes(),
        key_pem: b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nMIIBvTBXBgkqhkiG9w0BBQ0wSjApBgkqhkiG9w0BBQwwHAQI\n-----END ENCRYPTED PRIVATE KEY-----\n".to_vec(),
    };
    match inspect_identity(&encrypted) {
        Err(TlsError::InvalidKey(msg)) => assert!(msg.contains("密码"), "{msg}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn inspect_rejects_mismatched_key() {
    let a = cert_for(&["print.test"]);
    let b = cert_for(&["print.test"]);
    let mixed = TlsIdentity {
        cert_pem: a.cert_pem.into_bytes(),
        key_pem: b.key_pem.into_bytes(),
    };
    assert!(matches!(
        inspect_identity(&mixed),
        Err(TlsError::KeyMismatch)
    ));
}

#[test]
fn inspect_rejects_certificate_without_dns_name() {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.subject_alt_names = vec![SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST))];
    assert!(matches!(
        inspect_identity(&generate(params).identity()),
        Err(TlsError::NoDnsName)
    ));
}

#[test]
fn error_messages_never_contain_the_key() {
    let a = cert_for(&["print.test"]);
    let b = cert_for(&["print.test"]);
    let mixed = TlsIdentity {
        cert_pem: a.cert_pem.into_bytes(),
        key_pem: b.key_pem.clone().into_bytes(),
    };
    let err = inspect_identity(&mixed).unwrap_err();
    let body: String = b
        .key_pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    let text = format!("{err} {err:?}");
    assert!(!text.contains(&body[..20]), "{text}");
}

#[tokio::test]
async fn https_ping_works_with_cert_hostname() {
    let (_dir, state) = state();
    let cert = cert_for(&["print.test"]);
    let handle = serve_tls(state, cert.identity(), &[0]).await.unwrap();
    let port = handle.port();
    let c = client(&cert, &["print.test"], port);
    let resp = c
        .get(format!("https://print.test:{port}/v1/ping"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["name"], "prt4web");
    handle.shutdown().await;
}

#[tokio::test]
async fn https_accepts_loopback_host_too() {
    let (_dir, state) = state();
    let cert = cert_for(&["print.test"]);
    let handle = serve_tls(state, cert.identity(), &[0]).await.unwrap();
    let port = handle.port();
    let c = client(&cert, &["print.test"], port);
    for host in [format!("127.0.0.1:{port}"), format!("localhost:{port}")] {
        assert_eq!(
            get_status(&c, "print.test", port, &host).await,
            200,
            "{host}"
        );
    }
    // 端口必须是 HTTPS 监听自己的端口
    assert_eq!(
        get_status(&c, "print.test", port, "print.test:1").await,
        403
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn https_rejects_other_hostnames() {
    let (_dir, state) = state();
    let cert = cert_for(&["print.test"]);
    let handle = serve_tls(state, cert.identity(), &[0]).await.unwrap();
    let port = handle.port();
    let c = client(&cert, &["print.test"], port);
    for host in [
        format!("evil.example:{port}"),
        format!("print.test.evil.example:{port}"),
        format!("a.print.test:{port}"),
        format!("print.test.:{port}"),
    ] {
        assert_eq!(
            get_status(&c, "print.test", port, &host).await,
            403,
            "{host}"
        );
    }
    // 主机名不区分大小写
    assert_eq!(
        get_status(&c, "print.test", port, &format!("PRINT.Test:{port}")).await,
        200
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn wildcard_certificate_matches_one_level() {
    let (_dir, state) = state();
    let cert = cert_for(&["*.print.test"]);
    let handle = serve_tls(state, cert.identity(), &[0]).await.unwrap();
    let port = handle.port();
    let c = client(&cert, &["a.print.test"], port);
    assert_eq!(
        get_status(&c, "a.print.test", port, &format!("a.print.test:{port}")).await,
        200
    );
    for host in [
        format!("a.b.print.test:{port}"),
        format!("print.test:{port}"),
        format!(".print.test:{port}"),
    ] {
        assert_eq!(
            get_status(&c, "a.print.test", port, &host).await,
            403,
            "{host}"
        );
    }
    handle.shutdown().await;
}

#[tokio::test]
async fn http_listener_still_rejects_cert_hostname() {
    let (_dir, state) = state();
    let cert = cert_for(&["print.test"]);
    let tls = serve_tls(state.clone(), cert.identity(), &[0])
        .await
        .unwrap();
    let (http_port, http) = serve_with_state(state, &[0]).await.unwrap();
    let resp = client(&cert, &[], 0)
        .get(format!("http://127.0.0.1:{http_port}/v1/ping"))
        .header("host", format!("print.test:{http_port}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    http.abort();
    tls.shutdown().await;
}

#[tokio::test]
async fn token_from_http_works_on_https() {
    let (_dir, state) = state();
    let cert = cert_for(&["print.test"]);
    let tls = serve_tls(state.clone(), cert.identity(), &[0])
        .await
        .unwrap();
    let (http_port, http) = serve_with_state(state, &[0]).await.unwrap();
    let body: serde_json::Value = client(&cert, &[], 0)
        .post(format!("http://127.0.0.1:{http_port}/v1/auth/request"))
        .header("origin", ORIGIN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let port = tls.port();
    let c = client(&cert, &["print.test"], port);
    let resp = c
        .get(format!("https://print.test:{port}/v1/printers"))
        .header("origin", ORIGIN)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    http.abort();
    tls.shutdown().await;
}

#[tokio::test]
async fn websocket_works_over_tls() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let (_dir, state) = state();
    let cert = cert_for(&["print.test"]);
    let tls = serve_tls(state, cert.identity(), &[0]).await.unwrap();
    let port = tls.port();
    let c = client(&cert, &["print.test"], port);
    let body: serde_json::Value = c
        .post(format!("https://print.test:{port}/v1/auth/request"))
        .header("origin", ORIGIN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = body["token"].as_str().unwrap();

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from_pem_slice(cert.cert_pem.as_bytes()).unwrap())
        .unwrap();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect("print.test".try_into().unwrap(), tcp)
        .await
        .unwrap();
    let mut req = format!("wss://print.test:{port}/v1/ws?token={token}")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert("origin", ORIGIN.parse().unwrap());
    let (_ws, resp) = tokio_tungstenite::client_async(req, stream).await.unwrap();
    assert_eq!(resp.status(), 101);
    tls.shutdown().await;
}

#[tokio::test]
async fn shutdown_frees_the_port() {
    let (_dir, state) = state();
    let cert = cert_for(&["print.test"]);
    let handle = serve_tls(state, cert.identity(), &[0]).await.unwrap();
    let port = handle.port();
    assert_ne!(port, 0);
    handle.shutdown().await;
    tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .expect("关闭后端口应当可以再次绑定");
}

#[tokio::test]
async fn serve_tls_rejects_invalid_identity() {
    let (_dir, state) = state();
    let id = TlsIdentity {
        cert_pem: b"hello".to_vec(),
        key_pem: b"hello".to_vec(),
    };
    assert!(serve_tls(state, id, &[0]).await.is_err());
}

#[tokio::test]
async fn serve_tls_tries_next_port() {
    let (_dir, state) = state();
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = busy.local_addr().unwrap().port();
    let cert = cert_for(&["print.test"]);
    let handle = serve_tls(state, cert.identity(), &[busy_port, 0])
        .await
        .unwrap();
    assert_ne!(handle.port(), busy_port);
    handle.shutdown().await;
}
