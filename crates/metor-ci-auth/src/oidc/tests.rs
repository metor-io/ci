use std::time::Duration;

use metor_ci_types::id_token::{RootTrigger, RunnerScope};
use metor_ci_types::{Code, Coded, JobId, ProjectId, RunnerId};

use super::*;

fn claims(iat: i64) -> IdTokenClaims {
    let mut c = IdTokenClaims {
        iss: "https://ci.example.com".into(),
        sub: String::new(),
        aud: "sts.amazonaws.com".into(),
        iat,
        nbf: iat,
        exp: iat + 300,
        jti: "019aeb2c-0000-7000-8000-000000000000".into(),
        project: "ci".into(),
        project_id: ProjectId(12),
        job_id: JobId(4411),
        job_name: "deploy".into(),
        parent_job_id: None,
        root_job_id: JobId(4411),
        trigger: RootTrigger::Manual,
        trigger_name: None,
        trigger_id: None,
        created_by: None,
        run: None,
        runner_name: "k8s-a".into(),
        runner_id: RunnerId(3),
        runner_scope: RunnerScope::Global,
    };
    c.sub = c.default_subject();
    c
}

fn at(secs: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs as u64)
}

const IAT: i64 = 1_765_000_000;

/// RFC 7638 §3.1's example key and thumbprint.
#[test]
fn thumbprint_matches_rfc_7638() {
    let n = "0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc_BJECPebWKRXjBZCiFV4n3oknjhMstn64tZ_2W-5JsGY4Hc5n9yBXArwl93lqt7_RN5w6Cf0h4QyQ5v-65YGjQR0_FDW2QvzqY368QQMicAtaSqzs8KJZgnYb9c7d0zgdAZHzu6qMQvRL5hajrn1n91CbOpbISD08qNLyrdkt-bFTWhAI4vMQFh6WeZu0fM4lFd2NcRwr3XPksINHaQ-G_xBniIqbw0Ls1jF44-csFCur-kEgU8awapJzKnqDKgw";
    assert_eq!(
        thumbprint(n, "AQAB"),
        "NzbLsXh8uDCcd-6MNwXF4W_7noWXFZAfHkxZsRGC9Xs"
    );
}

#[test]
fn sign_and_verify() {
    let key = OidcKey::generate().unwrap();
    let jwk = key.jwk();
    assert_eq!(
        (jwk.kty.as_str(), jwk.alg.as_str(), jwk.use_.as_str()),
        ("RSA", "RS256", "sig")
    );
    assert_eq!(jwk.e, "AQAB");
    let keys = OidcKeys {
        current: key,
        previous: vec![],
    };
    let token = keys.current.sign(&claims(IAT)).unwrap();
    let (header, _) = decode_id_token(&token).unwrap();
    assert_eq!(header.kid, keys.current.kid());
    assert_eq!(header.typ.as_deref(), Some("JWT"));
    let got = verify_id_token(&keys.jwks(), &token, at(IAT + 10)).unwrap();
    assert_eq!(got, claims(IAT));

    // Within the leeway, then expired; and not yet valid.
    assert!(verify_id_token(&keys.jwks(), &token, at(IAT + 300 + 60)).is_ok());
    assert!(matches!(
        verify_id_token(&keys.jwks(), &token, at(IAT + 300 + 61)),
        Err(AuthError::TokenExpired)
    ));
    assert!(verify_id_token(&keys.jwks(), &token, at(IAT - 61)).is_err());

    // A changed payload breaks the signature.
    let mut parts: Vec<&str> = token.split('.').collect();
    let mut forged = claims(IAT);
    forged.project = "other".into();
    let forged_part = b64_json(&forged).unwrap();
    parts[1] = &forged_part;
    let err = verify_id_token(&keys.jwks(), &parts.join("."), at(IAT)).unwrap_err();
    assert_eq!(err.code(), Code::Unauthenticated);
}

#[test]
fn rotation_keeps_previous_keys_verifying() {
    let old = OidcKey::generate().unwrap();
    let token = old.sign(&claims(IAT)).unwrap();
    let keys = OidcKeys {
        current: OidcKey::generate().unwrap(),
        previous: vec![old],
    };
    let jwks = keys.jwks();
    assert_eq!(jwks.keys.len(), 2);
    assert_eq!(jwks.keys[0].kid, keys.current.kid());
    assert!(verify_id_token(&jwks, &token, at(IAT)).is_ok());
    // Without the old key, its tokens fail.
    let current_only = OidcKeys {
        current: keys.current,
        previous: vec![],
    };
    assert!(verify_id_token(&current_only.jwks(), &token, at(IAT)).is_err());
}

#[test]
fn pem_round_trip_and_key_files() {
    let key = OidcKey::generate().unwrap();
    let pem = key.to_pem().unwrap();
    assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----\n"));
    assert_eq!(OidcKey::from_pem(&pem).unwrap().kid(), key.kid());

    let dir = std::env::temp_dir().join(format!("metor-ci-oidc-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = crate::write_oidc(&key, &dir, false).unwrap();
    assert!(matches!(
        crate::write_oidc(&key, &dir, false),
        Err(AuthError::KeyExists(_))
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(OidcKey::load(&path).unwrap().kid(), key.kid());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rejects_non_rsa_keys() {
    let ed = biscuit_auth::KeyPair::new().to_private_key_pem().unwrap();
    let err = OidcKey::from_pem(&ed).unwrap_err();
    assert_eq!(err.code(), Code::OidcKeyInvalid);
    assert_eq!(
        OidcKey::from_pem("nonsense").unwrap_err().code(),
        Code::OidcKeyInvalid
    );
}

#[test]
fn decode_rejects_garbage() {
    assert_eq!(
        decode_id_token("a.b").unwrap_err().code(),
        Code::TokenMalformed
    );
    assert_eq!(
        decode_id_token("!!.!!.!!").unwrap_err().code(),
        Code::TokenMalformed
    );
}
