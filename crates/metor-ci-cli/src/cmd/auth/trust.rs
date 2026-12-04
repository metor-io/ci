//! Trust on first use (D193, D200): before `auth login` or `auth save-token` talks to a
//! server, check its certificate, and when it doesn't verify, show the CA it presents and offer
//! to trust it for the context.

use metor_ci_client::tls::{self, Certificate, Probe};
use x509_cert::der::Decode;

use crate::config::{ContextConfig, read_ca};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::style::{ACCENT, DIM, WARN};

/// Makes sure `context`'s server can be reached over TLS, trusting the presented CA when the
/// user accepts it or `trust_ca` names its fingerprint. Updates `context`'s CA and returns the
/// CAs to connect with.
pub async fn ensure(
    ctx: &Ctx,
    context: &mut ContextConfig,
    trust_ca: Option<&str>,
) -> Result<Vec<Certificate>> {
    let p = &ctx.p;
    // A CA given for this run becomes the context's.
    if let Some(path) = &ctx.global.ca_cert {
        read_ca(path)?;
        context.ca_cert = Some(path.clone());
        context.ca_cert_pem = None;
        context.ca_fingerprint = None;
    }
    let trusted = context.ca_certs()?;
    let probe = tls::probe(&context.api_url, &trusted).await?;
    let Probe::Untrusted { reason, .. } = &probe else {
        return Ok(trusted);
    };
    let Some(offer) = probe.offer().cloned() else {
        return Err(metor_ci_client::Error::UntrustedCert(reason.clone()).into());
    };
    let fingerprint = tls::fingerprint(&offer);
    let host = context
        .api_url
        .host_str()
        .unwrap_or("the server")
        .to_owned();
    eprintln!(
        "{} {} presents a certificate this machine doesn't trust ({reason})",
        p.paint_err(WARN, "!"),
        context.api_url
    );
    for (label, text) in describe(&offer) {
        eprintln!("  {}  {text}", p.paint_err(DIM, format!("{label:<8}")));
    }
    eprintln!("  {}  {fingerprint}", p.paint_err(DIM, format!("{:<8}", "sha256")));
    if let Some(saved) = &context.ca_fingerprint {
        p.warn(format!(
            "this context trusted a different CA before ({saved}); make sure the server's CA \
             really changed"
        ));
    }
    let accepted = match trust_ca {
        Some(given) if tls::fingerprint_matches(given, &fingerprint) => true,
        Some(given) => {
            return Err(CliError::CertNotTrusted(format!(
                "the CA's fingerprint is {fingerprint}, not {given}"
            )));
        }
        None if ctx.interactive() => {
            cliclack::confirm(format!("Trust this CA for {host}?"))
                .initial_value(false)
                .interact()?
        }
        None => {
            return Err(CliError::CertNotTrusted(format!(
                "{} isn't trusted; pass --trust-ca {fingerprint} to trust its CA",
                context.api_url
            )));
        }
    };
    if !accepted {
        return Err(CliError::CertNotTrusted(format!(
            "didn't trust the CA of {}",
            context.api_url
        )));
    }
    // Trusting the CA can still leave the certificate failing, such as for another hostname.
    let trusted = vec![offer.clone()];
    if let Probe::Untrusted { reason, .. } = tls::probe(&context.api_url, &trusted).await? {
        return Err(metor_ci_client::Error::UntrustedCert(reason).into());
    }
    context.trust(&offer);
    eprintln!(
        "{} trusting {fingerprint} for {host}",
        p.paint_err(ACCENT, "→")
    );
    Ok(trusted)
}

/// A certificate's subject, issuer when different, and validity, for the prompt.
fn describe(cert: &Certificate) -> Vec<(&'static str, String)> {
    let Ok(cert) = x509_cert::Certificate::from_der(cert.as_ref()) else {
        return vec![("subject", "(unreadable certificate)".into())];
    };
    let tbs = &cert.tbs_certificate;
    let mut lines = vec![("subject", tbs.subject.to_string())];
    if tbs.issuer != tbs.subject {
        lines.push(("issuer", tbs.issuer.to_string()));
    }
    lines.push((
        "valid",
        format!(
            "{} to {}",
            tbs.validity.not_before, tbs.validity.not_after
        ),
    ));
    lines
}
