//! A server behind a private CA (D193, D194): untrusted until the CA is given, then trusted by
//! plain requests and websockets alike.

use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use metor_ci_client::tls::{self, Probe};
use metor_ci_client::{Client, Error};
use metor_ci_types::api::JobFilter;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::Message;
use url::Url;

/// A CA and a `localhost` certificate it signed.
struct Pki {
    ca: CertificateDer<'static>,
    leaf: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

fn pki() -> Pki {
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.distinguished_name
        .push(DnType::CommonName, "metor-ci test CA");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf.distinguished_name.push(DnType::CommonName, "localhost");
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    let key = KeyPair::generate().unwrap();
    let leaf = leaf.signed_by(&key, &ca).unwrap();
    Pki {
        ca: ca.as_ref().der().clone(),
        leaf: leaf.der().clone(),
        key: PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    }
}

/// Serves TLS on a local port, presenting the leaf and its CA, and hands each connection to
/// `serve`. Returns the `https://localhost:port` URL.
async fn listen<F, Fut>(pki: &Pki, serve: F) -> Url
where
    F: Fn(tokio_rustls::server::TlsStream<tokio::net::TcpStream>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![pki.leaf.clone(), pki.ca.clone()], pki.key.clone_key())
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            if let Ok(tls) = acceptor.accept(tcp).await {
                tokio::spawn(serve(tls));
            }
        }
    });
    Url::parse(&format!("https://localhost:{port}")).unwrap()
}

/// Answers any request with an empty provider list.
async fn http(mut tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>) {
    let mut buf = vec![0; 4096];
    let mut read = 0;
    while !buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
        match tls.read(&mut buf[read..]).await {
            Ok(0) | Err(_) => return,
            Ok(n) => read += n,
        }
    }
    let body = r#"{"sign_in":false,"providers":[]}"#;
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = tls.write_all(reply.as_bytes()).await;
    let _ = tls.shutdown().await;
}

/// Accepts a watch and asks for a resync, a frame the client surfaces as an error.
async fn watch(tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(tls).await else {
        return;
    };
    let _ = ws
        .send(Message::text(r#"{"type":"resync_required","oldest_seq":5}"#))
        .await;
    while ws.next().await.is_some() {}
}

#[tokio::test]
async fn a_private_ca_is_untrusted_until_given() {
    let pki = pki();
    let url = listen(&pki, http).await;

    let probe = tls::probe(&url, &[]).await.unwrap();
    assert!(matches!(probe, Probe::Untrusted { .. }), "{probe:?}");
    assert_eq!(probe.offer(), Some(&pki.ca), "the top of the chain is offered");
    let plain = Client::builder(url.as_str()).build().unwrap();
    let err = plain.auth_providers().await.unwrap_err();
    assert!(matches!(err, Error::UntrustedCert(_)), "{err:?}");

    let pem = tls::to_pem(&pki.ca);
    let ca = tls::parse_pem(&pem).unwrap();
    assert_eq!(
        tls::probe(&url, &ca).await.unwrap(),
        Probe::Trusted,
        "trusted once the CA is given"
    );
    let trusting = Client::builder(url.as_str()).ca_certs(ca).build().unwrap();
    let offer = trusting.auth_providers().await.unwrap();
    assert!(!offer.sign_in);
}

#[tokio::test]
async fn watches_trust_the_same_ca() {
    let pki = pki();
    let url = listen(&pki, watch).await;
    let filter = JobFilter::default();

    let plain = Client::builder(url.as_str()).build().unwrap();
    let first = plain.jobs().watch(filter.clone(), Some(1)).next().await;
    assert!(
        matches!(first, Some(Err(Error::UntrustedCert(_)))),
        "{first:?}"
    );

    let trusting = Client::builder(url.as_str())
        .ca_certs([pki.ca.clone()])
        .build()
        .unwrap();
    let first = trusting.jobs().watch(filter, Some(1)).next().await;
    assert!(
        matches!(first, Some(Err(Error::ResyncRequired { .. }))),
        "the watch connected and read a frame: {first:?}"
    );
}
