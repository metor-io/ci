//! TLS for native clients (D194): plain requests and websockets verify the server the same way,
//! against the platform's trust store plus any CAs the caller trusts (D193).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{Error, Result};

/// How long [`probe`] waits for the connection and handshake.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// A DER certificate, owned.
pub type Certificate = CertificateDer<'static>;

/// Parses every certificate in `pem`. Fails when there are none or one is malformed.
pub fn parse_pem(pem: &str) -> Result<Vec<Certificate>> {
    let certs = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| Error::BadCa(e.to_string()))?;
    if certs.is_empty() {
        return Err(Error::BadCa("no PEM certificate found".into()));
    }
    Ok(certs)
}

/// `cert` as a PEM block.
pub fn to_pem(cert: &Certificate) -> String {
    let body = base64::engine::general_purpose::STANDARD.encode(cert.as_ref());
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in body.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

/// `cert`'s SHA-256 fingerprint as `sha256:` and lowercase hex.
pub fn fingerprint(cert: &Certificate) -> String {
    let digest = Sha256::digest(cert.as_ref());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// Whether `given` names the fingerprint `expected` (as [`fingerprint`] writes it), ignoring
/// case, colons and a missing `sha256:` prefix.
pub fn fingerprint_matches(given: &str, expected: &str) -> bool {
    let normal = |s: &str| {
        s.trim()
            .trim_start_matches("sha256:")
            .chars()
            .filter(|c| *c != ':')
            .collect::<String>()
            .to_ascii_lowercase()
    };
    normal(given) == normal(expected)
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The platform verifier, trusting `extra` too.
fn verifier(extra: &[Certificate]) -> Result<rustls_platform_verifier::Verifier> {
    rustls_platform_verifier::Verifier::new_with_extra_roots(extra.iter().cloned(), provider())
        .map_err(|e| Error::BadCa(e.to_string()))
}

/// A rustls config with `verifier`, for the websocket and the probe.
fn config(verifier: Arc<dyn ServerCertVerifier>) -> Result<Arc<ClientConfig>> {
    let config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::BadCa(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// The websocket's TLS config: the platform's roots and `extra`.
pub(crate) fn ws_config(extra: &[Certificate]) -> Result<Arc<ClientConfig>> {
    config(Arc::new(verifier(extra)?))
}

/// What [`probe`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// The URL isn't HTTPS, or its certificate verified.
    Trusted,
    /// The certificate didn't verify.
    Untrusted {
        /// The chain the server presented, its own certificate first.
        chain: Vec<Certificate>,
        /// Why verification failed.
        reason: String,
    },
}

impl Probe {
    /// The certificate to offer for trust: the top of the presented chain, which is the CA when
    /// the server sends one and the certificate itself when it is self-signed.
    pub fn offer(&self) -> Option<&Certificate> {
        match self {
            Self::Trusted => None,
            Self::Untrusted { chain, .. } => chain.last(),
        }
    }
}

/// Connects to `url`'s host and completes a TLS handshake without sending a request, trusting
/// the platform's roots and `extra`, and reports whether the certificate verified.
pub async fn probe(url: &Url, extra: &[Certificate]) -> Result<Probe> {
    crate::install_crypto_provider();
    if url.scheme() != "https" {
        return Ok(Probe::Trusted);
    }
    let host = url.host_str().ok_or(Error::Url(url::ParseError::EmptyHost))?;
    let port = url.port_or_known_default().unwrap_or(443);
    let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
        .map_err(|_| Error::Url(url::ParseError::InvalidDomainCharacter))?;
    let recording = Arc::new(Recording {
        inner: Arc::new(verifier(extra)?),
        seen: Mutex::new(Vec::new()),
    });
    let connector = tokio_rustls::TlsConnector::from(config(recording.clone())?);
    let handshake = async {
        let tcp = tokio::net::TcpStream::connect((host, port)).await?;
        connector.connect(name, tcp).await
    };
    let outcome = tokio::time::timeout(PROBE_TIMEOUT, handshake)
        .await
        .map_err(|_| Error::Unreachable(std::io::ErrorKind::TimedOut.into()))?;
    match outcome {
        Ok(_) => Ok(Probe::Trusted),
        Err(e) => match cert_error(&e) {
            Some(reason) => Ok(Probe::Untrusted {
                chain: recording.seen.lock().expect("not poisoned").clone(),
                reason,
            }),
            None => Err(Error::Unreachable(e)),
        },
    }
}

/// Why a certificate failed verification, when `error` or one of its sources is that failure.
pub(crate) fn cert_error(error: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut at = Some(error);
    while let Some(e) = at {
        if let Some(rustls::Error::InvalidCertificate(c)) = e.downcast_ref::<rustls::Error>() {
            // The platform verifier's own reasons come wrapped in `Other`, whose `Display` is
            // its `Debug`.
            return Some(match c {
                rustls::CertificateError::Other(other) => other.to_string(),
                c => c.to_string(),
            });
        }
        // An io::Error's `source` skips the error it wraps, so look at that first.
        if let Some(inner) = e
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
            && let Some(reason) = cert_error(inner)
        {
            return Some(reason);
        }
        at = e.source();
    }
    None
}

/// A verifier that remembers the chain it was shown, then defers to the platform's.
#[derive(Debug)]
struct Recording {
    inner: Arc<dyn ServerCertVerifier>,
    seen: Mutex<Vec<Certificate>>,
}

impl ServerCertVerifier for Recording {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        *self.seen.lock().expect("not poisoned") = std::iter::once(end_entity)
            .chain(intermediates)
            .map(|c| c.clone().into_owned())
            .collect();
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_match_loosely() {
        let f = "sha256:4f2a91";
        assert!(fingerprint_matches("4F:2A:91", f));
        assert!(fingerprint_matches("sha256:4f2a91", f));
        assert!(!fingerprint_matches("4f2a90", f));
    }

    #[test]
    fn pem_round_trips() {
        let cert: Certificate = CertificateDer::from(vec![1u8; 100]);
        let pem = to_pem(&cert);
        assert_eq!(parse_pem(&pem).unwrap(), [cert]);
        assert!(matches!(parse_pem("nothing"), Err(Error::BadCa(_))));
    }
}
