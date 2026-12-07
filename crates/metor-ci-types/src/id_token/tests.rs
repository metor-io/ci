use serde_json::json;

use super::*;
use crate::api::CreateIdToken;
use crate::codes::Code;
use crate::validate::{validate_id_token_request, validate_sub_template};

fn plain() -> IdTokenClaims {
    IdTokenClaims {
        iss: "https://ci.example.com".into(),
        sub: String::new(),
        aud: "https://ci.example.com/projects/ci".into(),
        iat: 1_765_000_000,
        nbf: 1_765_000_000,
        exp: 1_765_000_300,
        jti: "019aeb2c-0000-7000-8000-000000000000".into(),
        project: "ci".into(),
        project_id: ProjectId(12),
        job_id: JobId(4411),
        job_name: "deploy prod".into(),
        parent_job_id: None,
        root_job_id: JobId(4411),
        trigger: RootTrigger::Manual,
        trigger_name: None,
        trigger_id: None,
        created_by: Some("token:user".into()),
        run: None,
        runner_name: "k8s-a".into(),
        runner_id: RunnerId(3),
        runner_scope: RunnerScope::Global,
    }
}

fn from_webhook_run() -> IdTokenClaims {
    IdTokenClaims {
        parent_job_id: Some(JobId(4402)),
        root_job_id: JobId(4400),
        trigger: RootTrigger::Webhook,
        trigger_name: Some("github-push".into()),
        trigger_id: Some(7),
        created_by: Some("webhook:7".into()),
        run: Some(RunClaims {
            spec: "deploy".into(),
            spec_id: JobSpecId(340),
            spec_revision: 9,
            run_number: 182,
            run_trigger: RunTriggerKind::Webhook,
            run_args: json!({"branch": "main", "pr": 42, "dry": false, "tag": "v1:rc"})
                .as_object()
                .unwrap()
                .clone(),
        }),
        ..plain()
    }
}

#[test]
fn default_subject() {
    assert_eq!(
        plain().default_subject(),
        "project:ci:spec:none:trigger:manual"
    );
    assert_eq!(
        from_webhook_run().subject(None),
        "project:ci:spec:deploy:trigger:webhook:github-push"
    );
}

#[test]
fn subject_escapes_separators() {
    let c = IdTokenClaims {
        trigger: RootTrigger::Action,
        trigger_name: Some("ship: 100%".into()),
        ..plain()
    };
    assert_eq!(
        c.default_subject(),
        "project:ci:spec:none:trigger:action:ship%3A 100%25"
    );
}

#[test]
fn templated_subject() {
    let keys: Vec<String> = ["project_id", "spec_id", "run_trigger", "run_args.branch"]
        .map(String::from)
        .into();
    assert_eq!(
        from_webhook_run().subject(Some(&keys)),
        "project_id:12:spec_id:340:run_trigger:webhook:run_args.branch:main"
    );
    // Absent claims and args render as none; non-strings as JSON; separators escaped.
    let keys: Vec<String> = [
        "spec",
        "run_args.pr",
        "run_args.dry",
        "run_args.tag",
        "run_args.nope",
    ]
    .map(String::from)
    .into();
    assert_eq!(
        plain().subject(Some(&keys)),
        "spec:none:run_args.pr:none:run_args.dry:none:run_args.tag:none:run_args.nope:none"
    );
    assert_eq!(
        from_webhook_run().subject(Some(&keys)),
        "spec:deploy:run_args.pr:42:run_args.dry:false:run_args.tag:v1%3Arc:run_args.nope:none"
    );
}

#[test]
fn claims_are_flat_and_omit_absent() {
    let v = serde_json::to_value(plain()).unwrap();
    for absent in [
        "parent_job_id",
        "trigger_name",
        "spec",
        "run_args",
        "run_trigger",
    ] {
        assert!(v.get(absent).is_none(), "{absent} should be omitted");
    }
    let v = serde_json::to_value(from_webhook_run()).unwrap();
    assert_eq!(v["spec_revision"], 9);
    assert_eq!(v["run_args"]["branch"], "main");
    assert_eq!(v["runner_scope"], "global");
    // Every serialized claim is advertised.
    for key in v.as_object().unwrap().keys() {
        assert!(
            CLAIMS_SUPPORTED.contains(&key.as_str()),
            "{key} not in CLAIMS_SUPPORTED"
        );
    }
    let back: IdTokenClaims = serde_json::from_value(v).unwrap();
    assert_eq!(back, from_webhook_run());
    let back: IdTokenClaims =
        serde_json::from_value(serde_json::to_value(plain()).unwrap()).unwrap();
    assert_eq!(back, plain());
}

#[test]
fn sub_keys_are_claims() {
    for key in SUB_CLAIM_KEYS {
        assert!(CLAIMS_SUPPORTED.contains(key));
    }
}

#[test]
fn default_audience_per_project() {
    assert_eq!(
        IdTokenClaims::default_audience("https://ci.example.com/", "ci"),
        "https://ci.example.com/projects/ci"
    );
}

#[test]
fn discovery_document() {
    let d = OidcDiscovery::new("https://ci.example.com/");
    assert_eq!(d.issuer, "https://ci.example.com");
    assert_eq!(d.jwks_uri, "https://ci.example.com/.well-known/jwks");
    assert_eq!(d.id_token_signing_alg_values_supported, ["RS256"]);
}

#[test]
fn sub_template_validation() {
    let ok: Vec<String> = ["project_id", "run_args.branch"].map(String::from).into();
    assert!(validate_sub_template(&ok).is_empty());
    let codes = |keys: &[&str]| {
        let keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
        validate_sub_template(&keys)
            .into_iter()
            .map(|v| (v.path, v.code))
            .collect::<Vec<_>>()
    };
    assert_eq!(codes(&[]), [("/id_token_sub".into(), Code::BadSubTemplate)]);
    assert_eq!(
        codes(&["aud"]),
        [("/id_token_sub/0".into(), Code::BadSubTemplate)]
    );
    assert_eq!(
        codes(&["run_args"]),
        [("/id_token_sub/0".into(), Code::BadSubTemplate)]
    );
    assert_eq!(
        codes(&["run_args.9x"]),
        [("/id_token_sub/0".into(), Code::BadSubTemplate)]
    );
    assert_eq!(
        codes(&["project", "project"]),
        [("/id_token_sub/1".into(), Code::BadSubTemplate)]
    );
    assert_eq!(codes(&["project"; 17]).len(), 17);
}

#[test]
fn request_validation() {
    let req = |audience: Option<&str>, lifetime_secs| CreateIdToken {
        audience: audience.map(String::from),
        lifetime_secs,
        task: None,
    };
    assert!(validate_id_token_request(&CreateIdToken::default(), 3600).is_ok());
    assert!(validate_id_token_request(&req(Some("sts.amazonaws.com"), Some(60)), 3600).is_ok());
    assert!(validate_id_token_request(&req(None, Some(3600)), 3600).is_ok());
    let code =
        |r: CreateIdToken, max| validate_id_token_request(&r, max).unwrap_err().violations[0].code;
    assert_eq!(code(req(Some(""), None), 3600), Code::BadAudience);
    assert_eq!(code(req(Some("a b"), None), 3600), Code::BadAudience);
    assert_eq!(
        code(req(Some(&"a".repeat(257)), None), 3600),
        Code::BadAudience
    );
    assert_eq!(code(req(None, Some(59)), 3600), Code::BadLifetime);
    assert_eq!(code(req(None, Some(601)), 600), Code::BadLifetime);
}
