//! Job files, `job run` flags, selectors and parent auto-set.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use metor_ci_types::api::{CreateJob, CreateTask, Ref};
use metor_ci_types::validate::validate_job_spec;
use metor_ci_types::{JobId, RunnerSelector, TaskKey};
use miette::{NamedSource, SourceOffset};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::args::{FileFormat, JobRunArgs};
use crate::error::{CliError, Result};

/// Reads a file, or stdin for `-`.
pub fn read_source(path: &str) -> Result<String> {
    if path == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Ok(s)
    } else {
        std::fs::read_to_string(path)
            .map_err(|e| CliError::Usage(format!("cannot read {path}: {e}")))
    }
}

/// Parses a JSON or TOML document. The format is `explicit`, else the extension; stdin (`-`)
/// tries JSON, then TOML.
pub fn parse_doc<T: DeserializeOwned>(
    name: &str,
    text: String,
    explicit: Option<FileFormat>,
) -> Result<T> {
    let ext = Path::new(name).extension().and_then(|e| e.to_str());
    let fmt = match (explicit, ext) {
        (Some(f), _) => f,
        (None, Some("json")) => FileFormat::Json,
        (None, Some("toml")) => FileFormat::Toml,
        (None, _) if name == "-" => {
            let json = parse_as(name, &text, FileFormat::Json);
            if json.is_ok() || text.trim_start().starts_with('{') {
                return json;
            }
            return parse_as(name, &text, FileFormat::Toml).map_err(|e| match e {
                CliError::JobFileParse { .. } if text.trim().is_empty() => {
                    CliError::JobFileFormat("stdin is empty".into())
                }
                e => e,
            });
        }
        (None, _) => {
            return Err(CliError::JobFileFormat(format!(
                "cannot detect format of {name}; use a .json/.toml extension or pass --format"
            )));
        }
    };
    parse_as(name, &text, fmt)
}

fn parse_as<T: DeserializeOwned>(name: &str, text: &str, fmt: FileFormat) -> Result<T> {
    let err = |message: String, span: Option<miette::SourceSpan>| CliError::JobFileParse {
        name: if name == "-" {
            "stdin".into()
        } else {
            name.into()
        },
        message,
        src: Box::new(NamedSource::new(name, text.to_string())),
        span,
    };
    match fmt {
        FileFormat::Json => serde_json::from_str(text).map_err(|e| {
            let off = SourceOffset::from_location(text, e.line(), e.column());
            err(e.to_string(), Some((off.offset(), 0).into()))
        }),
        FileFormat::Toml => {
            toml::from_str(text).map_err(|e| err(e.message().to_string(), e.span().map(Into::into)))
        }
    }
}

/// Reads and parses a `CreateJob` file.
pub fn read_job_file(path: &str, fmt: Option<FileFormat>) -> Result<CreateJob> {
    parse_doc(path, read_source(path)?, fmt)
}

/// The actor-free checks the server would run: tasks, keys and the DAG.
pub fn validate_local(spec: &CreateJob) -> Result<()> {
    let (name, job) = spec.clone().into_parts();
    Ok(validate_job_spec(&name, &job)?)
}

/// Sets `parent` to the ambient job unless the spec has one or `--no-parent`. An optional gate is
/// never a child, so it depends on the ambient job instead, unless it names others (D291).
/// Returns the job it was tied to.
pub fn auto_parent(spec: &mut CreateJob, no_parent: bool, ambient: Option<JobId>) -> Option<JobId> {
    if no_parent || spec.parent.is_some() {
        return None;
    }
    if spec.gate.as_ref().is_some_and(|g| g.optional) {
        if !spec.depends_on.is_empty() {
            return None;
        }
        spec.depends_on.extend(ambient);
    } else {
        spec.parent = ambient;
    }
    ambient
}

/// `KEY=VALUE`.
pub fn parse_kv(s: &str) -> Result<(String, String)> {
    match s.split_once('=') {
        Some((k, v)) if !k.is_empty() => Ok((k.into(), v.into())),
        _ => Err(CliError::BadKv(s.into())),
    }
}

/// `KEY=VALUE`, or a bare `KEY` that takes its value from this process's environment.
pub fn parse_env(s: &str) -> Result<(String, String)> {
    if s.contains('=') {
        return parse_kv(s);
    }
    match std::env::var(s) {
        Ok(v) if !s.is_empty() => Ok((s.into(), v)),
        _ => Err(CliError::Usage(format!(
            "--env {s}: not set in the environment"
        ))),
    }
}

/// Adds `--env` values to every task's `env_vars`, replacing values from the job file.
pub fn apply_env(spec: &mut CreateJob, env: &[String]) -> Result<()> {
    let env = env
        .iter()
        .map(|s| parse_env(s))
        .collect::<Result<Vec<_>>>()?;
    for task in &mut spec.tasks {
        task.env_vars.extend(env.iter().cloned());
    }
    Ok(())
}

/// `key=value` (exact) or `key~value` (contains). Values are JSON when they parse, else strings.
pub fn parse_selector(s: &str) -> Result<RunnerSelector> {
    let i = s
        .find(['=', '~'])
        .ok_or_else(|| CliError::BadSelector(s.into()))?;
    let (key, op, raw) = (&s[..i], &s[i..=i], &s[i + 1..]);
    if key.is_empty() {
        return Err(CliError::BadSelector(s.into()));
    }
    let value = serde_json::from_str::<Value>(raw).unwrap_or_else(|_| Value::String(raw.into()));
    Ok(match op {
        "=" => RunnerSelector::exact(key, value),
        _ => RunnerSelector::contains(key, value),
    })
}

/// The `job run` flags as a job: the main task runs every `-c` line, then the `--` command;
/// each `--task KEY=SHELL` is a parallel task.
///
/// A lone argument after `--` is a shell line, exactly like `-c`. Two or more are a program
/// and its arguments, shell-quoted into one line.
impl TryFrom<&JobRunArgs> for CreateJob {
    type Error = CliError;

    fn try_from(a: &JobRunArgs) -> Result<Self> {
        let env: BTreeMap<String, String> =
            a.env.iter().map(|s| parse_env(s)).collect::<Result<_>>()?;
        let timeout_secs = a.timeout.map(|d| d.as_secs_f64().ceil().max(1.0) as u64);
        let key = |k: &str| TaskKey::new(k).map_err(|e| CliError::Usage(e.to_string()));
        let task = |id: TaskKey, cmds: Vec<String>| CreateTask {
            metadata: Default::default(),
            id,
            name: None,
            env_vars: env.clone(),
            cmds,
            depends_on: Vec::new(),
            timeout_secs,
            allow_failure: false,
            artifacts: Vec::new(),
            junit: Vec::new(),
            state: None,
        };
        let mut tasks = Vec::new();
        let mut main = a.cmds.clone();
        match a.command.as_slice() {
            [] => {}
            [line] => main.push(line.clone()),
            words => main.push(
                shlex::try_join(words.iter().map(String::as_str))
                    .map_err(|e| CliError::Usage(format!("cannot quote the command: {e}")))?,
            ),
        }
        if !main.is_empty() {
            tasks.push(task(key(&a.task_key)?, main));
        }
        for t in &a.tasks {
            let (k, cmd) = parse_kv(t)?;
            tasks.push(task(key(&k)?, vec![cmd]));
        }
        if tasks.is_empty() {
            return Err(CliError::Usage(
                "nothing to run: provide `-- CMD...`, -c, or --task".into(),
            ));
        }
        let mut sels = a
            .selectors
            .iter()
            .map(|s| parse_selector(s))
            .collect::<Result<Vec<_>>>()?;
        let runner_selector = match sels.len() {
            0 => RunnerSelector::default(),
            1 => sels.remove(0),
            _ => RunnerSelector::all(sels),
        };
        Ok(CreateJob {
            gate: None,
            metadata: Default::default(),
            name: a.name.clone(),
            tasks,
            depends_on: a.depends_on.clone(),
            parent: None,
            runner_selector,
            allow_failure: a.allow_failure,
            queue: a.queue.as_deref().map(Ref::parse),
            state: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use metor_ci_types::{Code, Coded};

    const TOML: &str = r#"
name = "ci"
depends_on = [44]
runner_selector = { kind = "all", selectors = [
  { kind = "exact", key = "os", value = "linux" },
  { kind = "contains", key = "tags", value = "gpu" } ] }
[[tasks]]
id = "build"
cmds = ["cargo build --locked"]
env_vars = { RUSTFLAGS = "-D warnings" }
[[tasks]]
id = "test"
depends_on = ["build"]
cmds = ["cargo test"]
timeout_secs = 1800
"#;

    const JSON: &str = r#"{"name":"ci","depends_on":[44],
"runner_selector":{"kind":"all","selectors":[{"kind":"exact","key":"os","value":"linux"},{"kind":"contains","key":"tags","value":"gpu"}]},
"tasks":[{"id":"build","cmds":["cargo build --locked"],"env_vars":{"RUSTFLAGS":"-D warnings"}},
{"id":"test","depends_on":["build"],"cmds":["cargo test"],"timeout_secs":1800}]}"#;

    #[test]
    fn env_flags_fill_every_task() {
        let mut spec: CreateJob = parse_doc("j.toml", TOML.into(), None).unwrap();
        let path = std::env::var("PATH").unwrap();
        apply_env(&mut spec, &["RUSTFLAGS=".into(), "PATH".into()]).unwrap();
        for task in &spec.tasks {
            assert_eq!(
                task.env_vars["RUSTFLAGS"], "",
                "the flag replaces the file's value"
            );
            assert_eq!(
                task.env_vars["PATH"], path,
                "a bare key comes from the environment"
            );
        }
        let unset = "PARSE_ENV_TEST_SURELY_UNSET_VARIABLE";
        assert!(matches!(parse_env(unset), Err(CliError::Usage(_))));
        assert!(matches!(parse_env("=x"), Err(CliError::BadKv(_))));
    }

    #[test]
    fn json_and_toml_agree() {
        let a: CreateJob = parse_doc("j.toml", TOML.into(), None).unwrap();
        let b: CreateJob = parse_doc("j.json", JSON.into(), None).unwrap();
        assert_eq!(a, b);
        let c: CreateJob = parse_doc("-", TOML.into(), None).unwrap();
        let d: CreateJob = parse_doc("-", JSON.into(), None).unwrap();
        assert_eq!(c, d);
        assert_eq!(a, c);
        validate_local(&a).unwrap();
    }

    #[test]
    fn unknown_field_has_span() {
        let e = parse_doc::<CreateJob>(
            "j.toml",
            "bogus = 1\n[[tasks]]\nid='a'\ncmds=['x']\n".into(),
            None,
        )
        .unwrap_err();
        assert_eq!(e.code(), Code::JobFileParse);
        let CliError::JobFileParse { span, message, .. } = &e else {
            panic!("{e:?}")
        };
        assert!(message.contains("bogus"), "{message}");
        assert_eq!(span.map(|s| s.offset()), Some(0));
        let e = parse_doc::<CreateJob>("j.json", "{\"tasks\":[],\n \"nope\":1}".into(), None)
            .unwrap_err();
        let CliError::JobFileParse { span, .. } = &e else {
            panic!("{e:?}")
        };
        assert!(span.unwrap().offset() > 10);
    }

    #[test]
    fn diagnostic_snapshot() {
        let e = parse_doc::<CreateJob>("j.toml", "name = 1\n".into(), None).unwrap_err();
        let mut out = String::new();
        miette::NarratableReportHandler::new()
            .render_report(&mut out, &e)
            .unwrap();
        insta::assert_snapshot!(out);
    }

    #[test]
    fn unknown_extension() {
        let e = parse_doc::<CreateJob>("j.yaml", String::new(), None).unwrap_err();
        assert_eq!(e.code(), Code::JobFileFormat);
    }

    #[test]
    fn local_validation_uses_registry_code() {
        let spec: CreateJob = parse_doc(
            "j.toml",
            "[[tasks]]\nid='a'\ncmds=['x']\ndepends_on=['b']\n[[tasks]]\nid='b'\ncmds=['y']\ndepends_on=['a']\n"
                .into(),
            None,
        )
        .unwrap();
        let e = validate_local(&spec).unwrap_err();
        assert_eq!(e.code(), Code::TaskCycle);
        assert_eq!(e.exit_code(), 2);
    }

    #[test]
    fn selectors() {
        let v = |s: &str| serde_json::to_value(parse_selector(s).unwrap()).unwrap();
        assert_eq!(
            v("os=linux"),
            json!({"kind":"exact","key":"os","value":"linux"})
        );
        assert_eq!(
            v("core_count=8"),
            json!({"kind":"exact","key":"core_count","value":8})
        );
        assert_eq!(
            v("gpu=true"),
            json!({"kind":"exact","key":"gpu","value":true})
        );
        assert_eq!(
            v("tags~gpu"),
            json!({"kind":"contains","key":"tags","value":"gpu"})
        );
        assert_eq!(v(r#"v="8""#), json!({"kind":"exact","key":"v","value":"8"}));
        assert_eq!(
            parse_selector("nope").unwrap_err().code(),
            Code::BadSelector
        );
        assert_eq!(parse_selector("=x").unwrap_err().code(), Code::BadSelector);
    }

    #[test]
    fn kv() {
        assert_eq!(parse_kv("A=b=c").unwrap(), ("A".into(), "b=c".into()));
        assert_eq!(parse_kv("A").unwrap_err().code(), Code::BadKv);
    }

    #[test]
    fn run_builds_spec() {
        let a = JobRunArgs {
            name: Some("gpu".into()),
            cmds: vec!["echo first".into()],
            env: vec!["X=1".into()],
            selectors: vec!["os=linux".into(), "tags~gpu".into()],
            tasks: vec!["fmt=cargo fmt --check".into()],
            timeout: Some(std::time::Duration::from_millis(1500)),
            task_key: "main".into(),
            command: vec!["cargo".into(), "test".into(), "a b".into()],
            ..Default::default()
        };
        let spec = CreateJob::try_from(&a).unwrap();
        let v = serde_json::to_value(&spec).unwrap();
        assert_eq!(
            v,
            json!({
                "name": "gpu",
                "tasks": [
                    {"id":"main","env_vars":{"X":"1"},"cmds":["echo first","cargo test 'a b'"],"timeout_secs":2},
                    {"id":"fmt","env_vars":{"X":"1"},"cmds":["cargo fmt --check"],"timeout_secs":2}
                ],
                "runner_selector": {"kind":"all","selectors":[
                    {"kind":"exact","key":"os","value":"linux"},
                    {"kind":"contains","key":"tags","value":"gpu"}]}
            })
        );
        let empty = JobRunArgs {
            task_key: "main".into(),
            ..Default::default()
        };
        assert_eq!(CreateJob::try_from(&empty).unwrap_err().code(), Code::Usage);
    }

    #[test]
    fn lone_command_argument_is_a_shell_line() {
        let cmds = |command: &[&str]| {
            let a = JobRunArgs {
                task_key: "main".into(),
                command: command.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            };
            CreateJob::try_from(&a).unwrap().tasks.remove(0).cmds
        };
        assert_eq!(cmds(&["echo a; exit 3"]), ["echo a; exit 3"]);
        assert_eq!(cmds(&["echo", "a;", "exit", "3"]), ["echo 'a;' exit 3"]);
        assert_eq!(cmds(&["echo hi"]), ["echo hi"]);
        assert_eq!(cmds(&["echo", "hi"]), ["echo hi"]);
    }

    #[test]
    fn parent_auto_set() {
        let mut s: CreateJob =
            parse_doc("j.toml", "[[tasks]]\nid='a'\ncmds=['x']\n".into(), None).unwrap();
        assert_eq!(auto_parent(&mut s.clone(), true, Some(JobId(4))), None);
        assert_eq!(auto_parent(&mut s, false, Some(JobId(4))), Some(JobId(4)));
        assert_eq!(s.parent, Some(JobId(4)));
        assert_eq!(auto_parent(&mut s, false, Some(JobId(5))), None);
        assert_eq!(s.parent, Some(JobId(4)));

        let gate = "tasks = []\n[gate]\nprogram = ''\noptional = true\n";
        let mut g: CreateJob = parse_doc("g.toml", gate.into(), None).unwrap();
        assert_eq!(auto_parent(&mut g, false, Some(JobId(4))), Some(JobId(4)));
        assert_eq!((g.parent, &g.depends_on[..]), (None, &[JobId(4)][..]));
        assert_eq!(auto_parent(&mut g, false, Some(JobId(5))), None);
    }
}
