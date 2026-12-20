use std::time::{Duration, SystemTime, UNIX_EPOCH};

use metor_ci_types::{Code, Coded};

use super::*;

const T0: Duration = Duration::from_secs(1_800_000_000);

fn now() -> SystemTime {
    UNIX_EPOCH + T0
}

fn spec(role: Role, name: Option<&str>) -> MintSpec {
    MintSpec {
        role,
        runner_name: name.map(str::to_owned),
        ttl: None,
    }
}

fn req(op: Operation, resource: ResourceKind) -> RequestFacts {
    RequestFacts {
        op,
        resource,
        object_id: None,
        object_name: None,
        object_parent: None,
        request_parent: None,
        job_scope: None,
        now: now(),
    }
}

fn code<T: std::fmt::Debug>(r: Result<T, AuthError>) -> Code {
    r.expect_err("expected an error").code()
}

#[test]
fn mint_verify_roundtrip_each_role() {
    let root = KeyPair::new();
    for role in Role::ALL {
        let name = (role == Role::Runner).then_some("gpu-box-1");
        let tok = spec(role, name).mint(&root, now()).unwrap();
        let v = VerifiedToken::verify(&tok, &TrustedKeys::root(root.public())).unwrap();
        assert_eq!(
            (v.role, v.runner_name.as_deref(), v.job_scope_hint),
            (Some(role), name, None)
        );
        let info = TokenInfo::inspect(&tok).unwrap();
        assert_eq!((info.role, info.runner_name.as_deref()), (Some(role), name));
        assert_eq!(
            (info.job_scope, info.expires_at, info.blocks),
            (None, None, 1)
        );
        assert_eq!(
            TokenInfo::inspect_verified(&tok, &root.public()).unwrap(),
            info
        );
    }
}

#[test]
fn mint_runner_requires_name() {
    let root = KeyPair::new();
    let bad = [
        spec(Role::Runner, None),
        spec(Role::Runner, Some("Bad Name")),
        spec(Role::Runner, Some("123")),
        spec(Role::Admin, Some("box")),
        spec(Role::User, Some("box")),
    ];
    for s in bad {
        assert_eq!(code(s.mint(&root, now())), Code::MintInvalid, "{s:?}");
    }
}

#[test]
fn ttl_enforced_absent_by_default() {
    let root = KeyPair::new();
    let read = |tok: &str, at: SystemTime| {
        let v = VerifiedToken::verify(tok, &TrustedKeys::root(root.public())).unwrap();
        v.authorize(&RequestFacts {
            now: at,
            ..req(Operation::Read, ResourceKind::Job)
        })
    };
    let ttl = MintSpec {
        ttl: Some(Duration::from_secs(3600)),
        ..spec(Role::User, None)
    };
    let tok = ttl.mint(&root, now()).unwrap();
    assert_eq!(
        TokenInfo::inspect(&tok).unwrap().expires_at,
        Some(now() + Duration::from_secs(3600))
    );
    read(&tok, now() + Duration::from_secs(3599)).unwrap();
    assert_eq!(
        code(read(&tok, now() + Duration::from_secs(3601))),
        Code::TokenExpired
    );

    let verified = VerifiedToken::verify(&tok, &TrustedKeys::root(root.public())).unwrap();
    assert_eq!(verified.expires_at, Some(now() + Duration::from_secs(3600)));

    let forever = spec(Role::User, None).mint(&root, now()).unwrap();
    read(&forever, now() + Duration::from_secs(100 * 365 * 86_400)).unwrap();
    let verified = VerifiedToken::verify(&forever, &TrustedKeys::root(root.public())).unwrap();
    assert_eq!(verified.expires_at, None);
}

/// Browsers send tokens as a `Sec-WebSocket-Protocol` entry `bearer.<token>`, which must be
/// an HTTP token. biscuit's base64 is URL-safe but padded, so the entry drops the `=` padding.
#[test]
fn tokens_are_url_safe_base64() {
    let root = KeyPair::new();
    let tok = spec(Role::Runner, Some("a")).mint(&root, now()).unwrap();
    let job = attenuate_for_job(&tok, 42, now()).unwrap();
    for t in [tok, job] {
        let unpadded = t.trim_end_matches('=');
        assert!(t.len() - unpadded.len() <= 2, "{t}");
        assert!(
            unpadded
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{t}"
        );
    }
}

#[test]
fn attenuate_needs_no_root_key() {
    let root = KeyPair::new();
    let tok = spec(Role::Runner, Some("a")).mint(&root, now()).unwrap();
    // Only the token is passed; the root key is not involved.
    let job = attenuate_for_job(&tok, 42, now()).unwrap();
    let v = VerifiedToken::verify(&job, &TrustedKeys::root(root.public())).unwrap();
    assert_eq!(
        (v.role, v.runner_name.as_deref(), v.job_scope_hint),
        (Some(Role::Runner), Some("a"), Some(42))
    );
    assert_eq!(
        code(attenuate_for_job("garbage", 42, now())),
        Code::TokenMalformed
    );
}

#[test]
fn attenuate_adds_24h_ttl_and_context() {
    let root = KeyPair::new();
    let tok = spec(Role::Runner, Some("a")).mint(&root, now()).unwrap();
    let job = attenuate_for_job(&tok, 42, now()).unwrap();
    let info = TokenInfo::inspect(&job).unwrap();
    assert_eq!((info.job_scope, info.blocks), (Some(42), 2));
    assert_eq!(info.expires_at, Some(now() + JOB_TOKEN_TTL));

    let v = VerifiedToken::verify(&job, &TrustedKeys::root(root.public())).unwrap();
    let read_at = |at| {
        v.authorize(&RequestFacts {
            job_scope: Some(42),
            now: at,
            ..req(Operation::Read, ResourceKind::Job)
        })
    };
    read_at(now() + JOB_TOKEN_TTL - Duration::from_secs(1)).unwrap();
    assert_eq!(
        code(read_at(now() + JOB_TOKEN_TTL + Duration::from_secs(1))),
        Code::TokenExpired
    );

    // Contexts naming two different jobs are rejected; the same job twice is fine.
    let twice = attenuate_for_job(&job, 42, now()).unwrap();
    assert_eq!(
        VerifiedToken::verify(&twice, &TrustedKeys::root(root.public()))
            .unwrap()
            .job_scope_hint,
        Some(42)
    );
    let other = attenuate_for_job(&job, 43, now()).unwrap();
    assert_eq!(
        code(VerifiedToken::verify(
            &other,
            &TrustedKeys::root(root.public())
        )),
        Code::TokenScopeInvalid
    );
}

#[test]
fn verify_rejects_other_root() {
    let (root, other) = (KeyPair::new(), KeyPair::new());
    let tok = spec(Role::Admin, None).mint(&root, now()).unwrap();
    assert_eq!(
        code(VerifiedToken::verify(
            &tok,
            &TrustedKeys::root(other.public())
        )),
        Code::Unauthenticated
    );
    assert_eq!(
        code(TokenInfo::inspect_verified(&tok, &other.public())),
        Code::Unauthenticated
    );
    assert_eq!(
        code(VerifiedToken::verify(
            "garbage",
            &TrustedKeys::root(root.public())
        )),
        Code::Unauthenticated
    );
    assert_eq!(code(TokenInfo::inspect("garbage")), Code::TokenMalformed);
}

#[test]
fn key_files_roundtrip() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!(
        "metor-ci-auth-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let kp = KeyPair::new();
    let (key, public) = write_root(&kp, &dir, false).unwrap();
    assert_eq!(
        std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        std::fs::read_to_string(&key)
            .unwrap()
            .starts_with("-----BEGIN PRIVATE KEY-----")
    );
    assert_eq!(load_private_key(&key).unwrap(), kp.private());
    assert_eq!(load_public_key(&public).unwrap(), kp.public());
    assert_eq!(load_public_key(&key).unwrap(), kp.public());

    assert_eq!(
        code(write_root(&KeyPair::new(), &dir, false)),
        Code::KeyExists
    );
    let kp2 = KeyPair::new();
    write_root(&kp2, &dir, true).unwrap();
    assert_eq!(load_public_key(&public).unwrap(), kp2.public());

    // Hex is accepted too, bare or prefixed.
    let hex = dir.join("hex.key");
    std::fs::write(&hex, kp.private().to_bytes_hex()).unwrap();
    assert_eq!(load_private_key(&hex).unwrap(), kp.private());
    std::fs::write(&hex, kp.private().to_prefixed_string()).unwrap();
    assert_eq!(load_public_key(&hex).unwrap(), kp.public());
    std::fs::write(&hex, format!("{}\n", kp.public().to_bytes_hex())).unwrap();
    assert_eq!(load_public_key(&hex).unwrap(), kp.public());
    std::fs::write(&hex, "nope").unwrap();
    assert_eq!(code(load_private_key(&hex)), Code::KeyFileInvalid);
    assert_eq!(
        code(load_public_key(dir.join("missing"))),
        Code::KeyFileInvalid
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn error_codes_registered() {
    let errs = [
        AuthError::Unauthenticated(String::new()),
        AuthError::TokenExpired,
        AuthError::TokenScopeInvalid(String::new()),
        AuthError::Forbidden {
            detail: String::new(),
        },
        AuthError::TokenMalformed(String::new()),
        AuthError::KeyFileInvalid {
            path: "x".into(),
            reason: String::new(),
        },
        AuthError::MintInvalid(String::new()),
        AuthError::KeyExists("x".into()),
    ];
    let session_errs = [
        (AuthError::DelegationInvalid(String::new()), 2011),
        (AuthError::GrantExceedsDelegation(String::new()), 2012),
    ];
    for (e, n) in errs
        .iter()
        .zip(2001u16..)
        .chain(session_errs.iter().map(|(e, n)| (e, *n)))
    {
        assert_eq!(e.code().number(), n);
        assert_ne!(e.code(), Code::Unknown);
        let d = miette::Diagnostic::code(e).unwrap().to_string();
        assert_eq!(d, format!("MCI-{n}"));
    }
}

#[test]
fn verified_token_is_send_sync() {
    fn assert<T: Send + Sync>() {}
    assert::<VerifiedToken>();
}

/// Verifies every allow/deny policy rule plus the job-token block checks.
#[test]
fn policy_matrix() {
    use Operation::*;
    use metor_ci_types::ObjectType::{Artifact, Job, Queue, Runner, Webhook};
    let root = KeyPair::new();
    let pk = TrustedKeys::root(root.public());
    let tok = |role, name| {
        VerifiedToken::verify(&spec(role, name).mint(&root, now()).unwrap(), &pk).unwrap()
    };
    let admin = tok(Role::Admin, None);
    let user = tok(Role::User, None);
    let runner = tok(Role::Runner, Some("a"));
    let runner_b64 = spec(Role::Runner, Some("a")).mint(&root, now()).unwrap();
    let job =
        VerifiedToken::verify(&attenuate_for_job(&runner_b64, 42, now()).unwrap(), &pk).unwrap();

    let reads = [Read, Watch, LogsRead];
    let check = |t: &VerifiedToken, f: RequestFacts, want: Option<Code>| {
        let f = RequestFacts {
            job_scope: t.job_scope_hint,
            ..f
        };
        let got = t.authorize(&f).err().map(|e| e.code());
        assert_eq!(got, want, "{:?}/{:?} {f:?}", t.role, t.job_scope_hint);
    };
    let ok = None;
    let deny = Some(Code::Forbidden);
    let named = |op, n: &str| RequestFacts {
        object_name: Some(n.into()),
        ..req(op, Runner)
    };
    let child = |p| RequestFacts {
        request_parent: p,
        ..req(Create, Job)
    };
    let upd = |id, parent| RequestFacts {
        object_id: Some(id),
        object_parent: parent,
        ..req(Update, Job)
    };

    // admin: everything, including the only delete grant.
    for op in Operation::ALL {
        check(&admin, req(op, Job), ok);
        check(&admin, named(op, "x"), ok);
    }
    // user: read everything, create/update jobs.
    for op in reads {
        check(&user, req(op, Job), ok);
        check(&user, named(op, "x"), ok);
    }
    check(&user, req(Create, Job), ok);
    check(&user, upd(1, None), ok);
    for op in [Delete, LogsAppend] {
        check(&user, req(op, Job), deny);
    }
    for op in [Create, Update, Delete, LogsAppend] {
        check(&user, named(op, "x"), deny);
    }
    // runner: read, update jobs, append logs, create/update only its own runner record.
    for op in reads {
        check(&runner, req(op, Job), ok);
        check(&runner, named(op, "b"), ok);
    }
    check(&runner, upd(1, None), ok);
    check(&runner, req(LogsAppend, Job), ok);
    check(&runner, req(Create, Job), deny);
    check(&runner, req(Delete, Job), deny);
    for op in [Create, Update] {
        check(&runner, named(op, "a"), ok);
        check(&runner, named(op, "b"), deny);
        check(&runner, req(op, Runner), deny);
    }
    check(&runner, named(Delete, "a"), deny);
    check(&runner, named(LogsAppend, "a"), deny);
    // job token (runner a, job 42): read anything, create children, update self or children.
    for op in reads {
        check(&job, req(op, Job), ok);
        check(&job, named(op, "b"), ok);
    }
    check(&job, child(Some(42)), ok);
    check(&job, child(Some(7)), deny);
    check(&job, child(None), deny);
    check(&job, upd(42, Some(1)), ok);
    check(&job, upd(43, Some(42)), ok);
    check(&job, upd(99, Some(7)), deny);
    check(&job, upd(100, Some(43)), deny); // grandchild
    check(
        &job,
        RequestFacts {
            object_id: Some(42),
            ..req(LogsAppend, Job)
        },
        deny,
    );
    check(
        &job,
        RequestFacts {
            object_id: Some(42),
            ..req(Delete, Job)
        },
        deny,
    );
    for op in [Create, Update] {
        check(&job, named(op, "a"), deny);
    }
    // queues: admins manage them; users and job tokens may update (the validator
    // limits them to removing entries); runners only read.
    for op in [Create, Update, Delete] {
        check(&admin, req(op, Queue), ok);
    }
    check(&user, req(Update, Queue), ok);
    check(&job, req(Update, Queue), ok);
    check(&user, req(Read, Queue), ok);
    check(&runner, req(Read, Queue), ok);
    for t in [&user, &job] {
        check(t, req(Create, Queue), deny);
        check(t, req(Delete, Queue), deny);
    }
    for op in [Create, Update, Delete] {
        check(&runner, req(op, Queue), deny);
    }
    // webhooks: admins manage them and their secrets; everyone reads (job tokens fetch
    // their delivery's payload).
    for op in [Create, Update, Delete] {
        check(&admin, req(op, Webhook), ok);
        for t in [&user, &runner, &job] {
            check(t, req(op, Webhook), deny);
        }
    }
    for t in [&user, &runner, &job] {
        check(t, req(Read, Webhook), ok);
    }
    // artifacts (plan 20): job tokens write their own job's; everyone reads; only admins
    // write any job's.
    let on_job = |op, job| RequestFacts {
        object_parent: Some(job),
        ..req(op, Artifact)
    };
    for op in [Create, Update] {
        check(&job, on_job(op, 42), ok);
        check(&job, on_job(op, 7), deny);
        check(&admin, on_job(op, 7), ok);
        for t in [&user, &runner] {
            check(t, on_job(op, 42), deny);
        }
    }
    for t in [&user, &runner, &job] {
        check(t, req(Read, Artifact), ok);
        check(t, on_job(Delete, 42), deny);
    }
    // actions (D189): users and admins run them; runner and job tokens don't.
    let action = RequestFacts {
        object_name: Some("Deploy".into()),
        ..req(Run, Artifact)
    };
    for t in [&user, &admin] {
        check(t, action.clone(), ok);
    }
    for t in [&runner, &job] {
        check(t, action.clone(), deny);
    }
    // gates (D287): the same, even for a gate of the token's own job.
    let gate = RequestFacts {
        object_name: Some("Deploy".into()),
        object_parent: Some(42),
        ..req(Answer, Job)
    };
    for t in [&user, &admin] {
        check(t, gate.clone(), ok);
    }
    for t in [&runner, &job] {
        check(t, gate.clone(), deny);
    }
    // job token without the server-established job_scope fact
    let unscoped = job.authorize(&req(Read, Job));
    assert_eq!(code(unscoped), Code::TokenScopeInvalid);
    let lying = job.authorize(&RequestFacts {
        job_scope: Some(7),
        ..req(Read, Job)
    });
    assert_eq!(code(lying), Code::TokenScopeInvalid);

    // admins can see why a request was denied
    let e = user.authorize(&req(Delete, Job)).unwrap_err();
    assert!(
        e.forbidden_detail().is_some_and(|d| d.contains("deny")),
        "{e:?}"
    );
    let e = job
        .authorize(&RequestFacts {
            job_scope: Some(42),
            ..req(LogsAppend, Job)
        })
        .unwrap_err();
    assert!(
        e.forbidden_detail()
            .is_some_and(|d| d.contains("operation(\"read\")")),
        "{e:?}"
    );
}

#[test]
fn appended_blocks_cannot_widen() {
    let root = KeyPair::new();
    let tok = spec(Role::User, None).mint(&root, now()).unwrap();
    let block = biscuit_auth::BlockBuilder::new()
        .code(r#"role("admin"); runner("x");"#)
        .unwrap();
    let widened = biscuit_auth::UnverifiedBiscuit::from_base64(&tok)
        .unwrap()
        .append(block)
        .unwrap()
        .to_base64()
        .unwrap();
    let v = VerifiedToken::verify(&widened, &TrustedKeys::root(root.public())).unwrap();
    assert_eq!((v.role, v.runner_name.as_deref()), (Some(Role::User), None));
    assert_eq!(
        code(v.authorize(&req(Operation::Delete, ResourceKind::Job))),
        Code::Forbidden
    );
}

#[test]
fn role_parses_its_datalog_value() {
    for role in Role::ALL {
        assert_eq!(role.as_str().parse::<Role>().unwrap(), role);
    }
    let e = "job".parse::<Role>().unwrap_err();
    assert_eq!(e, UnknownRole("job".into()));
    assert_eq!(e.to_string(), "unknown role \"job\"");
}

mod sessions {
    use biscuit_auth::Biscuit;
    use metor_ci_types::{Grant, GrantRole, Right};

    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 3600);

    struct Setup {
        root: KeyPair,
        session: KeyPair,
        delegation: Delegation,
        keys: TrustedKeys,
    }

    fn setup(max_role: GrantRole) -> Setup {
        let root = KeyPair::new();
        let session = KeyPair::new();
        let cert = Delegation::new(session.public(), max_role, now(), 365 * DAY)
            .unwrap()
            .issue(&root)
            .unwrap();
        let delegation = Delegation::verify(&cert, &root.public(), now()).unwrap();
        let keys = TrustedKeys {
            root: root.public(),
            session: Some(delegation.clone()),
        };
        Setup {
            root,
            session,
            delegation,
            keys,
        }
    }

    fn grant(role: Option<GrantRole>, rights: &[(Operation, ResourceKind, Option<&str>)]) -> Grant {
        Grant {
            role,
            rights: rights
                .iter()
                .map(|(op, resource, name)| Right {
                    op: *op,
                    resource: *resource,
                    name: name.map(str::to_owned),
                })
                .collect(),
        }
    }

    fn session_spec(g: Grant) -> SessionSpec {
        SessionSpec {
            session_id: 7,
            provider: "github".into(),
            subject: "583231".into(),
            grant: g,
            ttl: Duration::from_secs(12 * 3600),
        }
    }

    #[test]
    fn delegation_round_trips_and_expires() {
        let s = setup(GrantRole::User);
        assert_eq!(s.delegation.session_key, s.session.public());
        assert_eq!(s.delegation.max_role, GrantRole::User);
        assert_eq!(s.delegation.expires_at, now() + 365 * DAY);
        let cert = s.delegation.issue(&s.root).unwrap();
        assert_eq!(
            code(Delegation::verify(
                &cert,
                &s.root.public(),
                now() + 366 * DAY
            )),
            Code::DelegationInvalid
        );
        assert_eq!(
            code(Delegation::verify(&cert, &KeyPair::new().public(), now())),
            Code::DelegationInvalid
        );
        assert_eq!(
            code(s.delegation.check_key(&KeyPair::new())),
            Code::DelegationInvalid
        );
        // A certificate is not a bearer token.
        assert_eq!(
            code(VerifiedToken::verify(&cert, &s.keys)),
            Code::Unauthenticated
        );
        let info = TokenInfo::inspect(&cert).unwrap();
        assert_eq!(
            info.delegation,
            Some((s.session.public().to_string(), "user".into()))
        );
    }

    #[test]
    fn session_tokens_verify_only_under_the_session_key() {
        let s = setup(GrantRole::User);
        let g = grant(Some(GrantRole::User), &[]);
        let tok = session_spec(g)
            .mint(&s.session, &s.delegation, now())
            .unwrap();
        let v = VerifiedToken::verify(&tok, &s.keys).unwrap();
        assert_eq!(v.role, Some(Role::User));
        assert_eq!(
            v.session,
            Some(SessionClaims {
                id: 7,
                provider: "github".into(),
                subject: "583231".into(),
            })
        );
        assert_eq!(v.expires_at, Some(now() + Duration::from_secs(12 * 3600)));
        // Without a configured session key, the same token doesn't verify.
        assert_eq!(
            code(VerifiedToken::verify(
                &tok,
                &TrustedKeys::root(s.root.public())
            )),
            Code::Unauthenticated
        );
        // A root-signed token claiming the session key id fails its signature.
        let forged = Biscuit::builder()
            .root_key_id(SESSION_KEY_ID)
            .fact(biscuit_auth::builder::fact(
                "role",
                &[biscuit_auth::builder::string("admin")],
            ))
            .unwrap()
            .build(&s.root)
            .unwrap()
            .to_base64()
            .unwrap();
        assert_eq!(
            code(VerifiedToken::verify(&forged, &s.keys)),
            Code::Unauthenticated
        );
        let info = TokenInfo::inspect(&tok).unwrap();
        assert_eq!(info.session.map(|c| c.id), Some(7));
    }

    #[test]
    fn session_expiry_is_capped_by_the_delegation() {
        let root = KeyPair::new();
        let session = KeyPair::new();
        let d = Delegation::new(
            session.public(),
            GrantRole::User,
            now(),
            Duration::from_secs(60),
        )
        .unwrap();
        let tok = session_spec(grant(Some(GrantRole::User), &[]))
            .mint(&session, &d, now())
            .unwrap();
        let keys = TrustedKeys {
            root: root.public(),
            session: Some(d),
        };
        let v = VerifiedToken::verify(&tok, &keys).unwrap();
        assert_eq!(v.expires_at, Some(now() + Duration::from_secs(60)));
    }

    #[test]
    fn the_cap_is_enforced_at_mint_and_at_verify() {
        let s = setup(GrantRole::User);
        let admin = session_spec(grant(Some(GrantRole::Admin), &[]));
        assert_eq!(
            code(admin.mint(&s.session, &s.delegation, now())),
            Code::GrantExceedsDelegation
        );
        // A leaked session key minting directly still can't pass verification as admin.
        let forged = Biscuit::builder()
            .root_key_id(SESSION_KEY_ID)
            .code(r#"session(1); identity("x", "y"); role("admin");"#)
            .unwrap()
            .build(&s.session)
            .unwrap()
            .to_base64()
            .unwrap();
        assert_eq!(
            code(VerifiedToken::verify(&forged, &s.keys)),
            Code::GrantExceedsDelegation
        );
        let access = Biscuit::builder()
            .root_key_id(SESSION_KEY_ID)
            .code(r#"session(1); identity("x", "y"); right("role_binding", "update", ".*");"#)
            .unwrap()
            .build(&s.session)
            .unwrap()
            .to_base64()
            .unwrap();
        assert_eq!(
            code(VerifiedToken::verify(&access, &s.keys)),
            Code::GrantExceedsDelegation
        );
        // An admin certificate allows admin sessions.
        let s = setup(GrantRole::Admin);
        let tok = admin.mint(&s.session, &s.delegation, now()).unwrap();
        assert_eq!(
            VerifiedToken::verify(&tok, &s.keys).unwrap().role,
            Some(Role::Admin)
        );
        // Empty and invalid grants don't mint.
        assert_eq!(
            code(session_spec(Grant::default()).mint(&s.session, &s.delegation, now())),
            Code::MintInvalid
        );
        let bad = grant(
            None,
            &[(Operation::Update, ResourceKind::RoleBinding, None)],
        );
        assert_eq!(
            code(session_spec(bad).mint(&s.session, &s.delegation, now())),
            Code::MintInvalid
        );
    }

    #[test]
    fn rights_allow_matching_requests_only() {
        use Operation::*;
        use metor_ci_types::ObjectType::{Job, Queue, Runner};
        let s = setup(GrantRole::User);
        let g = grant(
            None,
            &[
                (Update, Queue, Some("bench-*")),
                (Create, Job, None),
                (Read, Runner, None),
            ],
        );
        let tok = session_spec(g)
            .mint(&s.session, &s.delegation, now())
            .unwrap();
        let v = VerifiedToken::verify(&tok, &s.keys).unwrap();
        assert_eq!(v.role, None);
        let named = |op, r, n: &str| RequestFacts {
            object_name: Some(n.into()),
            ..req(op, r)
        };
        let allowed = |f: RequestFacts| v.authorize(&f).is_ok();
        assert!(allowed(named(Update, Queue, "bench-1")));
        assert!(allowed(named(Update, Queue, "bench-")));
        assert!(!allowed(named(Update, Queue, "prod")));
        assert!(!allowed(named(Update, Queue, "xbench-1")));
        // A glob right doesn't cover unnamed targets.
        assert!(!allowed(req(Update, Queue)));
        assert!(!allowed(named(Delete, Queue, "bench-1")));
        assert!(allowed(req(Create, Job)));
        assert!(allowed(named(Read, Runner, "anything")));
        assert!(allowed(req(Read, Runner)));
        assert!(!allowed(req(Read, Job)));
        let info = TokenInfo::inspect(&tok).unwrap();
        assert_eq!(info.rights.len(), 3);
    }

    #[test]
    fn rights_in_appended_blocks_grant_nothing() {
        let root = KeyPair::new();
        let tok = spec(Role::User, None).mint(&root, now()).unwrap();
        let block = biscuit_auth::BlockBuilder::new()
            .code(r#"right("runner", "delete", ".*");"#)
            .unwrap();
        let widened = biscuit_auth::UnverifiedBiscuit::from_base64(&tok)
            .unwrap()
            .append(block)
            .unwrap()
            .to_base64()
            .unwrap();
        let v = VerifiedToken::verify(&widened, &TrustedKeys::root(root.public())).unwrap();
        assert_eq!(
            code(v.authorize(&req(Operation::Delete, ResourceKind::Runner))),
            Code::Forbidden
        );
    }

    #[test]
    fn delegation_expiry_is_enforced_at_mint_and_authorize() {
        let s = setup(GrantRole::User);
        let past = s.delegation.expires_at + Duration::from_secs(1);
        assert_eq!(
            code(session_spec(grant(Some(GrantRole::User), &[])).mint(
                &s.session,
                &s.delegation,
                past
            )),
            Code::DelegationInvalid
        );
        // A leaked session key minting a token with no time check still expires at delegation.expires_at.
        let forged = Biscuit::builder()
            .root_key_id(SESSION_KEY_ID)
            .code(r#"session(1); identity("x", "y"); role("user");"#)
            .unwrap()
            .build(&s.session)
            .unwrap()
            .to_base64()
            .unwrap();
        let v = VerifiedToken::verify(&forged, &s.keys).unwrap();
        assert_eq!(v.expires_at, Some(s.delegation.expires_at));
        assert!(
            v.authorize(&req(Operation::Read, ResourceKind::Job))
                .is_ok()
        );
        let mut after = req(Operation::Read, ResourceKind::Job);
        after.now = past;
        assert_eq!(code(v.authorize(&after)), Code::TokenExpired);
    }

    #[test]
    fn session_cannot_hold_logs_append_or_non_spec_run_rights() {
        let s = setup(GrantRole::Admin);
        for dlog in [
            r#"session(1); identity("x", "y"); right("job", "logs_append", ".*");"#,
            r#"session(1); identity("x", "y"); right("job", "run", ".*");"#,
        ] {
            let forged = Biscuit::builder()
                .root_key_id(SESSION_KEY_ID)
                .code(dlog)
                .unwrap()
                .build(&s.session)
                .unwrap()
                .to_base64()
                .unwrap();
            assert_eq!(
                code(VerifiedToken::verify(&forged, &s.keys)),
                Code::GrantExceedsDelegation
            );
        }
    }
}
