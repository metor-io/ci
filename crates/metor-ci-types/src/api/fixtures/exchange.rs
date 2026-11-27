//! Exchange scenarios: ordered `{request, response}` steps with placeholders, which a test
//! harness drives through any transport (the server's tests use its axum `Router`). See
//! `tests/fixtures/api/exchanges/README.md` for the format and the placeholders.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Values recorded by `"$capture:x"`, read back by `"$ref:x"`.
pub type Captures = HashMap<String, Value>;

/// One request and the response it must get.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Step {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub request: Request,
    pub response: Response,
}

/// A request template; see [`Request::resolve`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Request {
    pub method: String,
    /// Full path including `/api/v1` and any query string.
    pub path: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

/// The expected response; see [`Response::check`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    /// Lowercase names; only the listed headers are checked.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// `null` for an empty body (204).
    #[serde(default)]
    pub body: Value,
}

/// Parses a scenario file.
pub fn load(json: &str) -> Result<Vec<Step>, serde_json::Error> {
    serde_json::from_str(json)
}

impl Request {
    /// Substitutes `$ref:x` in the path, header values and body, and replaces each header value
    /// `$token:<spec>` with `token(spec)` (e.g. `"admin"` → `"Bearer …"`).
    pub fn resolve(
        &self,
        captures: &Captures,
        mut token: impl FnMut(&str) -> String,
    ) -> Result<Request, String> {
        let mut headers = BTreeMap::new();
        for (k, v) in &self.headers {
            let v = match v.strip_prefix("$token:") {
                Some(spec) => token(spec),
                None => subst_text(v, captures)?,
            };
            headers.insert(k.clone(), v);
        }
        Ok(Request {
            method: self.method.clone(),
            path: subst_text(&self.path, captures)?,
            headers,
            body: self
                .body
                .as_ref()
                .map(|b| substitute(b, captures))
                .transpose()?,
        })
    }
}

impl Response {
    /// Checks the status, then the body (recording captures), then the listed headers, so headers
    /// may reference captures from the same body. `headers` must have lowercase names.
    pub fn check(
        &self,
        status: u16,
        headers: &BTreeMap<String, String>,
        body: &Value,
        captures: &mut Captures,
    ) -> Result<(), String> {
        if status != self.status {
            return Err(format!(
                "status: expected {}, got {status}: {body}",
                self.status
            ));
        }
        matches(&self.body, body, captures)?;
        for (name, want) in &self.headers {
            let got = headers
                .get(name)
                .ok_or_else(|| format!("missing header {name}"))?;
            let at = format!("header {name}");
            match_at(
                &Value::String(want.clone()),
                &Value::String(got.clone()),
                captures,
                &at,
            )?;
        }
        Ok(())
    }
}

/// Matches `actual` against `expected` with placeholders. Objects match on expected keys only;
/// arrays must match in length. The error names the JSON pointer of the first mismatch.
pub fn matches(expected: &Value, actual: &Value, captures: &mut Captures) -> Result<(), String> {
    match_at(expected, actual, captures, "")
}

fn match_at(e: &Value, a: &Value, caps: &mut Captures, path: &str) -> Result<(), String> {
    let at = if path.is_empty() { "/" } else { path };
    let fail = |what: String| Err(format!("at {at}: {what}, got {a}"));
    match e {
        Value::String(s) if s == "$any" => Ok(()),
        Value::String(s) if s == "$i64" => match a.as_i64() {
            Some(_) => Ok(()),
            None => fail("expected an i64".into()),
        },
        Value::String(s) if s == "$timestamp" => {
            match a.as_str().map(chrono::DateTime::parse_from_rfc3339) {
                Some(Ok(_)) => Ok(()),
                _ => fail("expected an RFC 3339 timestamp".into()),
            }
        }
        Value::String(s) if s.starts_with("$capture:") => {
            let name = &s["$capture:".len()..];
            match caps.get(name) {
                Some(old) if old != a => fail(format!("${name} already captured as {old}")),
                _ => {
                    caps.insert(name.to_string(), a.clone());
                    Ok(())
                }
            }
        }
        Value::String(s) if s.contains("$ref:") => {
            let want = subst_str(s, caps).map_err(|m| format!("at {at}: {m}"))?;
            let text_eq =
                matches!((&want, a), (Value::Number(_), Value::String(t)) if t == &text(&want));
            if want == *a || text_eq {
                Ok(())
            } else {
                fail(format!("expected {want}"))
            }
        }
        Value::Object(em) => {
            let Value::Object(am) = a else {
                return fail("expected an object".into());
            };
            for (k, ev) in em {
                let p = format!("{path}/{}", k.replace('~', "~0").replace('/', "~1"));
                match am.get(k) {
                    Some(av) => match_at(ev, av, caps, &p)?,
                    None => return Err(format!("at {p}: missing key, expected {ev}")),
                }
            }
            Ok(())
        }
        Value::Array(ea) => {
            let Value::Array(aa) = a else {
                return fail("expected an array".into());
            };
            if ea.len() != aa.len() {
                return fail(format!("expected {} items", ea.len()));
            }
            ea.iter()
                .zip(aa)
                .enumerate()
                .try_for_each(|(i, (ev, av))| match_at(ev, av, caps, &format!("{path}/{i}")))
        }
        _ if e == a => Ok(()),
        _ => fail(format!("expected {e}")),
    }
}

/// Replaces `"$ref:x"` strings with the captured value (keeping its JSON type), and `$ref:x`
/// inside longer strings with its text.
pub fn substitute(v: &Value, captures: &Captures) -> Result<Value, String> {
    Ok(match v {
        Value::String(s) => subst_str(s, captures)?,
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| substitute(x, captures))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| Ok((k.clone(), substitute(x, captures)?)))
                .collect::<Result<_, String>>()?,
        ),
        _ => v.clone(),
    })
}

fn subst_str(s: &str, caps: &Captures) -> Result<Value, String> {
    if let Some(name) = s
        .strip_prefix("$ref:")
        .filter(|n| n.bytes().all(is_name_byte))
    {
        return lookup(name, caps).cloned();
    }
    subst_text(s, caps).map(Value::String)
}

fn subst_text(s: &str, caps: &Captures) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("$ref:") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + "$ref:".len()..];
        let end = tail
            .bytes()
            .position(|b| !is_name_byte(b))
            .unwrap_or(tail.len());
        out.push_str(&text(lookup(&tail[..end], caps)?));
        rest = &tail[end..];
    }
    out.push_str(rest);
    Ok(out)
}

fn lookup<'a>(name: &str, caps: &'a Captures) -> Result<&'a Value, String> {
    caps.get(name)
        .ok_or_else(|| format!("${name} was never captured"))
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests;
