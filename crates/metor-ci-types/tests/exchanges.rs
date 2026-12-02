//! Static checks of the exchange scenarios (plan 02 §10). The scenarios themselves run against
//! the real server in plan 03; these tests keep them well-formed and consistent with the types.

use std::collections::HashSet;

use chrono::TimeDelta;
use metor_ci_types::api::fixtures::EXCHANGES;
use metor_ci_types::api::fixtures::exchange::{Step, load};
use metor_ci_types::api::*;
use metor_ci_types::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn scenarios() -> Vec<(&'static str, Vec<Step>)> {
    EXCHANGES
        .iter()
        .map(|(name, src)| (*name, load(src).unwrap_or_else(|e| panic!("{name}: {e}"))))
        .collect()
}

/// Every `$ref:x` name inside a string.
fn refs_in_str(s: &str, out: &mut Vec<String>) {
    for part in s.split("$ref:").skip(1) {
        let end = part
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(part.len());
        out.push(part[..end].to_string());
    }
}

fn walk(v: &Value, refs: &mut Vec<String>, caps: &mut Vec<String>) {
    match v {
        Value::String(s) => match s.strip_prefix("$capture:") {
            Some(name) => caps.push(name.to_string()),
            None => refs_in_str(s, refs),
        },
        Value::Array(a) => a.iter().for_each(|x| walk(x, refs, caps)),
        Value::Object(m) => m.values().for_each(|x| walk(x, refs, caps)),
        _ => {}
    }
}

/// Plan 02 defined twelve scenarios; plan 09 added the queue scenario and plan 10 the access one.
#[test]
fn fourteen_scenarios() {
    assert_eq!(EXCHANGES.len(), 14);
}

/// Refs only name values captured by an earlier step (or, for response headers, the same body).
#[test]
fn refs_follow_captures() {
    for (name, steps) in scenarios() {
        let mut known: HashSet<String> = HashSet::new();
        let check = |known: &HashSet<String>, refs: Vec<String>, i: usize, what: &str| {
            for r in refs {
                assert!(
                    known.contains(&r),
                    "{name} step {i} {what}: $ref:{r} not captured yet"
                );
            }
        };
        for (i, s) in steps.iter().enumerate() {
            let mut refs = Vec::new();
            let mut caps = Vec::new();
            refs_in_str(&s.request.path, &mut refs);
            s.request
                .headers
                .values()
                .for_each(|h| refs_in_str(h, &mut refs));
            if let Some(b) = &s.request.body {
                walk(b, &mut refs, &mut caps);
            }
            assert!(caps.is_empty(), "{name} step {i}: capture in a request");
            check(&known, std::mem::take(&mut refs), i, "request");
            walk(&s.response.body, &mut refs, &mut caps);
            check(&known, std::mem::take(&mut refs), i, "response body");
            for c in caps {
                assert!(
                    known.insert(c.clone()),
                    "{name} step {i}: ${c} captured twice"
                );
            }
            s.response
                .headers
                .values()
                .for_each(|h| refs_in_str(h, &mut refs));
            check(&known, refs, i, "response headers");
        }
    }
}

#[test]
fn tokens_and_methods_are_known() {
    for (name, steps) in scenarios() {
        for (i, s) in steps.iter().enumerate() {
            assert!(
                ["GET", "POST", "PUT", "DELETE"].contains(&s.request.method.as_str()),
                "{name} step {i}"
            );
            assert!(
                s.request.path.starts_with(routes::PREFIX),
                "{name} step {i}"
            );
            for (k, v) in &s.request.headers {
                assert_eq!(k, &k.to_ascii_lowercase(), "{name} step {i}");
                if let Some(spec) = v.strip_prefix("$token:") {
                    let ok = spec == "admin"
                        || spec == "user"
                        || spec.strip_prefix("runner:").is_some_and(|n| !n.is_empty());
                    assert!(ok, "{name} step {i}: unknown token spec {spec}");
                }
            }
            assert!(
                s.response
                    .headers
                    .keys()
                    .all(|k| *k == k.to_ascii_lowercase()),
                "{name} step {i}"
            );
        }
    }
}

/// Error bodies carry registered codes whose status matches the step.
#[test]
fn error_responses_use_registered_codes() {
    for (name, steps) in scenarios() {
        for (i, s) in steps.iter().enumerate() {
            let status = s.response.status;
            if status < 400 {
                continue;
            }
            let b = &s.response.body;
            let code = Code::parse(b["code"].as_str().unwrap()).unwrap();
            assert_ne!(code, Code::Unknown, "{name} step {i}");
            assert_eq!(b["name"], code.name(), "{name} step {i}");
            assert_eq!(code.http_status_opt(), Some(status), "{name} step {i}");
            if let Some(vs) = b["details"].get("violations") {
                let vs = vs.as_array().unwrap();
                assert_eq!(
                    vs[0]["code"], b["code"],
                    "{name} step {i}: top code is the first"
                );
                for v in vs {
                    let c = Code::parse(v["code"].as_str().unwrap()).unwrap();
                    assert_eq!(v["name"], c.name(), "{name} step {i}");
                }
            }
        }
    }
}

/// Replaces placeholders with plausible values so a body can be decoded as its type.
fn dummy(v: &Value, key: &str) -> Value {
    let is_time = key.ends_with("_at") || key == "last_seen";
    match v {
        Value::String(s) if s == "$timestamp" => Value::from("2026-11-26T22:00:00Z"),
        Value::String(s) if s.starts_with("$capture:") || s.starts_with("$ref:") || s == "$i64" => {
            if is_time {
                Value::from("2026-11-26T22:00:00Z")
            } else {
                Value::from(1)
            }
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| dummy(x, key)).collect()),
        Value::Object(m) => {
            Value::Object(m.iter().map(|(k, x)| (k.clone(), dummy(x, k))).collect())
        }
        _ => v.clone(),
    }
}

/// A full object response: decodes as `Object<T>`, re-serializes to the same shape (no
/// missing or misspelled fields), and has the `derived` block the server would compute.
fn full_object<T: Spec>(what: &str, body: &Value) {
    let v = dummy(body, "");
    let o: Object<T> = serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!(
        serde_json::to_value(&o).unwrap(),
        v,
        "{what}: not a complete object"
    );
    let ctx = DeriveCtx {
        now: "2026-11-26T22:00:30Z".parse().unwrap(),
        runner_stale_after: TimeDelta::seconds(90),
    };
    assert_eq!(o.derived, o.spec.derive(&ctx), "{what}: derived");
}

fn decodes<T: DeserializeOwned + Serialize>(what: &str, body: &Value) {
    serde_json::from_value::<T>(dummy(body, "")).unwrap_or_else(|e| panic!("{what}: {e}"));
}

#[test]
fn bodies_match_the_contract_types() {
    for (name, steps) in scenarios() {
        for (i, s) in steps.iter().enumerate() {
            let what = format!("{name} step {i}");
            let path = s.request.path.trim_start_matches(routes::PREFIX);
            let mut segs: Vec<&str> = path.split('?').next().unwrap().split('/').skip(1).collect();
            // A project's routes take the same bodies as the flat ones (D165).
            if segs.first() == Some(&"projects") && segs.len() > 2 {
                segs.drain(..2);
            }
            let rs = s.response.status;
            let malformed = rs == 400;
            match (s.request.method.as_str(), segs.as_slice(), &s.request.body) {
                ("POST", ["jobs"], Some(b)) if !malformed => decodes::<CreateJob>(&what, b),
                ("POST", ["runners"], Some(b)) if !malformed => decodes::<CreateRunner>(&what, b),
                ("POST", ["queues"], Some(b)) if !malformed => decodes::<CreateQueue>(&what, b),
                ("PUT", ["queues", _], Some(b)) if !malformed => decodes::<Put<Queue>>(&what, b),
                ("PUT", ["jobs", _], Some(b)) if !malformed => decodes::<Put<Job>>(&what, b),
                ("PUT", ["runners", _], Some(b)) => decodes::<Put<Runner>>(&what, b),
                ("POST", ["identity_providers"], Some(b)) => {
                    decodes::<CreateIdentityProvider>(&what, b)
                }
                ("PUT", ["identity_providers", _, "secret"], Some(b)) => {
                    decodes::<SetSecret>(&what, b)
                }
                ("POST", ["role_bindings"], Some(b)) if rs != 422 => {
                    decodes::<CreateRoleBinding>(&what, b)
                }
                ("POST", ["role_bindings"], Some(_)) => {}
                ("POST", ["jobs", _, "tasks", _, "logs"], Some(b)) => {
                    decodes::<AppendLogs>(&what, b)
                }
                (_, _, None) => {}
                (_, _, Some(_)) if malformed => {}
                other => panic!("{what}: unexpected request {other:?}"),
            }
            if !(200..300).contains(&rs) {
                continue;
            }
            let body = &s.response.body;
            match (s.request.method.as_str(), segs.as_slice()) {
                ("POST", ["jobs"]) if rs == 202 => decodes::<Enqueued>(&what, body),
                ("POST" | "GET" | "PUT", ["jobs"] | ["jobs", _]) if body.get("items").is_none() => {
                    full_object::<Job>(&what, body)
                }
                ("POST" | "GET" | "PUT", ["runners"] | ["runners", _])
                    if body.get("items").is_none() =>
                {
                    full_object::<Runner>(&what, body)
                }
                ("POST" | "GET" | "PUT", ["queues"] | ["queues", _])
                    if body.get("items").is_none() =>
                {
                    full_object::<Queue>(&what, body)
                }
                ("POST" | "GET" | "PUT", ["identity_providers", ..])
                    if body.get("items").is_none() =>
                {
                    full_object::<IdentityProvider>(&what, body)
                }
                ("POST" | "GET" | "PUT", ["role_bindings"] | ["role_bindings", _])
                    if body.get("items").is_none() =>
                {
                    full_object::<RoleBinding>(&what, body)
                }
                ("GET", ["auth", "providers"]) => decodes::<AuthProviders>(&what, &dummy_any(body)),
                ("GET", ["jobs" | "runners" | "queues"]) => {
                    decodes::<ListResponse<Value>>(&what, body)
                }
                ("POST", [.., "logs"]) => decodes::<AppendLogsResponse>(&what, body),
                ("GET", [.., "logs"]) => decodes::<LogPage>(&what, &dummy_any(body)),
                ("DELETE", _) => assert_eq!(rs, 204, "{what}"),
                other => panic!("{what}: unexpected response {other:?}"),
            }
        }
    }
}

/// `"$any"` cursors become `null` for decoding.
fn dummy_any(v: &Value) -> Value {
    match v {
        Value::String(s) if s == "$any" => Value::Null,
        Value::Object(m) => {
            Value::Object(m.iter().map(|(k, x)| (k.clone(), dummy_any(x))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(dummy_any).collect()),
        _ => v.clone(),
    }
}

/// Successful mutations set an ETag and creates set Location.
#[test]
fn single_object_responses_set_etag() {
    for (name, steps) in scenarios() {
        for (i, s) in steps.iter().enumerate() {
            let r = &s.response;
            let single = r.body.get("version").is_some() && r.body.get("items").is_none();
            if (200..300).contains(&r.status) && single && s.request.method != "GET" {
                assert!(r.headers.contains_key("etag"), "{name} step {i}: no etag");
            }
            if r.status == 201 {
                assert!(
                    r.headers.contains_key("location"),
                    "{name} step {i}: no location"
                );
            }
        }
    }
}
