use serde_json::json;

use super::*;

fn ok(e: Value, a: Value) -> Captures {
    let mut c = Captures::new();
    matches(&e, &a, &mut c).unwrap();
    c
}

fn err(e: Value, a: Value) -> String {
    matches(&e, &a, &mut Captures::new()).unwrap_err()
}

#[test]
fn any_matches_everything() {
    for a in [json!(null), json!(1), json!("x"), json!({"a": [1]})] {
        ok(json!("$any"), a);
    }
}

#[test]
fn i64_placeholder() {
    ok(json!("$i64"), json!(-42));
    assert!(err(json!("$i64"), json!("42")).contains("expected an i64"));
    err(json!("$i64"), json!(1.5));
}

#[test]
fn timestamp_placeholder() {
    ok(json!("$timestamp"), json!("2026-11-26T22:00:01Z"));
    ok(json!("$timestamp"), json!("2026-11-26T22:00:01.123456Z"));
    assert!(err(json!("$timestamp"), json!("yesterday")).contains("RFC 3339"));
    err(json!("$timestamp"), json!(1764194401));
}

#[test]
fn capture_then_ref() {
    let mut c = ok(
        json!({"id": "$capture:job"}),
        json!({"id": 42, "extra": true}),
    );
    assert_eq!(c["job"], json!(42));
    matches(
        &json!({"parent": "$ref:job"}),
        &json!({"parent": 42}),
        &mut c,
    )
    .unwrap();
    let e = matches(
        &json!({"parent": "$ref:job"}),
        &json!({"parent": 43}),
        &mut c,
    )
    .unwrap_err();
    assert!(e.contains("/parent") && e.contains("expected 42"), "{e}");
}

#[test]
fn ref_to_unknown_capture_fails() {
    assert!(err(json!("$ref:nope"), json!(1)).contains("$nope was never captured"));
}

#[test]
fn conflicting_recapture_fails() {
    let mut c = ok(json!("$capture:v"), json!(1));
    matches(&json!("$capture:v"), &json!(1), &mut c).unwrap();
    assert!(
        matches(&json!("$capture:v"), &json!(2), &mut c)
            .unwrap_err()
            .contains("already captured")
    );
}

#[test]
fn nested_captures_and_substitute() {
    let expected = json!({
        "items": [{"id": "$capture:a", "state": {"runner_id": "$capture:r"}}, {"id": "$capture:b"}],
        "as_of": "$i64"
    });
    let actual = json!({
        "items": [{"id": 3, "name": "x", "state": {"state": "claimed", "runner_id": 7}}, {"id": 2}],
        "as_of": 1077
    });
    let c = ok(expected, actual);
    assert_eq!(
        (c["a"].clone(), c["b"].clone(), c["r"].clone()),
        (json!(3), json!(2), json!(7))
    );

    let body = substitute(
        &json!({"version": "$ref:a", "state": {"runner_id": "$ref:r"}, "note": "job $ref:a/$ref:b", "n": 1}),
        &c,
    )
    .unwrap();
    assert_eq!(
        body,
        json!({"version": 3, "state": {"runner_id": 7}, "note": "job 3/2", "n": 1})
    );
    assert!(substitute(&json!(["$ref:zzz"]), &c).is_err());
}

#[test]
fn objects_allow_extra_keys_but_not_missing_ones() {
    ok(json!({"a": 1}), json!({"a": 1, "b": 2}));
    let e = err(json!({"a": 1, "b": {"c": 2}}), json!({"a": 1, "b": {}}));
    assert!(e.starts_with("at /b/c: missing key"), "{e}");
}

#[test]
fn arrays_match_length_exactly() {
    let e = err(json!({"xs": [1, 2]}), json!({"xs": [1, 2, 3]}));
    assert!(e.contains("at /xs: expected 2 items"), "{e}");
}

#[test]
fn mismatch_names_json_path() {
    let e = err(
        json!({"tasks": [{"state": {"state": "pending"}}, {"state": {"state": "running"}}]}),
        json!({"tasks": [{"state": {"state": "pending"}}, {"state": {"state": "failed"}}]}),
    );
    assert_eq!(
        e,
        r#"at /tasks/1/state/state: expected "running", got "failed""#
    );
    assert!(err(json!({"a/b": 1}), json!({"a/b": 2})).starts_with("at /a~1b:"));
    assert!(err(json!(1), json!("1")).starts_with("at /:"));
}

#[test]
fn response_check_order_and_headers() {
    let resp: Response = serde_json::from_value(json!({
        "status": 201,
        "headers": {"location": "/api/v1/jobs/$ref:job", "etag": "\"$ref:v\"", "x-metor-seq": "$ref:v"},
        "body": {"id": "$capture:job", "version": "$capture:v"}
    }))
    .unwrap();
    let headers: BTreeMap<String, String> = [
        ("location", "/api/v1/jobs/42"),
        ("etag", "\"1031\""),
        ("x-metor-seq", "1031"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let mut c = Captures::new();
    resp.check(201, &headers, &json!({"id": 42, "version": 1031}), &mut c)
        .unwrap();

    let mut c = Captures::new();
    let e = resp.check(200, &headers, &json!({}), &mut c).unwrap_err();
    assert!(e.starts_with("status: expected 201, got 200"), "{e}");
    let mut c = Captures::new();
    let e = resp
        .check(
            201,
            &BTreeMap::new(),
            &json!({"id": 42, "version": 1031}),
            &mut c,
        )
        .unwrap_err();
    assert!(e.contains("missing header"), "{e}");
}

#[test]
fn request_resolve_tokens_and_refs() {
    let req: Request = serde_json::from_value(json!({
        "method": "PUT",
        "path": "/api/v1/jobs/$ref:job?version=$ref:v",
        "headers": {"authorization": "$token:runner:gpu-box-1", "if-match": "\"$ref:v\""},
        "body": {"version": "$ref:v"}
    }))
    .unwrap();
    let caps: Captures = [
        ("job".to_string(), json!(42)),
        ("v".to_string(), json!(1031)),
    ]
    .into();
    let r = req
        .resolve(&caps, |spec| format!("Bearer <{spec}>"))
        .unwrap();
    assert_eq!(r.path, "/api/v1/jobs/42?version=1031");
    assert_eq!(r.headers["authorization"], "Bearer <runner:gpu-box-1>");
    assert_eq!(r.headers["if-match"], "\"1031\"");
    assert_eq!(r.body, Some(json!({"version": 1031})));
}

#[test]
fn every_scenario_loads() {
    for (name, src) in crate::api::fixtures::EXCHANGES {
        let steps = load(src).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!steps.is_empty(), "{name}");
    }
}
