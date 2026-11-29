//! Webhook templates (D91, D92, D98, D101): parsing a delivery's body, and rendering the job
//! template's string leaves with minijinja. Also role bindings' `when` expressions and grant
//! resolution (D107), which use the same environment.
//!
//! Each string leaf is rendered on its own, so a payload can change the text of a string but
//! never the structure of the job. Task ids, task `depends_on` and env var names stay literal,
//! so a payload can't break the task graph or set reserved variables. Undefined values are
//! errors, so a typo fails the delivery instead of running a job with an empty value.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use minijinja::value::Serde;
use minijinja::{Environment, Error as JinjaError, ErrorKind, UndefinedBehavior, Value as Jinja};
use serde::Serialize;
use serde_json::Value;

use crate::api::{CreateJob, Ref};
use crate::coded_diagnostic;
use crate::codes::Code;
use crate::identity::{
    BindingMatch, GrantResolution, Identity, IdentityProvider, MatchOutcome, RoleBinding,
};
use crate::ids::{DeliveryId, WebhookId};
use crate::object::Object;
use crate::validate::{ValidationError, Violation};
use crate::webhook::{BodyFormat, Webhook};

/// What a template sees about one delivery (D92).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct HookContext {
    /// The body as [`BodyFormat::parse`] produced it.
    pub body: Value,
    /// URL query parameters; the last value wins for a repeated key.
    pub query: BTreeMap<String, String>,
    /// Lowercase header names.
    pub headers: BTreeMap<String, String>,
    pub webhook: HookInfo,
    pub delivery: DeliveryInfo,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct HookInfo {
    pub id: WebhookId,
    pub name: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct DeliveryInfo {
    pub id: DeliveryId,
    pub received_at: DateTime<Utc>,
}

/// A template or `when` expression failed while rendering a delivery.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{pointer}: {message}")]
pub struct RenderError {
    /// A JSON pointer into the webhook (`/job/tasks/0/cmds/1`, `/when`).
    pub pointer: String,
    pub message: String,
}
coded_diagnostic!(RenderError, |_e| Code::WebhookRenderFailed);

/// A body that doesn't parse as its format.
#[derive(Debug, thiserror::Error)]
pub enum BodyError {
    #[error("the body is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the body is not valid UTF-8")]
    NotUtf8,
}
coded_diagnostic!(BodyError, |_e| Code::BadRequest);

impl BodyFormat {
    /// Parses a delivery's body. `content_type` decides [`BodyFormat::Auto`].
    pub fn parse(self, content_type: Option<&str>, body: &[u8]) -> Result<Value, BodyError> {
        let format = match self {
            Self::Auto => {
                let mime = content_type
                    .and_then(|c| c.split(';').next())
                    .map(|m| m.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                if mime == "application/json" || mime.ends_with("+json") {
                    Self::Json
                } else if mime == "application/x-www-form-urlencoded" {
                    Self::Form
                } else {
                    Self::Text
                }
            }
            f => f,
        };
        Ok(match format {
            Self::Json if body.is_empty() => Value::Null,
            Self::Json => serde_json::from_slice(body)?,
            Self::Form => {
                let mut map = serde_json::Map::new();
                for (k, v) in form_urlencoded::parse(body) {
                    let v = Value::String(v.into_owned());
                    match map.get_mut(k.as_ref()) {
                        Some(Value::Array(list)) => list.push(v),
                        Some(first) => *first = Value::Array(vec![first.take(), v]),
                        None => {
                            map.insert(k.into_owned(), v);
                        }
                    }
                }
                Value::Object(map)
            }
            Self::Text | Self::Auto => Value::String(
                std::str::from_utf8(body)
                    .map_err(|_| BodyError::NotUtf8)?
                    .to_string(),
            ),
        })
    }
}

/// A webhook's job template and `when`, checked to compile.
pub struct WebhookTemplate {
    env: Environment<'static>,
    job: Value,
    when: Option<String>,
}

impl std::fmt::Debug for WebhookTemplate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookTemplate")
            .field("job", &self.job)
            .field("when", &self.when)
            .finish_non_exhaustive()
    }
}

impl WebhookTemplate {
    /// Compiles every templated leaf and `when`, reporting each that doesn't parse as
    /// `template_syntax` (1024) at its pointer.
    pub fn new(hook: &Webhook) -> Result<Self, ValidationError> {
        let env = environment();
        let mut job = serde_json::to_value(&hook.job).unwrap_or(Value::Null);
        let mut v = Vec::new();
        let _ = walk_strings(&mut job, &mut Vec::new(), &mut |pointer, s| {
            if let Err(e) = env.template_from_str(s) {
                v.push(Violation::new(
                    format!("/job{pointer}"),
                    Code::TemplateSyntax,
                    e.to_string(),
                ));
            }
            Ok::<(), ()>(())
        });
        if let Some(when) = &hook.when
            && let Err(e) = env.compile_expression(when)
        {
            v.push(Violation::new("/when", Code::TemplateSyntax, e.to_string()));
        }
        ValidationError::check(v)?;
        Ok(Self {
            env,
            job,
            when: hook.when.clone(),
        })
    }

    /// Evaluates `when` and renders the job for one delivery: `None` when `when` is false.
    ///
    /// The result is the create request; the caller still validates it as a job.
    pub fn render(&self, ctx: &HookContext) -> Result<Option<CreateJob>, RenderError> {
        let ctx = Jinja::from(Serde(ctx));
        if let Some(when) = &self.when {
            let pass = self
                .env
                .compile_expression(when)
                .and_then(|e| e.eval(&ctx))
                .map_err(|e| render_error("/when", &e))?;
            if !pass.is_true() {
                return Ok(None);
            }
        }
        let mut job = self.job.clone();
        walk_strings(&mut job, &mut Vec::new(), &mut |pointer, s| {
            *s = self
                .env
                .render_str(s, &ctx)
                .map_err(|e| render_error(&format!("/job{pointer}"), &e))?;
            Ok(())
        })?;
        serde_json::from_value(job)
            .map(Some)
            .map_err(|e| RenderError {
                pointer: "/job".into(),
                message: format!("the rendered job doesn't decode: {e}"),
            })
    }
}

fn render_error(pointer: &str, e: &JinjaError) -> RenderError {
    // The detail names the failing expression, which the top-level message often doesn't.
    let message = match e.detail() {
        Some(d) => format!("{}: {d}", e.kind()),
        None => e.to_string(),
    };
    RenderError {
        pointer: pointer.into(),
        message,
    }
}

/// The environment every webhook renders in: strict undefined, plus `shell_quote`/`sh` and
/// `fromjson`.
fn environment() -> Environment<'static> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.add_filter("shell_quote", shell_quote);
    env.add_filter("sh", shell_quote);
    env.add_filter("fromjson", fromjson);
    env
}

/// A compiled `when` expression of a role binding (D107), evaluated over an [`Identity`].
pub struct WhenExpr {
    env: Environment<'static>,
    expr: String,
}

impl std::fmt::Debug for WhenExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("WhenExpr").field(&self.expr).finish()
    }
}

impl WhenExpr {
    /// Compiles `expr`, or returns the parse error's message.
    pub fn new(expr: &str) -> Result<Self, String> {
        let env = environment();
        env.compile_expression(expr).map_err(|e| e.to_string())?;
        Ok(Self {
            env,
            expr: expr.to_owned(),
        })
    }

    /// Evaluates the expression with the identity's fields as variables (`subject`, `email`,
    /// `name`, `groups`, `claims`). Undefined names are errors, not false.
    pub fn eval(&self, identity: &Identity) -> Result<bool, String> {
        let ctx = Jinja::from(Serde(identity));
        self.env
            .compile_expression(&self.expr)
            .and_then(|e| e.eval(&ctx))
            .map(|v| v.is_true())
            .map_err(|e| match e.detail() {
                Some(d) => format!("{}: {d}", e.kind()),
                None => e.to_string(),
            })
    }
}

impl GrantResolution {
    /// Resolves a sign-in's grant (§4.3): the provider's default grant, joined with every
    /// binding of the provider whose subject names `identity` and whose `when`, if any, is true.
    /// A `when` that fails to evaluate counts as no match.
    pub fn resolve(
        provider: &Object<IdentityProvider>,
        bindings: &[Object<RoleBinding>],
        identity: &Identity,
    ) -> Self {
        let default_applied = provider.spec.default_grant.is_some();
        let mut grant = provider.spec.default_grant.clone().unwrap_or_default();
        let mut sorted: Vec<&Object<RoleBinding>> = bindings
            .iter()
            .filter(|b| b.spec.provider == Ref::Id(provider.id))
            .collect();
        sorted.sort_by_key(|b| b.id);
        let matches = sorted
            .into_iter()
            .map(|b| {
                let outcome = if !b.spec.subject.matches(identity) {
                    MatchOutcome::SubjectMismatch
                } else {
                    match b
                        .spec
                        .when
                        .as_deref()
                        .map(|w| WhenExpr::new(w)?.eval(identity))
                    {
                        None | Some(Ok(true)) => MatchOutcome::Matched,
                        Some(Ok(false)) => MatchOutcome::WhenFalse,
                        Some(Err(message)) => MatchOutcome::WhenError { message },
                    }
                };
                if outcome == MatchOutcome::Matched {
                    grant = std::mem::take(&mut grant).join(&b.spec.grant);
                }
                BindingMatch {
                    binding: b.id,
                    name: b.name.clone(),
                    outcome,
                }
            })
            .collect();
        Self {
            default_applied,
            matches,
            grant,
        }
    }
}

/// Quotes `s` as one POSIX shell word: `it's` becomes `'it'\''s'`.
pub fn shell_quote(s: String) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn fromjson(s: String) -> Result<Jinja, JinjaError> {
    let v: Value = serde_json::from_str(&s)
        .map_err(|e| JinjaError::new(ErrorKind::InvalidOperation, format!("not JSON: {e}")))?;
    Ok(Jinja::from(Serde(v)))
}

/// Calls `f` on every templated string leaf of a serialized `CreateJob`, with its JSON pointer.
/// Task ids and task `depends_on` stay literal; object keys (env var names) are never visited.
fn walk_strings<E>(
    v: &mut Value,
    path: &mut Vec<String>,
    f: &mut impl FnMut(&str, &mut String) -> Result<(), E>,
) -> Result<(), E> {
    match v {
        Value::String(s) if !is_literal(path) => f(&pointer(path), s),
        Value::Array(items) => {
            for (i, item) in items.iter_mut().enumerate() {
                path.push(i.to_string());
                let r = walk_strings(item, path, f);
                path.pop();
                r?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, item) in map.iter_mut() {
                path.push(k.clone());
                let r = walk_strings(item, path, f);
                path.pop();
                r?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn is_literal(path: &[String]) -> bool {
    matches!(
        path.iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice(),
        ["tasks", _, "id"] | ["tasks", _, "depends_on", _]
    )
}

fn pointer(path: &[String]) -> String {
    path.iter()
        .map(|p| format!("/{}", p.replace('~', "~0").replace('/', "~1")))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::webhook::Verify;

    fn hook(job: Value, when: Option<&str>) -> Webhook {
        Webhook {
            job: serde_json::from_value(job).unwrap(),
            when: when.map(str::to_string),
            verify: Verify::None,
            body_format: BodyFormat::Auto,
            secret_set_at: None,
        }
    }

    fn ctx(body: Value) -> HookContext {
        HookContext {
            body,
            query: BTreeMap::from([("env".into(), "prod".into())]),
            headers: BTreeMap::from([("x-github-event".into(), "push".into())]),
            webhook: HookInfo {
                id: WebhookId(5),
                name: "gh".into(),
            },
            delivery: DeliveryInfo {
                id: DeliveryId(9),
                received_at: "2026-11-27T00:00:00Z".parse().unwrap(),
            },
        }
    }

    fn push_job() -> Value {
        json!({
            "name": "build {{ body.ref | replace('refs/heads/', '') }}",
            "tasks": [
                {"id": "checkout", "cmds": ["git checkout {{ body.after | sh }}"],
                 "env_vars": {"REF": "{{ body.ref }}", "ENV": "{{ query.env }}"}},
                {"id": "test", "cmds": ["cargo test"], "depends_on": ["checkout"]}
            ],
            "runner_selector": {"kind": "exact", "key": "os", "value": "{{ 'linux' }}"},
        })
    }

    #[test]
    fn renders_string_leaves() {
        let t = WebhookTemplate::new(&hook(push_job(), None)).unwrap();
        let job = t
            .render(&ctx(json!({"ref": "refs/heads/main", "after": "abc"})))
            .unwrap()
            .unwrap();
        assert_eq!(job.name.as_deref(), Some("build main"));
        assert_eq!(job.tasks[0].cmds, ["git checkout 'abc'"]);
        assert_eq!(job.tasks[0].env_vars["REF"], "refs/heads/main");
        assert_eq!(job.tasks[0].env_vars["ENV"], "prod");
        assert_eq!(job.tasks[1].depends_on[0].as_str(), "checkout");
        assert_eq!(
            job.runner_selector,
            crate::RunnerSelector::exact("os", "linux")
        );
    }

    #[test]
    fn shell_quote_survives_hostile_input() {
        assert_eq!(shell_quote("plain".into()), "'plain'");
        assert_eq!(shell_quote("it's".into()), r"'it'\''s'");
        assert_eq!(shell_quote("$(rm -rf /)".into()), "'$(rm -rf /)'");
        assert_eq!(shell_quote("a\nb".into()), "'a\nb'");
        assert_eq!(shell_quote(String::new()), "''");
    }

    #[test]
    fn a_payload_cannot_add_structure() {
        let t = WebhookTemplate::new(&hook(
            json!({"tasks": [{"id": "a", "cmds": ["echo {{ body.x }}"]}]}),
            None,
        ))
        .unwrap();
        let evil = r#"", "parent": 1, "x": ""#;
        let job = t.render(&ctx(json!({"x": evil}))).unwrap().unwrap();
        assert_eq!(job.parent, None);
        assert_eq!(job.tasks[0].cmds, [format!("echo {evil}")]);
    }

    #[test]
    fn undefined_is_an_error_and_when_filters() {
        let t = WebhookTemplate::new(&hook(push_job(), None)).unwrap();
        let err = t
            .render(&ctx(json!({"ref": "refs/heads/main"})))
            .unwrap_err();
        assert_eq!(err.pointer, "/job/tasks/0/cmds/0");

        let gated = WebhookTemplate::new(&hook(
            push_job(),
            Some("headers['x-github-event'] == 'push' and body.ref == 'refs/heads/main'"),
        ))
        .unwrap();
        let other = ctx(json!({"ref": "refs/heads/dev", "after": "x"}));
        assert_eq!(gated.render(&other).unwrap(), None);
        // `is defined` and `default` guard optional fields.
        let guarded = WebhookTemplate::new(&hook(
            json!({"tasks": [{"id": "a", "cmds": ["echo {{ body.pr | default('none') }}"]}]}),
            Some("body.ref is defined"),
        ))
        .unwrap();
        assert_eq!(guarded.render(&ctx(json!({}))).unwrap(), None);
        let job = guarded.render(&ctx(json!({"ref": "x"}))).unwrap().unwrap();
        assert_eq!(job.tasks[0].cmds, ["echo none"]);
    }

    #[test]
    fn syntax_errors_point_at_their_leaf() {
        let err = WebhookTemplate::new(&hook(
            json!({"tasks": [{"id": "a", "cmds": ["ok", "{{ unclosed"]}]}),
            Some("1 +"),
        ))
        .unwrap_err();
        let paths: Vec<&str> = err.violations.iter().map(|v| v.path.as_str()).collect();
        assert_eq!(paths, ["/job/tasks/0/cmds/1", "/when"]);
        assert!(
            err.violations
                .iter()
                .all(|v| v.code == Code::TemplateSyntax)
        );
    }

    #[test]
    fn task_ids_stay_literal() {
        let t = WebhookTemplate::new(&hook(
            json!({"tasks": [{"id": "a", "cmds": ["true"]}, {"id": "b", "cmds": ["true"], "depends_on": ["a"]}]}),
            None,
        ))
        .unwrap();
        let job = t.render(&ctx(json!(null))).unwrap().unwrap();
        assert_eq!(job.tasks[1].depends_on[0].as_str(), "a");
    }

    #[test]
    fn bodies_parse_by_format() {
        let json = BodyFormat::Auto
            .parse(Some("application/json; charset=utf-8"), br#"{"a":1}"#)
            .unwrap();
        assert_eq!(json, json!({"a": 1}));
        let form = BodyFormat::Auto
            .parse(Some("application/x-www-form-urlencoded"), b"a=1&b=x+y&a=2")
            .unwrap();
        assert_eq!(form, json!({"a": ["1", "2"], "b": "x y"}));
        let text = BodyFormat::Auto.parse(None, b"hello").unwrap();
        assert_eq!(text, json!("hello"));
        let gh = BodyFormat::Auto
            .parse(Some("application/vnd.github+json"), b"{}")
            .unwrap();
        assert_eq!(gh, json!({}));
        assert!(BodyFormat::Json.parse(None, b"{").is_err());
        assert!(BodyFormat::Text.parse(None, &[0xff]).is_err());
        // `fromjson` unwraps GitHub's form-encoded `payload=`.
        let t = WebhookTemplate::new(&hook(
            json!({"tasks": [{"id": "a", "cmds": ["{{ (body.payload | fromjson).ref }}"]}]}),
            None,
        ))
        .unwrap();
        let body = BodyFormat::Form
            .parse(None, b"payload=%7B%22ref%22%3A%22main%22%7D")
            .unwrap();
        let job = t.render(&ctx(body)).unwrap().unwrap();
        assert_eq!(job.tasks[0].cmds, ["main"]);
    }
}

#[cfg(test)]
mod grant_tests {

    use super::*;
    use crate::grant::{Grant, GrantRole, Operation, ResourceKind, Right};
    use crate::identity::{ProviderKind, Subject};
    use crate::ids::{IdentityProviderId, RoleBindingId};

    fn obj<T: crate::Spec>(id: T::Id, name: &str, spec: T) -> Object<T>
    where
        T::Derived: Default,
    {
        Object {
            id,
            name: name.into(),
            version: 1,
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
            derived: Default::default(),
            spec,
        }
    }

    fn binding(id: i64, subject: Subject, when: Option<&str>, grant: Grant) -> Object<RoleBinding> {
        obj(
            RoleBindingId(id),
            &format!("b{id}"),
            RoleBinding {
                provider: Ref::Id(IdentityProviderId(1)),
                subject,
                when: when.map(str::to_owned),
                grant,
                description: None,
            },
        )
    }

    #[test]
    fn resolves_default_plus_matching_bindings() {
        let read = Grant {
            role: None,
            rights: vec![Right {
                op: Operation::Read,
                resource: ResourceKind::Job,
                name: None,
            }],
        };
        let user = Grant {
            role: Some(GrantRole::User),
            rights: vec![],
        };
        let admin = Grant {
            role: Some(GrantRole::Admin),
            rights: vec![],
        };
        let provider = obj(
            IdentityProviderId(1),
            "gh",
            IdentityProvider {
                kind: ProviderKind::Github { api_url: None },
                display_name: "GitHub".into(),
                client_id: "c".into(),
                enabled: true,
                default_grant: Some(read.clone()),
                extra_scopes: vec![],
                secret_set_at: None,
            },
        );
        let group = |g: &str| Subject::Group { id: g.into() };
        let bindings = [
            binding(3, group("metor-io/core"), Some("name != 'bot'"), admin),
            binding(1, group("metor-io"), None, user),
            binding(2, group("other"), None, Grant::default()),
            binding(
                4,
                group("metor-io"),
                Some("claims.nope.deeper"),
                Grant::default(),
            ),
        ];
        let who = Identity {
            subject: "1".into(),
            email: None,
            name: "ada".into(),
            groups: vec!["metor-io".into(), "metor-io/core".into()],
            claims: serde_json::json!({}),
        };
        let r = GrantResolution::resolve(&provider, &bindings, &who);
        assert!(r.default_applied);
        let outcomes: Vec<_> = r
            .matches
            .iter()
            .map(|m| (m.binding.0, &m.outcome))
            .collect();
        assert_eq!(outcomes[0], (1, &MatchOutcome::Matched));
        assert_eq!(outcomes[1], (2, &MatchOutcome::SubjectMismatch));
        assert_eq!(outcomes[2], (3, &MatchOutcome::Matched));
        assert!(matches!(outcomes[3], (4, MatchOutcome::WhenError { .. })));
        assert_eq!(r.grant.role, Some(GrantRole::Admin));
        assert_eq!(r.grant.rights, read.rights);

        let bot = Identity {
            name: "bot".into(),
            ..who
        };
        let r = GrantResolution::resolve(&provider, &bindings, &bot);
        assert_eq!(r.matches[2].outcome, MatchOutcome::WhenFalse);
        assert_eq!(r.grant.role, Some(GrantRole::User));
    }
}
