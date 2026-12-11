//! TLS for the pull client: the platform trust store, or a pinned certificate fingerprint for
//! `astrod`'s self-signed certificate.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::Digest;

use crate::{Result, SyncError, hex};

/// SHA-256 fingerprint of a DER certificate as upper-case hex pairs separated by colons
/// (`AB:CD:…`), the form browsers show. [`parse_fingerprint`] accepts it back.
/// Marker in the TLS error when the server's certificate is not the pinned one.
pub(crate) const PIN_MISMATCH: &str = "certificate fingerprint mismatch";

fn cert_fingerprint_of(digest: &[u8; 32]) -> String {
    hex(digest)
        .as_bytes()
        .chunks(2)
        .map(|p| String::from_utf8_lossy(p).to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

pub fn cert_fingerprint(der: &[u8]) -> String {
    hex(&sha2::Sha256::digest(der))
        .as_bytes()
        .chunks(2)
        .map(|p| String::from_utf8_lossy(p).to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

/// Parse a SHA-256 fingerprint: 64 hex digits, optionally separated by `:` or spaces and
/// optionally prefixed by `sha256:` / `SHA256:`.
pub fn parse_fingerprint(s: &str) -> Result<[u8; 32]> {
    let t = s.trim();
    let t = t.strip_prefix("sha256:").or_else(|| t.strip_prefix("SHA256:")).unwrap_or(t);
    let digits: String = t.chars().filter(|c| *c != ':' && !c.is_whitespace()).collect();
    let bad = || SyncError::Invalid(format!("{s:?} is not a SHA-256 fingerprint (64 hex digits)"));
    if digits.len() != 64 || !digits.is_ascii() {
        return Err(bad());
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
    }
    Ok(out)
}

/// Accepts exactly one server certificate, identified by its SHA-256 fingerprint. Host names
/// and validity dates are not checked (self-signed certificates for LAN addresses), but the
/// handshake signatures are, so the peer must hold the certificate's private key.
#[derive(Debug)]
struct PinnedVerifier {
    fingerprint: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let got: [u8; 32] = sha2::Sha256::digest(end_entity.as_ref()).into();
        if got == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            // A readable reason survives reqwest's error chain; see `client::http_err`.
            Err(rustls::Error::General(format!(
                "{PIN_MISMATCH}: expected {}, the server presented {}",
                cert_fingerprint_of(&self.fingerprint),
                cert_fingerprint(end_entity.as_ref())
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// The ring crypto provider, as used by `astrod`'s HTTPS listener (no C toolchain extras
/// needed, unlike aws-lc-rs). Its lack of post-quantum key exchange is acceptable on a LAN.
#[allow(deprecated)]
fn ring_provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Client TLS configuration (ring crypto): pinned to `pin` when given, else the platform
/// verifier (operating-system trust store).
pub(crate) fn client_config(pin: Option<&str>) -> Result<ClientConfig> {
    let provider = Arc::new(ring_provider());
    let tls_err = |e: rustls::Error| SyncError::Http(format!("TLS setup: {e}"));
    let builder =
        ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().map_err(tls_err)?;
    let verifier: Arc<dyn ServerCertVerifier> = match pin {
        Some(pin) => Arc::new(PinnedVerifier { fingerprint: parse_fingerprint(pin)?, provider }),
        None => Arc::new(rustls_platform_verifier::Verifier::new(provider).map_err(tls_err)?),
    };
    Ok(builder.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_round_trip() {
        let fp = cert_fingerprint(b"not really a certificate");
        assert_eq!(fp.len(), 32 * 3 - 1);
        let bytes = parse_fingerprint(&fp).unwrap();
        assert_eq!(bytes, <[u8; 32]>::from(sha2::Sha256::digest(b"not really a certificate")));
        assert_eq!(parse_fingerprint(&format!("sha256:{}", fp.replace(':', "").to_lowercase())).unwrap(), bytes);
        assert!(parse_fingerprint("abc").is_err());
        assert!(parse_fingerprint(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn pinned_verifier_accepts_only_its_certificate() {
        let provider = Arc::new(ring_provider());
        let cert = CertificateDer::from(b"cert-bytes".to_vec());
        let other = CertificateDer::from(b"other-bytes".to_vec());
        let v = PinnedVerifier { fingerprint: parse_fingerprint(&cert_fingerprint(&cert)).unwrap(), provider };
        let name = ServerName::try_from("192.168.1.20").unwrap();
        assert!(v.verify_server_cert(&cert, &[], &name, &[], UnixTime::now()).is_ok());
        let err = v.verify_server_cert(&other, &[], &name, &[], UnixTime::now()).unwrap_err().to_string();
        assert!(err.contains(PIN_MISMATCH), "{err}");
        assert!(err.contains(&cert_fingerprint(&cert)) && err.contains(&cert_fingerprint(&other)), "{err}");
        assert!(!v.supported_verify_schemes().is_empty());
    }

    #[test]
    fn configs_build() {
        client_config(None).unwrap();
        client_config(Some(&cert_fingerprint(b"x"))).unwrap();
        assert!(client_config(Some("nope")).is_err());
    }
}
