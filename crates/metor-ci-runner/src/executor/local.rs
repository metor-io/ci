//! The local executor: tasks run as `bash` process groups on this host.
//!
//! ```text
//! {work_dir}/jobs/{job_id}/                      workspace: cwd + METOR_CI_WORKDIR
//! {work_dir}/meta/{job_id}/scripts/{task}.sh
//! {work_dir}/meta/{job_id}/pids/{task}.pgid crash recovery
//! ```

use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use bytes::Bytes;
use metor_ci_types::JobId;
use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::{
    Executor, ExitOutcome, JobContext, JobEnv, OutputChunk, OutputStream, RecoveryReport,
    StopSignal, TaskHandle, TaskSpec,
};
use crate::error::ExecError;

/// How long readers keep waiting for output after the process group was killed; only time
/// spent waiting on the pipe counts, not time blocked on log backpressure.
const DRAIN_BUDGET: Duration = Duration::from_secs(5);
const READ_BUF: usize = 64 * 1024;

/// Runs tasks as local process groups under `work_dir`.
#[derive(Clone, Debug)]
pub struct LocalExecutor {
    pub work_dir: PathBuf,
    pub bash_path: String,
    /// Workspaces of unsuccessful jobs kept beyond this count are deleted, oldest first.
    pub max_kept_work_dirs: usize,
}

impl LocalExecutor {
    /// From a finalized [`RunnerConfig`](crate::RunnerConfig).
    pub fn from_config(cfg: &crate::RunnerConfig) -> Self {
        Self {
            work_dir: cfg.work_dir(),
            bash_path: cfg.bash_path.clone(),
            max_kept_work_dirs: cfg.max_kept_work_dirs,
        }
    }
}

impl Executor for LocalExecutor {
    type Env = LocalEnv;

    fn kind(&self) -> &'static str {
        "local"
    }

    fn detect_metadata(&self) -> BTreeMap<String, serde_json::Value> {
        BTreeMap::new()
    }

    async fn recover(&self) -> Result<RecoveryReport, ExecError> {
        let (work_dir, kept) = (self.work_dir.clone(), self.max_kept_work_dirs);
        tokio::task::spawn_blocking(move || recover_blocking(&work_dir, kept))
            .await
            .map_err(|e| ExecError::Recover(e.to_string()))?
            .map_err(|e| ExecError::Recover(e.to_string()))
    }

    async fn prepare(&self, job: &JobContext) -> Result<Self::Env, ExecError> {
        let id = job.job_id;
        for d in ["jobs", "meta"] {
            tokio::fs::create_dir_all(self.work_dir.join(d))
                .await
                .map_err(|e| {
                    ExecError::WorkDir(format!("{}: {e}", self.work_dir.join(d).display()))
                })?;
        }
        let ws = self.work_dir.join("jobs").join(id.to_string());
        let meta = self.work_dir.join("meta").join(id.to_string());
        let prep = |p: &Path, e: io::Error| ExecError::Prepare(format!("{}: {e}", p.display()));
        // A leftover from an earlier attempt would break `git clone .`.
        for d in [&ws, &meta] {
            match tokio::fs::remove_dir_all(d).await {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(prep(d, e)),
                _ => {}
            }
        }
        // Create `meta/{id}` before `jobs/{id}` so concurrent `gc_work_dirs` sees the job as
        // active and cannot remove its workspace.
        for d in [meta.join("scripts"), meta.join("pids"), ws.clone()] {
            tokio::fs::create_dir_all(&d)
                .await
                .map_err(|e| prep(&d, e))?;
        }
        Ok(LocalEnv {
            job_id: id,
            workdir: ws.to_string_lossy().into_owned(),
            ws,
            meta,
            work_dir: self.work_dir.clone(),
            bash_path: self.bash_path.clone(),
            max_kept_work_dirs: self.max_kept_work_dirs,
        })
    }
}

/// One job's workspace and metadata dir.
#[derive(Debug)]
pub struct LocalEnv {
    job_id: JobId,
    workdir: String,
    ws: PathBuf,
    meta: PathBuf,
    work_dir: PathBuf,
    bash_path: String,
    max_kept_work_dirs: usize,
}

impl JobEnv for LocalEnv {
    type Task = LocalTask;

    fn workdir(&self) -> &str {
        &self.workdir
    }

    async fn spawn(&self, spec: TaskSpec) -> Result<Self::Task, ExecError> {
        if !metor_ci_types::TaskKey::is_valid(spec.key.as_str()) {
            return Err(ExecError::Spawn(format!(
                "invalid task key {:?}",
                spec.key.as_str()
            )));
        }
        let spawn_err = |what: &str, e: io::Error| ExecError::Spawn(format!("{what}: {e}"));
        let script = self
            .meta
            .join("scripts")
            .join(format!("{}.sh", spec.key.as_str()));
        let mut body = spec.script;
        body.push('\n');
        {
            let script = script.clone();
            tokio::task::spawn_blocking(move || {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o700)
                    .open(&script)?;
                f.write_all(body.as_bytes())
            })
            .await
            .map_err(|e| ExecError::Spawn(e.to_string()))?
            .map_err(|e| spawn_err("writing the script", e))?;
        }

        let mut cmd = Command::new(&self.bash_path);
        cmd.args(["--noprofile", "--norc", "-eo", "pipefail"])
            .arg(&script)
            .current_dir(&self.ws)
            .env_clear()
            .envs(&spec.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        #[cfg(target_os = "linux")]
        {
            let parent = std::process::id();
            // SAFETY: the closure runs in the forked child before exec and only makes
            // async-signal-safe syscalls (prctl, getppid); it neither allocates nor locks.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    // The runner died before prctl took effect.
                    if libc::getppid() as u32 != parent {
                        return Err(io::Error::from_raw_os_error(libc::ESRCH));
                    }
                    Ok(())
                });
            }
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| spawn_err(&format!("running {}", self.bash_path), e))?;
        let pid = child
            .id()
            .and_then(|p| i32::try_from(p).ok())
            .ok_or_else(|| ExecError::Spawn("child has no pid".into()))?;
        let pgid = Pid::from_raw(pid);
        let (kill_tx, kill_rx) = watch::channel(false);
        let mut readers = Vec::with_capacity(2);
        if let Some(out) = child.stdout.take() {
            readers.push(tokio::spawn(read_pipe(
                out,
                OutputStream::Stdout,
                spec.output.clone(),
                kill_rx.clone(),
            )));
        }
        if let Some(err) = child.stderr.take() {
            readers.push(tokio::spawn(read_pipe(
                err,
                OutputStream::Stderr,
                spec.output,
                kill_rx,
            )));
        }
        let mut task = LocalTask {
            pgid,
            child,
            readers,
            kill_tx,
            pgid_file: None,
            status: None,
            outcome: None,
            killed: false,
        };

        let pgid_file = self
            .meta
            .join("pids")
            .join(format!("{}.pgid", spec.key.as_str()));
        if let Err(e) = tokio::fs::write(&pgid_file, pid.to_string()).await {
            // Dropping the task kills its group.
            drop(task);
            return Err(spawn_err("writing the pgid file", e));
        }
        task.pgid_file = Some(pgid_file);
        tracing::debug!(job = %self.job_id, task = spec.key.as_str(), pgid = pid, "task started");
        Ok(task)
    }

    async fn cleanup(self, keep: bool) -> Result<(), ExecError> {
        tokio::task::spawn_blocking(move || -> io::Result<()> {
            remove_dir_if_exists(&self.meta)?;
            if !keep {
                remove_dir_if_exists(&self.ws)?;
            }
            gc_work_dirs(&self.work_dir, self.max_kept_work_dirs)?;
            Ok(())
        })
        .await
        .map_err(|e| ExecError::WorkDir(e.to_string()))?
        .map_err(|e| ExecError::WorkDir(e.to_string()))
    }
}

/// Forwards a pipe into the output channel in chunks of at most 64 KiB. A full channel blocks
/// here (backpressure); a closed one discards so the task never blocks on a dead pipe.
async fn read_pipe(
    mut pipe: impl AsyncRead + Unpin,
    stream: OutputStream,
    tx: mpsc::Sender<OutputChunk>,
    mut kill: watch::Receiver<bool>,
) {
    let mut buf = vec![0u8; READ_BUF];
    let mut budget: Option<Duration> = None;
    let mut open = true;
    loop {
        let read = match budget {
            Some(left) => {
                let start = tokio::time::Instant::now();
                match tokio::time::timeout(left, pipe.read(&mut buf)).await {
                    Ok(r) => {
                        budget = Some(left.saturating_sub(start.elapsed()));
                        r
                    }
                    Err(_) => {
                        tracing::warn!(
                            ?stream,
                            "output pipe still open after the task's group was killed; giving up"
                        );
                        return;
                    }
                }
            }
            None => tokio::select! {
                r = pipe.read(&mut buf) => r,
                _ = kill.wait_for(|k| *k) => {
                    budget = Some(DRAIN_BUDGET);
                    continue;
                }
            },
        };
        match read {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                if open
                    && tx
                        .send(OutputChunk {
                            stream,
                            bytes: Bytes::copy_from_slice(&buf[..n]),
                        })
                        .await
                        .is_err()
                {
                    open = false;
                }
            }
        }
    }
}

/// A running task: the `bash` process group leader plus its output readers.
#[derive(Debug)]
pub struct LocalTask {
    pgid: Pid,
    child: Child,
    readers: Vec<JoinHandle<()>>,
    kill_tx: watch::Sender<bool>,
    pgid_file: Option<PathBuf>,
    status: Option<ExitStatus>,
    outcome: Option<ExitOutcome>,
    /// The group was SIGKILLed after bash exited; the pgid may be recycled from here on.
    killed: bool,
}

/// `killpg`, treating an already gone group as success.
fn killpg_quiet(pgid: Pid, sig: Signal) -> Result<(), ExecError> {
    match killpg(pgid, sig) {
        Err(e) if !group_gone(e) => Err(ExecError::Io(io::Error::from(e))),
        _ => Ok(()),
    }
}

/// Whether `killpg` failed because nothing in the group is left to signal. Apple kernels
/// answer `EPERM` instead of `ESRCH` for a group whose members are all zombies, which is the
/// moment just after a task's processes were killed and before they're reaped.
fn group_gone(e: Errno) -> bool {
    e == Errno::ESRCH || (cfg!(target_vendor = "apple") && e == Errno::EPERM)
}

impl TaskHandle for LocalTask {
    async fn wait(&mut self) -> Result<ExitOutcome, ExecError> {
        // Every await below is cancel-safe and progress is recorded in `self` right after it.
        if let Some(o) = self.outcome {
            return Ok(o);
        }
        let status = match self.status {
            Some(s) => s,
            None => {
                let s = self
                    .child
                    .wait()
                    .await
                    .map_err(|e| ExecError::Wait(e.to_string()))?;
                self.status = Some(s);
                s
            }
        };
        if !self.killed {
            // Nothing the task left behind may outlive it or hold the pipes open.
            killpg_quiet(self.pgid, Signal::SIGKILL)?;
            self.killed = true;
            self.kill_tx.send_replace(true);
        }
        while let Some(h) = self.readers.last_mut() {
            let _ = h.await;
            self.readers.pop();
        }
        if let Some(f) = self.pgid_file.take() {
            match tokio::fs::remove_file(&f).await {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    tracing::warn!(file = %f.display(), error = %e, "removing pgid file")
                }
                _ => {}
            }
        }
        let outcome = match (status.code(), status.signal()) {
            (Some(c), _) => ExitOutcome::Exited(c),
            (None, Some(s)) => ExitOutcome::Signaled(s),
            (None, None) => {
                return Err(ExecError::Wait(format!("unexpected exit status {status}")));
            }
        };
        self.outcome = Some(outcome);
        Ok(outcome)
    }

    async fn signal(&self, sig: StopSignal) -> Result<(), ExecError> {
        if self.killed {
            return Ok(());
        }
        killpg_quiet(
            self.pgid,
            match sig {
                StopSignal::Terminate => Signal::SIGTERM,
                StopSignal::Kill => Signal::SIGKILL,
            },
        )
    }
}

impl Drop for LocalTask {
    fn drop(&mut self) {
        if !self.killed {
            let _ = killpg(self.pgid, Signal::SIGKILL);
        }
        for h in &self.readers {
            h.abort();
        }
        if let Some(f) = &self.pgid_file {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// `remove_dir_all`, treating a missing dir as success.
fn remove_dir_if_exists(p: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Deletes the oldest workspaces (by mtime) beyond `max_kept`, skipping active jobs (those with
/// a `meta/{id}` dir). Returns how many were deleted.
fn gc_work_dirs(work_dir: &Path, max_kept: usize) -> io::Result<usize> {
    let jobs = work_dir.join("jobs");
    let entries = match std::fs::read_dir(&jobs) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut kept = Vec::new();
    for e in entries {
        let e = e?;
        let md = e.metadata()?;
        if md.is_dir() && !work_dir.join("meta").join(e.file_name()).exists() {
            kept.push((md.modified()?, e.path()));
        }
    }
    kept.sort_by_key(|k| std::cmp::Reverse(k.0));
    let old = kept.get(max_kept..).unwrap_or_default();
    for (_, p) in old {
        remove_dir_if_exists(p)?;
    }
    Ok(old.len())
}

/// Whether a live process in group `pgid` carries `METOR_CI_JOB_ID=<job>`, so a recycled pgid
/// is never killed. The leader is checked first; it may already be gone after a crash
/// (PDEATHSIG) while its children remain.
#[cfg(target_os = "linux")]
fn group_belongs_to(pgid: i32, job: &str) -> bool {
    let needle = format!("METOR_CI_JOB_ID={job}");
    let has = |pid: &str| {
        std::fs::read(format!("/proc/{pid}/environ"))
            .is_ok_and(|env| env.split(|&b| b == 0).any(|v| v == needle.as_bytes()))
    };
    if has(&pgid.to_string()) {
        return true;
    }
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return false;
    };
    procs.flatten().any(|p| {
        let name = p.file_name();
        let Some(pid) = name
            .to_str()
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        else {
            return false;
        };
        let in_group = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                // Fields after the parenthesized comm: state ppid pgrp ...
                let rest = &stat[stat.rfind(')')? + 1..];
                rest.split_whitespace().nth(2)?.parse::<i32>().ok()
            })
            == Some(pgid);
        in_group && has(pid)
    })
}

/// Whether a live process in group `pgid` carries `METOR_CI_JOB_ID=<job>`: macOS lists the
/// group's members with libproc and reads each one's environment with `KERN_PROCARGS2`.
#[cfg(target_os = "macos")]
fn group_belongs_to(pgid: i32, job: &str) -> bool {
    let needle = format!("METOR_CI_JOB_ID={job}");
    group_members(pgid).into_iter().any(|pid| {
        process_args(pid)
            .is_some_and(|args| args.split(|&b| b == 0).any(|v| v == needle.as_bytes()))
    })
}

/// The pids in process group `pgid`.
#[cfg(target_os = "macos")]
fn group_members(pgid: i32) -> Vec<i32> {
    let mut pids = vec![0 as libc::pid_t; 1024];
    let bytes = i32::try_from(std::mem::size_of_val(pids.as_slice())).unwrap_or(i32::MAX);
    // SAFETY: the buffer is valid for writes of `bytes` bytes, and the call writes at most that.
    let n = unsafe { libc::proc_listpgrppids(pgid, pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(usize::try_from(n).unwrap_or(0));
    pids.retain(|&p| p > 0);
    pids
}

/// Process `pid`'s argument count, executable path, arguments and environment, separated by
/// NULs, as `KERN_PROCARGS2` returns them. `None` for a process this user can't read.
#[cfg(target_os = "macos")]
fn process_args(pid: i32) -> Option<Vec<u8>> {
    let mut argmax: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: `mib` names two levels and `argmax` is valid for `size` bytes.
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut argmax).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 || argmax <= 0 {
        return None;
    }
    let mut buf = vec![0u8; usize::try_from(argmax).ok()?];
    let mut size = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: `mib` names three levels and `buf` is valid for `size` bytes.
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 {
        return None;
    }
    buf.truncate(size);
    Some(buf)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn group_belongs_to(_pgid: i32, _job: &str) -> bool {
    false
}

/// Kills every leftover task group whose pgid file still names a live process of its job,
/// removes `meta/*` and applies workspace retention.
fn recover_blocking(work_dir: &Path, max_kept: usize) -> io::Result<RecoveryReport> {
    let mut report = RecoveryReport::default();
    let meta = work_dir.join("meta");
    let entries: Vec<_> = match std::fs::read_dir(&meta) {
        Ok(e) => e
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    for job in &entries {
        let job_id = job.file_name().to_string_lossy().into_owned();
        let pids = job.path().join("pids");
        for f in std::fs::read_dir(&pids).into_iter().flatten().flatten() {
            if f.path().extension().is_none_or(|e| e != "pgid") {
                continue;
            }
            let Some(pgid) = std::fs::read_to_string(f.path())
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
                .filter(|&p| p > 1)
            else {
                continue;
            };
            if !group_belongs_to(pgid, &job_id) {
                tracing::debug!(
                    pgid,
                    job = job_id,
                    "leftover pgid no longer belongs to the job; skipping"
                );
                continue;
            }
            match killpg(Pid::from_raw(pgid), Signal::SIGKILL) {
                Ok(()) => {
                    tracing::info!(pgid, job = job_id, "killed leftover task process group");
                    report.killed_groups += 1;
                }
                Err(e) if group_gone(e) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    for job in &entries {
        remove_dir_if_exists(&job.path())?;
        report.removed_dirs += 1;
    }
    report.removed_dirs += gc_work_dirs(work_dir, max_kept)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;

    use metor_ci_types::TaskKey;

    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        exec: LocalExecutor,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let exec = LocalExecutor {
            work_dir: dir.path().join("work"),
            bash_path: "bash".into(),
            max_kept_work_dirs: 10,
        };
        Fixture { _dir: dir, exec }
    }

    fn ctx(id: i64) -> JobContext {
        JobContext {
            job_id: JobId(id),
            name: format!("job-{id}"),
            task_keys: vec![],
        }
    }

    fn base_env(job: i64) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert("PATH".into(), std::env::var("PATH").unwrap_or_default());
        env.insert("METOR_CI_JOB_ID".into(), job.to_string());
        env
    }

    struct Run {
        outcome: ExitOutcome,
        stdout: String,
        stderr: String,
    }

    async fn spawn(
        env: &LocalEnv,
        key: &str,
        script: &str,
        extra: &[(&str, &str)],
    ) -> (LocalTask, JoinHandle<(String, String)>) {
        let (tx, mut rx) = mpsc::channel(64);
        let mut vars = base_env(env.job_id.0);
        vars.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let spec = TaskSpec {
            key: TaskKey::new(key).unwrap(),
            script: script.into(),
            env: vars,
            output: tx,
        };
        let task = env.spawn(spec).await.unwrap();
        let collect = tokio::spawn(async move {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            while let Some(c) = rx.recv().await {
                match c.stream {
                    OutputStream::Stdout => out.extend_from_slice(&c.bytes),
                    OutputStream::Stderr => err.extend_from_slice(&c.bytes),
                }
            }
            (
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        });
        (task, collect)
    }

    async fn run(env: &LocalEnv, script: &str, extra: &[(&str, &str)]) -> Run {
        let (mut task, collect) = spawn(env, "t", script, extra).await;
        let outcome = tokio::time::timeout(Duration::from_secs(20), task.wait())
            .await
            .unwrap()
            .unwrap();
        let (stdout, stderr) = collect.await.unwrap();
        Run {
            outcome,
            stdout,
            stderr,
        }
    }

    /// Dead or a zombie, asked of `ps`, which Linux and macOS both have.
    fn dead(pid: i32) -> bool {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&out.stdout);
        state.trim().is_empty() || state.trim_start().starts_with('Z')
    }

    async fn wait_dead(pid: i32) {
        for _ in 0..200 {
            if dead(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("process {pid} still alive");
    }

    async fn read_pid(path: &Path) -> i32 {
        for _ in 0..500 {
            if let Ok(s) = std::fs::read_to_string(path)
                && let Ok(p) = s.trim().parse()
            {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} never written", path.display());
    }

    #[tokio::test]
    async fn runs_script_with_pipefail() {
        let f = fixture();
        let env = f.exec.prepare(&ctx(1)).await.unwrap();
        let r = run(&env, "false | true\necho unreachable", &[]).await;
        assert_eq!(r.outcome, ExitOutcome::Exited(1));
        assert!(!r.stdout.contains("unreachable"));
        let r = run(&env, "false\necho unreachable", &[]).await;
        assert_eq!(r.outcome, ExitOutcome::Exited(1), "-e");
        assert_eq!(r.stdout, "");
    }

    #[tokio::test]
    async fn cwd_and_env_applied() {
        let f = fixture();
        let env = f.exec.prepare(&ctx(2)).await.unwrap();
        assert!(
            std::fs::read_dir(env.workdir()).unwrap().next().is_none(),
            "workspace starts empty"
        );
        let r = run(
            &env,
            "pwd\necho \"$FOO\"\necho \"${HOME-unset}\"\necho err >&2",
            &[("FOO", "bar")],
        )
        .await;
        assert_eq!(r.outcome, ExitOutcome::Exited(0));
        let ws = std::fs::canonicalize(env.workdir()).unwrap();
        assert_eq!(r.stdout, format!("{}\nbar\nunset\n", ws.display()));
        assert_eq!(r.stderr, "err\n");
    }

    #[tokio::test]
    async fn exit_code_reported() {
        let f = fixture();
        let env = f.exec.prepare(&ctx(3)).await.unwrap();
        assert_eq!(
            run(&env, "exit 7", &[]).await.outcome,
            ExitOutcome::Exited(7)
        );
        assert_eq!(run(&env, "true", &[]).await.outcome, ExitOutcome::Exited(0));
    }

    #[tokio::test]
    async fn signal_reported() {
        let f = fixture();
        let env = f.exec.prepare(&ctx(4)).await.unwrap();
        assert_eq!(
            run(&env, "kill -KILL $$", &[]).await.outcome,
            ExitOutcome::Signaled(9)
        );
        let (mut task, _out) = spawn(&env, "t", "echo started\nsleep 1000", &[]).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        task.signal(StopSignal::Kill).await.unwrap();
        assert_eq!(task.wait().await.unwrap(), ExitOutcome::Signaled(9));
        // Idempotent, and signalling a finished task is fine.
        assert_eq!(task.wait().await.unwrap(), ExitOutcome::Signaled(9));
        task.signal(StopSignal::Terminate).await.unwrap();
    }

    #[tokio::test]
    async fn kill_terminates_grandchildren() {
        let f = fixture();
        let env = f.exec.prepare(&ctx(5)).await.unwrap();
        for i in 0..100 {
            let pidfile = Path::new(env.workdir()).join(format!("gc{i}"));
            let script = format!(
                "bash -c 'sleep 1000 & echo $! > {p}.tmp && mv {p}.tmp {p}; wait' &\nsleep 1000",
                p = pidfile.display()
            );
            let (mut task, out) = spawn(&env, "t", &script, &[]).await;
            let grandchild = read_pid(&pidfile).await;
            task.signal(StopSignal::Terminate).await.unwrap();
            let outcome = tokio::time::timeout(Duration::from_secs(10), task.wait())
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(
                    outcome,
                    ExitOutcome::Signaled(15) | ExitOutcome::Exited(143)
                ),
                "run {i}: {outcome:?}"
            );
            wait_dead(grandchild).await;
            out.await.unwrap();
        }
    }

    #[tokio::test]
    async fn stray_background_killed_on_exit() {
        let f = fixture();
        let env = f.exec.prepare(&ctx(6)).await.unwrap();
        let start = std::time::Instant::now();
        let r = run(&env, "sleep 1000 &\necho $! > bg\necho done", &[]).await;
        assert_eq!(r.outcome, ExitOutcome::Exited(0));
        assert_eq!(r.stdout, "done\n");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the stray held the pipe open"
        );
        wait_dead(read_pid(&Path::new(env.workdir()).join("bg")).await).await;
        assert!(
            std::fs::read_dir(env.meta.join("pids"))
                .unwrap()
                .next()
                .is_none(),
            "pgid file removed"
        );
    }

    #[tokio::test]
    async fn stdin_is_dev_null() {
        let f = fixture();
        let env = f.exec.prepare(&ctx(7)).await.unwrap();
        let script = "[ /dev/stdin -ef /dev/null ] && echo null\ncat\necho eof";
        let r = run(&env, script, &[]).await;
        assert_eq!(r.outcome, ExitOutcome::Exited(0));
        assert_eq!(r.stdout, "null\neof\n");
    }

    #[tokio::test]
    async fn wait_is_cancel_safe() {
        let f = fixture();
        let env = f.exec.prepare(&ctx(8)).await.unwrap();
        let (mut task, out) = spawn(&env, "t", "sleep 0.3\necho hi\nexit 3", &[]).await;
        let mut polls = 0;
        let outcome = loop {
            tokio::select! {
                r = task.wait() => break r.unwrap(),
                () = tokio::time::sleep(Duration::from_millis(7)) => polls += 1,
            }
        };
        assert!(polls > 5);
        assert_eq!(outcome, ExitOutcome::Exited(3));
        assert_eq!(out.await.unwrap().0, "hi\n");
    }

    #[tokio::test]
    async fn recover_kills_leftover_pgid() {
        let f = fixture();
        let work = &f.exec.work_dir;
        let start_group = |job: &str| {
            let mut cmd = std::process::Command::new("bash");
            cmd.args(["-c", "sleep 1000"])
                .env("METOR_CI_JOB_ID", job)
                .process_group(0);
            cmd.spawn().unwrap()
        };
        let mut ours = start_group("11");
        let mut other = start_group("999");
        for (job, child) in [("11", &ours), ("12", &other)] {
            let pids = work.join("meta").join(job).join("pids");
            std::fs::create_dir_all(&pids).unwrap();
            std::fs::write(pids.join("t.pgid"), child.id().to_string()).unwrap();
        }
        std::fs::create_dir_all(work.join("jobs/11")).unwrap();
        let report = f.exec.recover().await.unwrap();
        assert_eq!(report.killed_groups, 1);
        assert_eq!(ours.wait().unwrap().signal(), Some(9));
        assert!(
            other.try_wait().unwrap().is_none(),
            "a recycled pgid of another job is left alone"
        );
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(
            std::fs::read_dir(work.join("meta"))
                .unwrap()
                .next()
                .is_none()
        );
        assert!(
            work.join("jobs/11").exists(),
            "workspaces are kept, subject to retention"
        );
        // Nothing to recover is fine.
        assert_eq!(fixture().exec.recover().await.unwrap().killed_groups, 0);
    }

    #[tokio::test]
    async fn cleanup_respects_keep() {
        let mut f = fixture();
        f.exec.max_kept_work_dirs = 2;
        let keep = f.exec.prepare(&ctx(20)).await.unwrap();
        let ws = PathBuf::from(keep.workdir());
        let meta = keep.meta.clone();
        keep.cleanup(true).await.unwrap();
        assert!(ws.exists() && !meta.exists());
        let gone = f.exec.prepare(&ctx(21)).await.unwrap();
        let ws21 = PathBuf::from(gone.workdir());
        gone.cleanup(false).await.unwrap();
        assert!(!ws21.exists());
        // Retention: the oldest kept workspace beyond the cap goes; active jobs are never touched.
        let active = f.exec.prepare(&ctx(30)).await.unwrap();
        for id in [22, 23] {
            tokio::time::sleep(Duration::from_millis(20)).await;
            f.exec
                .prepare(&ctx(id))
                .await
                .unwrap()
                .cleanup(true)
                .await
                .unwrap();
        }
        assert!(!ws.exists(), "oldest kept dir deleted");
        assert!(
            f.exec.work_dir.join("jobs/22").exists() && f.exec.work_dir.join("jobs/23").exists()
        );
        assert!(Path::new(active.workdir()).exists());
    }
}
