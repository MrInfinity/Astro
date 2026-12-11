//! Optional HTTPS for phones on the LAN.
//!
//! Browsers only allow the screen wake lock (and some other features) on secure pages, and a
//! LAN address can't get a public certificate. astrod therefore makes its own small certificate
//! authority (kept in `<data-dir>/tls/`, valid ten years) and, at every start, a server
//! certificate for the machine's current names and LAN addresses signed by it. Install the CA
//! on the phone once (`/api/v1/pair/ca.crt`) and the page is trusted from then on, including on
//! a hotspot at a dark site with no internet.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, SanType,
};

/// Certificates ready to serve.
pub struct TlsMaterial {
    /// PEM of the local CA, for phones to install.
    pub ca_pem: String,
    /// SHA-256 fingerprint of the CA certificate (colon-separated hex), to check on the phone.
    pub ca_fingerprint: String,
    /// SHA-256 fingerprint of the server certificate, for clients that pin it (desktop sync).
    /// Stable across restarts until the LAN addresses change or it nears expiry.
    pub server_fingerprint: String,
    pub cert_pem: String,
    pub key_pem: String,
}

fn ca_params() -> CertificateParams {
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "astro-app local CA");
    dn.push(DnType::OrganizationName, "astro-app");
    p.distinguished_name = dn;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    p
}

/// (year, month, day) in UTC, `days_from_now` days from today.
fn date(days_from_now: i64) -> (i32, u8, u8) {
    let ts = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_hours(24 * days_from_now))
        .expect("date in range");
    // Timestamps format in UTC; jiff is built without time-zone support here.
    let ymd = ts.strftime("%Y %m %d").to_string();
    let mut it = ymd.split(' ').map(|p| p.parse::<i32>().expect("numeric date"));
    let (y, m, d) = (it.next().expect("y"), it.next().expect("m"), it.next().expect("d"));
    (y, m as u8, d as u8)
}

fn set_validity(p: &mut CertificateParams, from: (i32, u8, u8), to: (i32, u8, u8)) {
    p.not_before = rcgen::date_time_ymd(from.0, from.1, from.2);
    p.not_after = rcgen::date_time_ymd(to.0, to.1, to.2);
}

fn fingerprint(der: &[u8]) -> String {
    let hex = crate::auth::sha256_hex(der);
    hex.as_bytes()
        .chunks(2)
        .map(|c| std::str::from_utf8(c).expect("hex").to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

fn err(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

/// Load or create the CA in `dir`, then issue a fresh server certificate for `hosts`
/// (DNS names or IP addresses). `localhost` and 127.0.0.1 are always included.
pub fn prepare(dir: &Path, hosts: &[String]) -> std::io::Result<TlsMaterial> {
    std::fs::create_dir_all(dir)?;
    let (ca_key_path, ca_cert_path) = (dir.join("ca.key"), dir.join("ca.crt"));
    let mut params = ca_params();
    let (ca_key, ca_pem, ca_der) = if ca_key_path.is_file() && ca_cert_path.is_file() {
        let key = KeyPair::from_pem(&std::fs::read_to_string(&ca_key_path)?).map_err(err)?;
        let pem = std::fs::read_to_string(&ca_cert_path)?;
        let der = pem_to_der(&pem).ok_or_else(|| err("cannot parse ca.crt"))?;
        (key, pem, der)
    } else {
        let key = KeyPair::generate().map_err(err)?;
        set_validity(&mut params, date(-1), date(3650));
        let cert = params.self_signed(&key).map_err(err)?;
        let pem = cert.pem();
        write_private(&ca_key_path, key.serialize_pem().as_bytes())?;
        std::fs::write(&ca_cert_path, &pem)?;
        (key, pem, cert.der().to_vec())
    };
    let issuer = Issuer::new(ca_params(), &ca_key);

    let mut names: Vec<String> = vec!["localhost".into(), "127.0.0.1".into()];
    for h in hosts {
        if !names.contains(h) {
            names.push(h.clone());
        }
    }
    // Reuse the last server certificate when it covers the same names and has > 30 days left,
    // so a pinned fingerprint stays valid across restarts.
    let (leaf_crt, leaf_key, leaf_meta) = (dir.join("server.crt"), dir.join("server.key"), dir.join("server.json"));
    let today = date(0);
    if let (Ok(crt), Ok(key), Ok(meta)) =
        (std::fs::read_to_string(&leaf_crt), std::fs::read_to_string(&leaf_key), std::fs::read(&leaf_meta))
        && let Ok(meta) = serde_json::from_slice::<serde_json::Value>(&meta)
        && meta["names"] == serde_json::json!(names)
        && meta["renew_after"].as_array().is_some_and(|r| {
            let r: Vec<i64> = r.iter().filter_map(serde_json::Value::as_i64).collect();
            r.len() == 3 && (i64::from(today.0), i64::from(today.1), i64::from(today.2)) < (r[0], r[1], r[2])
        })
        && let Some(der) = pem_to_der(&crt)
    {
        return Ok(TlsMaterial {
            ca_fingerprint: fingerprint(&ca_der),
            server_fingerprint: fingerprint(&der),
            cert_pem: format!("{crt}{ca_pem}"),
            ca_pem,
            key_pem: key,
        });
    }
    let mut leaf = CertificateParams::default();
    leaf.subject_alt_names = names
        .iter()
        .map(|n| match n.parse::<IpAddr>() {
            Ok(ip) => Ok(SanType::IpAddress(ip)),
            Err(_) => n.clone().try_into().map(SanType::DnsName).map_err(err),
        })
        .collect::<std::io::Result<_>>()?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "astrod");
    leaf.distinguished_name = dn;
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature, KeyUsagePurpose::KeyEncipherment];
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    // Phones reject server certificates valid for more than 398 days.
    set_validity(&mut leaf, date(-1), date(390));
    let key = KeyPair::generate().map_err(err)?;
    let cert = leaf.signed_by(&key, &issuer).map_err(err)?;
    let renew = date(360);
    std::fs::write(&leaf_crt, cert.pem())?;
    write_private(&leaf_key, key.serialize_pem().as_bytes())?;
    std::fs::write(
        &leaf_meta,
        serde_json::json!({ "names": names, "renew_after": [renew.0, renew.1, renew.2] }).to_string(),
    )?;
    Ok(TlsMaterial {
        ca_fingerprint: fingerprint(&ca_der),
        server_fingerprint: fingerprint(cert.der()),
        cert_pem: format!("{}{ca_pem}", cert.pem()),
        ca_pem,
        key_pem: key.serialize_pem(),
    })
}

fn write_private(path: &PathBuf, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn pem_to_der(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    base64_decode(body.trim())
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= val(c)? << (18 - 6 * i);
        }
        let take = chunk.len() - 1;
        out.extend_from_slice(&n.to_be_bytes()[1..1 + take]);
    }
    Some(out)
}

/// The ring crypto provider. rustls marks it deprecated for lacking post-quantum key exchange;
/// we use it anyway because aws-lc needs extra build tools on Windows, and this only serves a
/// LAN page whose certificate the user installed themselves.
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Serve `app` over HTTPS until `shutdown` resolves.
pub async fn serve(
    addr: SocketAddr,
    app: Router,
    tls: &TlsMaterial,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(tls.cert_pem.as_bytes()).collect::<Result<_, _>>().map_err(err)?;
    let key = PrivateKeyDer::from_pem_slice(tls.key_pem.as_bytes()).map_err(err)?;
    let provider = provider();
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(err)?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(err)?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let handle = axum_server::Handle::new();
    let h = handle.clone();
    tokio::spawn(async move {
        shutdown.await;
        h.graceful_shutdown(Some(std::time::Duration::from_secs(5)));
    });
    axum_server::bind_rustls(addr, axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(config)))
        .handle(handle)
        .serve(app.into_make_service_with_connect_info::<SocketAddr>())
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ca_is_reused_and_leaf_covers_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let a = prepare(dir.path(), &["192.168.137.1".into(), "astro-laptop".into()]).unwrap();
        let b = prepare(dir.path(), &["10.0.0.5".into()]).unwrap();
        assert_eq!(a.ca_fingerprint, b.ca_fingerprint, "the CA survives restarts");
        assert_ne!(a.server_fingerprint, b.server_fingerprint, "new addresses → new server certificate");
        let c = prepare(dir.path(), &["10.0.0.5".into()]).unwrap();
        assert_eq!(b.server_fingerprint, c.server_fingerprint, "same addresses → same certificate (pinnable)");
        assert_eq!(b.key_pem, c.key_pem);
        assert_eq!(a.ca_fingerprint.len(), 32 * 3 - 1);
        assert!(a.cert_pem.matches("BEGIN CERTIFICATE").count() == 2, "leaf + CA chain");
        assert!(a.key_pem.contains("PRIVATE KEY"));
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
    }

    #[tokio::test]
    async fn serves_https() {
        let dir = tempfile::tempdir().unwrap();
        let tls = prepare(dir.path(), &[]).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let app = Router::new().route("/", axum::routing::get(|| async { "ok" }));
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            serve(addr, app, &tls, async {
                let _ = rx.await;
            })
            .await
        });
        // A TLS client that trusts our CA.
        let mut roots = rustls::RootCertStore::empty();
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        let ca = CertificateDer::from_pem_file(dir.path().join("ca.crt")).unwrap();
        roots.add(ca).unwrap();
        let provider = provider();
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let mut stream = None;
        for _ in 0..50 {
            if let Ok(s) = tokio::net::TcpStream::connect(addr).await {
                stream = Some(s);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut tls_stream = connector.connect(name, stream.unwrap()).await.expect("handshake with our CA");
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tls_stream.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut buf = Vec::new();
        tls_stream.read_to_end(&mut buf).await.ok();
        let text = String::from_utf8_lossy(&buf);
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert!(text.ends_with("ok"));
        tx.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}
