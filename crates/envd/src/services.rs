//! Template services: background daemons envd starts and supervises (issue #64).
//!
//! The controller lists a template's services in [`SERVICES_ENV`] as a JSON
//! array of [`ServiceEntry`]. [`Services::start`] runs before envd binds any
//! listener, so the kubelet's TCP readiness probe on the gRPC port cannot pass
//! until every service's readiness check has: a sandbox is not handed out
//! before, say, `/var/run/docker.sock` exists. A sandbox with no services
//! skips all of this and starts exactly as before.
//!
//! # Start order
//!
//! Services start one at a time, in list order. envd launches a service's
//! first process itself, then waits for its readiness check (if it has one),
//! and only then launches the next service, so a later service can rely on an
//! earlier one (`containerd` before `dockerd`, say). The total startup time is
//! therefore up to the sum of the readiness timeouts. Only after its first
//! launch does a service's supervisor task take over.
//!
//! # Supervision
//!
//! Each service has a task that starts it, waits for it to exit, and starts it
//! again after a backoff (1 s, doubling to 30 s; reset once a run lasted at
//! least 30 s). A daemon that exits is always restarted, whatever its status.
//! Children are spawned through the process-global reaper (see
//! [`crate::process`]), which is the sole `waitpid` caller; each runs in its
//! own process group.
//!
//! # Logs
//!
//! Every output line goes to envd's log (`service` field) and is appended to
//! `<log dir>/<name>.log`, truncated when envd starts. The file is best effort:
//! if it cannot be opened the lines still reach envd's log. It is not rotated.
//!
//! # Shutdown
//!
//! [`Services::stop`] stops the services in reverse start order (the reverse
//! of the list, since they start strictly in list order): `SIGTERM`, then
//! `SIGKILL` to the whole group after [`STOP_GRACE`].
//!
//! Rust note for Python readers: a `tokio::select!` waits on several futures
//! and runs the branch of whichever finishes first, like `asyncio.wait` with
//! `FIRST_COMPLETED`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::user::{resolve_named_user, ResolvedUser, UserError};

/// Env var carrying the JSON list of services. Mirrors
/// `sandbawks_types::ENVD_SERVICES_ENV`; a dev-dependency test pins the two.
pub const SERVICES_ENV: &str = "SANDBAWKS_ENVD_SERVICES";

/// Where service logs go.
pub const LOG_DIR: &str = "/var/tmp/envd/run/services";

/// Readiness timeout when a check names none. Mirrors the CRD docs.
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a stopping service gets after `SIGTERM` before `SIGKILL`.
pub const STOP_GRACE: Duration = Duration::from_secs(10);

const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// A run at least this long counts as healthy and resets the backoff.
const HEALTHY_RUN: Duration = Duration::from_secs(30);
/// How long the log readers get to hit EOF after a service's leader exits.
const READER_DRAIN: Duration = Duration::from_secs(1);
const READY_POLL: Duration = Duration::from_millis(100);

/// One service to run. Mirrors `sandbawks_types::ServiceSpec`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEntry {
    /// Unique name; also the log file's stem.
    pub name: String,
    /// Executable, looked up in `PATH` unless it has a `/`.
    pub command: String,
    /// Arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// User to run as; unset runs as envd.
    #[serde(default)]
    pub user: Option<String>,
    /// Readiness check; unset means ready once started.
    #[serde(default)]
    pub ready: Option<ReadyEntry>,
}

/// A readiness check. Mirrors `sandbawks_types::ServiceReady`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadyEntry {
    /// Unix socket that must accept a connection.
    #[serde(default)]
    pub unix_socket: Option<PathBuf>,
    /// Loopback TCP port that must accept a connection.
    #[serde(default)]
    pub tcp_port: Option<u16>,
    /// Seconds to wait; [`DEFAULT_READY_TIMEOUT`] when unset.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

/// Why services could not be started.
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    /// The env var is not a JSON array of services.
    #[error("{SERVICES_ENV} is not a valid JSON list of services: {0}")]
    Parse(#[from] serde_json::Error),
    /// A service names a user envd cannot run it as.
    #[error("service {name}: cannot run as user {user:?}: {error}")]
    User {
        /// Service name.
        name: String,
        /// Requested user.
        user: String,
        /// Why not.
        error: String,
    },
    /// A readiness check names neither or both of a socket and a port.
    #[error("service {0}: ready needs exactly one of unixSocket and tcpPort")]
    BadReady(String),
    /// A service's first start failed (a missing executable, say).
    #[error("service {name} failed to start: {error}")]
    Spawn {
        /// Service name.
        name: String,
        /// The spawn error.
        error: String,
    },
    /// A service did not pass its readiness check in time.
    #[error("service {name} was not ready after {secs}s ({check})")]
    NotReady {
        /// Service name.
        name: String,
        /// Seconds waited.
        secs: u64,
        /// What was checked.
        check: String,
    },
    /// Startup was cancelled (a shutdown signal arrived) before every service
    /// was ready. The services already started have been stopped.
    #[error("service startup cancelled by a shutdown signal")]
    Cancelled,
}

/// Parse the env var value. Unset or empty means no services.
///
/// # Errors
///
/// [`ServiceError::Parse`] when the value is not a JSON array of services.
pub fn parse_entries(raw: Option<OsString>) -> Result<Vec<ServiceEntry>, ServiceError> {
    let Some(raw) = raw.filter(|v| !v.is_empty()) else {
        return Ok(Vec::new());
    };
    Ok(serde_json::from_slice(raw.as_encoded_bytes())?)
}

/// The running services. Dropping it without [`Services::stop`] leaves the
/// supervisor tasks to die with the runtime and the children to die with envd.
#[derive(Debug, Default)]
pub struct Services {
    running: Vec<Running>,
}

#[derive(Debug)]
struct Running {
    name: String,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Services {
    /// Start every service in [`SERVICES_ENV`] and wait for each readiness
    /// check, logging under [`LOG_DIR`]. Does nothing when the variable is unset.
    ///
    /// # Errors
    ///
    /// See [`Services::start`].
    pub async fn start_from_env() -> Result<Self, ServiceError> {
        Self::start_from_env_until(std::future::pending()).await
    }

    /// [`Services::start_from_env`] that gives up when `cancel` completes.
    ///
    /// # Errors
    ///
    /// See [`Services::start_until`].
    pub async fn start_from_env_until(
        cancel: impl Future<Output = ()>,
    ) -> Result<Self, ServiceError> {
        let entries = parse_entries(std::env::var_os(SERVICES_ENV))?;
        Self::start_until(entries, Path::new(LOG_DIR), cancel).await
    }

    /// Resolve every user, then start the services one at a time in list
    /// order: each service's first process is launched and its readiness check
    /// (if any) has passed before the next service is launched. A failure
    /// stops whatever was started, and the services after it never start.
    ///
    /// # Errors
    ///
    /// [`ServiceError::User`] or [`ServiceError::BadReady`] before anything
    /// starts; [`ServiceError::Spawn`] when a first launch fails;
    /// [`ServiceError::NotReady`] when a check times out.
    pub async fn start(entries: Vec<ServiceEntry>, log_dir: &Path) -> Result<Self, ServiceError> {
        Self::start_until(entries, log_dir, std::future::pending()).await
    }

    /// [`Services::start`] that stops what it started and returns
    /// [`ServiceError::Cancelled`] as soon as `cancel` completes, so a
    /// shutdown signal during a long readiness wait does not leave daemons
    /// running. Readiness waits are also bounded by their own deadline (see
    /// [`ReadyCheck::wait`]).
    ///
    /// # Errors
    ///
    /// As [`Services::start`], plus [`ServiceError::Cancelled`].
    pub async fn start_until(
        entries: Vec<ServiceEntry>,
        log_dir: &Path,
        cancel: impl Future<Output = ()>,
    ) -> Result<Self, ServiceError> {
        Self::start_with_grace(entries, log_dir, cancel, STOP_GRACE).await
    }

    /// [`Services::start_until`] with the `SIGTERM` grace as a parameter, so
    /// tests can exercise the forced stop without waiting [`STOP_GRACE`].
    async fn start_with_grace(
        entries: Vec<ServiceEntry>,
        log_dir: &Path,
        cancel: impl Future<Output = ()>,
        grace: Duration,
    ) -> Result<Self, ServiceError> {
        let mut cancel = std::pin::pin!(cancel);
        let mut services = Self::default();
        if entries.is_empty() {
            return Ok(services);
        }

        // Validate everything first so a typo does not leave daemons running.
        let mut prepared = Vec::with_capacity(entries.len());
        for e in entries {
            let user = match e.user.as_deref() {
                Some(u) => resolve_named_user(u).map_err(|err: UserError| ServiceError::User {
                    name: e.name.clone(),
                    user: u.to_owned(),
                    error: tonic::Status::from(err).message().to_owned(),
                })?,
                None => None,
            };
            let check = e.ready.as_ref().map(ReadyCheck::from_entry).transpose();
            let check = check.map_err(|()| ServiceError::BadReady(e.name.clone()))?;
            prepared.push((e, user, check));
        }

        if let Err(e) = std::fs::create_dir_all(log_dir) {
            tracing::warn!(dir = %log_dir.display(), error = %e, "service log directory unavailable; logging to envd's log only");
        }

        for (entry, user, check) in prepared {
            // A signal that arrived since the last wait must not start one more
            // daemon. (The waits below observe it themselves.)
            if cancel.as_mut().now_or_never().is_some() {
                services.stop().await;
                return Err(ServiceError::Cancelled);
            }
            tracing::info!(service = %entry.name, command = %entry.command, "starting service");
            let log = open_log(log_dir, &entry.name);
            let name = entry.name.clone();
            // The first launch happens here, not in the supervisor task, so it
            // is ordered after the previous service's readiness wait whatever
            // thread the runtime schedules the task on. A service without a
            // readiness check therefore counts as ready only once it started.
            let first = match launch(&entry, user.as_ref(), &log) {
                Ok(first) => first,
                Err(e) => {
                    services.stop().await;
                    return Err(ServiceError::Spawn {
                        name,
                        error: e.to_string(),
                    });
                }
            };
            let (stop, stop_rx) = oneshot::channel();
            let task = tokio::spawn(supervise(entry, user, log, stop_rx, first, grace));
            services.running.push(Running {
                name: name.clone(),
                stop,
                task,
            });

            // Ready before next: the following service is not launched until
            // this one's check has passed.
            let Some(check) = check else { continue };
            let outcome = tokio::select! {
                o = check.wait(&name) => o,
                () = &mut cancel => {
                    services.stop().await;
                    return Err(ServiceError::Cancelled);
                }
            };
            if let Err(e) = outcome {
                services.stop().await;
                return Err(e);
            }
            tracing::info!(service = %name, "service ready");
        }
        Ok(services)
    }

    /// Stop every service, last started first, each waiting out [`STOP_GRACE`].
    pub async fn stop(self) {
        for r in self.running.into_iter().rev() {
            let _ = r.stop.send(());
            if let Err(e) = r.task.await {
                tracing::error!(service = %r.name, error = %e, "service supervisor panicked");
            } else {
                tracing::info!(service = %r.name, "service stopped");
            }
        }
    }

    /// Names of the running services, in start order.
    pub fn names(&self) -> Vec<&str> {
        self.running.iter().map(|r| r.name.as_str()).collect()
    }
}

/// A validated readiness check.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReadyCheck {
    target: ReadyTarget,
    timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReadyTarget {
    Unix(PathBuf),
    Tcp(u16),
}

impl ReadyCheck {
    fn from_entry(r: &ReadyEntry) -> Result<Self, ()> {
        let target = match (&r.unix_socket, r.tcp_port) {
            (Some(p), None) => ReadyTarget::Unix(p.clone()),
            (None, Some(port)) if port != 0 => ReadyTarget::Tcp(port),
            _ => return Err(()),
        };
        let timeout = r
            .timeout_seconds
            .filter(|t| *t > 0)
            .map_or(DEFAULT_READY_TIMEOUT, Duration::from_secs);
        Ok(Self { target, timeout })
    }

    /// One attempt: does the target accept a connection right now?
    async fn probe(&self) -> bool {
        match &self.target {
            ReadyTarget::Unix(p) => tokio::net::UnixStream::connect(p).await.is_ok(),
            ReadyTarget::Tcp(port) => tokio::net::TcpStream::connect(("127.0.0.1", *port))
                .await
                .is_ok(),
        }
    }

    async fn wait(&self, name: &str) -> Result<(), ServiceError> {
        self.wait_with(name, || self.probe()).await
    }

    /// Poll `probe` until it succeeds or [`Self::timeout`] has passed. Every
    /// probe runs under the time left, so a connect that hangs (a saturated
    /// accept backlog, say) cannot overrun the deadline, and a connection that
    /// would only have completed after it is not accepted.
    async fn wait_with<F, Fut>(&self, name: &str, mut probe: F) -> Result<(), ServiceError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(ServiceError::NotReady {
                    name: name.to_owned(),
                    secs: self.timeout.as_secs(),
                    check: match &self.target {
                        ReadyTarget::Unix(p) => format!("unix socket {}", p.display()),
                        ReadyTarget::Tcp(port) => format!("tcp port {port}"),
                    },
                });
            }
            if let Ok(true) = tokio::time::timeout(remaining, probe()).await {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(READY_POLL.min(remaining)).await;
        }
    }
}

type SharedLog = Option<Arc<Mutex<File>>>;

fn open_log(dir: &Path, name: &str) -> SharedLog {
    let path = dir.join(format!("{name}.log"));
    match OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
    {
        Ok(f) => Some(Arc::new(Mutex::new(f))),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "service log file unavailable");
            None
        }
    }
}

/// Copy `stream` line by line to envd's log and the service's log file.
fn spawn_log_reader<R>(name: String, stream: &'static str, rd: R, log: SharedLog) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut rd = BufReader::new(rd);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match rd.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let line = String::from_utf8_lossy(&buf);
            let line = line.trim_end_matches(['\n', '\r']);
            tracing::info!(service = %name, stream, "{line}");
            if let Some(f) = &log {
                if let Ok(mut f) = f.lock() {
                    let _ = writeln!(f, "[{stream}] {line}");
                }
            }
        }
    })
}

/// A started child: its pid, the status channel and the log readers.
struct Launched {
    pid: u32,
    exit: oneshot::Receiver<std::process::ExitStatus>,
    // Held so tokio neither waits on the pid itself nor reaps it on drop; the
    // process-global reaper is the sole `waitpid` caller.
    _child: tokio::process::Child,
    readers: Vec<JoinHandle<()>>,
}

fn launch(
    entry: &ServiceEntry,
    user: Option<&ResolvedUser>,
    log: &SharedLog,
) -> std::io::Result<Launched> {
    let mut cmd = Command::new(&entry.command);
    if let Some(u) = user {
        u.apply_to_command(&mut cmd);
    }
    cmd.args(&entry.args)
        .envs(entry.env.iter())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let (mut child, pid, exit) = crate::process::spawn_reaped(&mut cmd)?;
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(spawn_log_reader(
            entry.name.clone(),
            "stdout",
            out,
            log.clone(),
        ));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(spawn_log_reader(
            entry.name.clone(),
            "stderr",
            err,
            log.clone(),
        ));
    }
    Ok(Launched {
        pid,
        exit,
        _child: child,
        readers,
    })
}

/// Run `entry` until `stop` fires, restarting it with backoff when it exits.
/// `first` is the process [`Services::start_until`] already launched.
async fn supervise(
    entry: ServiceEntry,
    user: Option<ResolvedUser>,
    log: SharedLog,
    mut stop: oneshot::Receiver<()>,
    first: Launched,
    grace: Duration,
) {
    let mut first = Some(first);
    let mut backoff = BACKOFF_MIN;
    loop {
        let started = Instant::now();
        let launched = match first.take() {
            Some(run) => Ok(run),
            None => launch(&entry, user.as_ref(), &log),
        };
        match launched {
            Ok(mut run) => {
                tokio::select! {
                    status = &mut run.exit => {
                        match status {
                            Ok(s) => tracing::warn!(service = %entry.name, status = %s, "service exited; restarting"),
                            Err(_) => tracing::warn!(service = %entry.name, "service exit status lost; restarting"),
                        }
                        // The leader is gone; any descendant still in its group
                        // (a daemon's helper) is stale, and may hold the log
                        // pipes open. Kill it, then drain the readers, bounded.
                        kill_group(run.pid);
                        drain_readers(run.readers).await;
                    }
                    _ = &mut stop => {
                        terminate(&entry.name, run, grace).await;
                        return;
                    }
                }
            }
            Err(e) => {
                tracing::error!(service = %entry.name, error = %e, "service failed to start; retrying");
            }
        }
        if started.elapsed() >= HEALTHY_RUN {
            backoff = BACKOFF_MIN;
        }
        tokio::select! {
            () = tokio::time::sleep(backoff) => {}
            _ = &mut stop => return,
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// `SIGTERM` the service, then `SIGKILL` its group after `grace`
/// ([`STOP_GRACE`] outside tests).
async fn terminate(name: &str, mut run: Launched, grace: Duration) {
    // `stop` can win the supervisor's select while the leader's exit is also
    // ready. Its pid has then been reaped and may be reused, so only signal a
    // leader whose exit has not been reported. (The reaper can still collect
    // it between this check and `kill`; closing that needs a pidfd.)
    if matches!(
        run.exit.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ) {
        let pid = Pid::from_raw(run.pid as i32);
        let _ = kill(pid, Signal::SIGTERM);
        if tokio::time::timeout(grace, &mut run.exit).await.is_err() {
            tracing::warn!(service = %name, "service ignored SIGTERM; killing its process group");
            // The group still exists (its leader has not been reaped), so the
            // id cannot have been reused.
            let _ = kill(Pid::from_raw(-(run.pid as i32)), Signal::SIGKILL);
            let _ = run.exit.await;
        }
    }
    kill_group(run.pid);
    drain_readers(run.readers).await;
}

/// `SIGKILL` the process group `pgid` led by a service. Its leader has been
/// reaped, but the id stays reserved while any member lives, so it cannot name
/// an unrelated process; with no member left this is a harmless no-op.
fn kill_group(pgid: u32) {
    let _ = kill(Pid::from_raw(-(pgid as i32)), Signal::SIGKILL);
}

/// Wait up to [`READER_DRAIN`] for the log readers to reach EOF, then abort
/// them, so a descendant holding a pipe cannot stall restart or shutdown.
async fn drain_readers(readers: Vec<JoinHandle<()>>) {
    // One shared deadline for both readers, so the drain is at most
    // READER_DRAIN whatever the number of pipes.
    let aborts: Vec<_> = readers.iter().map(JoinHandle::abort_handle).collect();
    if tokio::time::timeout(READER_DRAIN, futures::future::join_all(readers))
        .await
        .is_err()
    {
        for a in aborts {
            a.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(name: &str, script: &str) -> ServiceEntry {
        ServiceEntry {
            name: name.into(),
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: BTreeMap::new(),
            user: None,
            ready: None,
        }
    }

    #[test]
    fn parses_the_controller_json() {
        let json = r#"[{"name":"dockerd","command":"dockerd","args":["--host=unix:///var/run/docker.sock"],
            "env":{"A":"b"},"user":"root","ready":{"unixSocket":"/var/run/docker.sock","timeoutSeconds":30}}]"#;
        let e = parse_entries(Some(json.into())).expect("parses");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].user.as_deref(), Some("root"));
        let r = e[0].ready.as_ref().expect("ready");
        assert_eq!(
            r.unix_socket.as_deref(),
            Some(Path::new("/var/run/docker.sock"))
        );
        assert_eq!(r.timeout_seconds, Some(30));
        assert!(parse_entries(None).expect("unset").is_empty());
        assert!(parse_entries(Some("".into())).expect("empty").is_empty());
        assert!(parse_entries(Some("{}".into())).is_err());
    }

    /// envd mirrors the controller's constants and JSON shape; it cannot depend
    /// on the kube-heavy types crate at runtime, so pin them here.
    #[test]
    fn matches_the_controllers_definitions() {
        use sandbawks_types::{ServiceReady, ServiceSpec};

        assert_eq!(SERVICES_ENV, sandbawks_types::ENVD_SERVICES_ENV);
        assert_eq!(
            crate::user::DEFAULT_USER_ENV,
            sandbawks_types::ENVD_DEFAULT_USER_ENV
        );
        let spec = ServiceSpec {
            name: "dockerd".into(),
            command: "dockerd".into(),
            args: vec!["--group=docker".into()],
            env: BTreeMap::from([("K".to_owned(), "V".to_owned())]),
            user: Some("root".into()),
            ready: Some(ServiceReady {
                unix_socket: Some("/var/run/docker.sock".into()),
                tcp_port: None,
                timeout_seconds: Some(90),
            }),
        };
        let json = serde_json::to_string(&[spec]).expect("serializes");
        let parsed = parse_entries(Some(json.into())).expect("envd parses the controller's JSON");
        assert_eq!(parsed[0].name, "dockerd");
        assert_eq!(parsed[0].args, ["--group=docker"]);
        assert_eq!(parsed[0].env["K"], "V");
        assert_eq!(parsed[0].user.as_deref(), Some("root"));
        let r = parsed[0].ready.as_ref().expect("ready");
        assert_eq!(
            r.unix_socket.as_deref(),
            Some(Path::new("/var/run/docker.sock"))
        );
        assert_eq!(r.timeout_seconds, Some(90));
    }

    #[test]
    fn stop_grace_matches_the_controllers_pod_grace() {
        assert_eq!(
            STOP_GRACE.as_secs() as i64,
            sandbawks_types::SERVICE_STOP_GRACE_SECS
        );
    }

    #[test]
    fn ready_check_needs_exactly_one_target() {
        let r = |u: Option<&str>, p: Option<u16>| ReadyEntry {
            unix_socket: u.map(PathBuf::from),
            tcp_port: p,
            timeout_seconds: None,
        };
        assert!(ReadyCheck::from_entry(&r(Some("/a"), None)).is_ok());
        assert!(ReadyCheck::from_entry(&r(None, Some(80))).is_ok());
        assert!(ReadyCheck::from_entry(&r(None, None)).is_err());
        assert!(ReadyCheck::from_entry(&r(Some("/a"), Some(80))).is_err());
        assert!(ReadyCheck::from_entry(&r(None, Some(0))).is_err());
    }

    #[tokio::test]
    async fn no_services_is_a_no_op() {
        let dir = tempfile::tempdir().expect("tmp");
        let s = Services::start(Vec::new(), dir.path())
            .await
            .expect("start");
        assert!(s.names().is_empty());
        s.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn runs_logs_and_stops_a_service() {
        let dir = tempfile::tempdir().expect("tmp");
        // Stand in for the daemon's socket: the check only needs it to accept.
        let sock = dir.path().join("svc.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        let mut e = sh("sock", "echo hello-from-service; exec sleep 60");
        e.ready = Some(ReadyEntry {
            unix_socket: Some(sock),
            tcp_port: None,
            timeout_seconds: Some(20),
        });
        let s = Services::start(vec![e], dir.path()).await.expect("ready");
        assert_eq!(s.names(), ["sock"]);
        // The service is ready as soon as the stand-in socket accepts, so wait
        // for the shell to have printed before stopping it.
        let path = dir.path().join("sock.log");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let log = std::fs::read_to_string(&path).unwrap_or_default();
            if log.contains("[stdout] hello-from-service") {
                break;
            }
            assert!(Instant::now() < deadline, "no service output: {log:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        s.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restarts_an_exited_service() {
        let dir = tempfile::tempdir().expect("tmp");
        let counter = dir.path().join("runs");
        // Each run appends a line, then exits.
        let e = sh("flaky", &format!("echo x >> {}", counter.display()));
        let s = Services::start(vec![e], dir.path()).await.expect("start");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let runs = std::fs::read_to_string(&counter).map_or(0, |t| t.lines().count());
            if runs >= 2 {
                break;
            }
            assert!(Instant::now() < deadline, "service was not restarted");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        s.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_service_that_never_gets_ready_fails_startup_and_is_stopped() {
        let dir = tempfile::tempdir().expect("tmp");
        let pidfile = dir.path().join("pid");
        let mut e = sh(
            "idle",
            &format!("echo $$ > {}; exec sleep 60", pidfile.display()),
        );
        e.ready = Some(ReadyEntry {
            unix_socket: Some(dir.path().join("never.sock")),
            tcp_port: None,
            timeout_seconds: Some(1),
        });
        let err = Services::start(vec![e], dir.path())
            .await
            .expect_err("times out");
        assert!(matches!(err, ServiceError::NotReady { .. }), "{err}");
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .expect("pid")
            .trim()
            .parse()
            .expect("number");
        // The reaper collects the child shortly after SIGTERM.
        let deadline = Instant::now() + Duration::from_secs(5);
        while kill(Pid::from_raw(pid), None).is_ok() {
            assert!(Instant::now() < deadline, "service still running");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn an_unknown_user_fails_before_anything_starts() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut e = sh("x", "exit 0");
        e.user = Some("no-such-user-xyz".into());
        let err = Services::start(vec![e], dir.path())
            .await
            .expect_err("user");
        assert!(matches!(err, ServiceError::User { .. }), "{err}");
    }

    /// A service with no readiness check must still have started.
    #[tokio::test]
    async fn a_missing_executable_fails_startup_without_a_ready_check() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut e = sh("ghost", "");
        e.command = "/nonexistent/sandbawks-test-binary".into();
        let err = Services::start(vec![sh("ok", "exec sleep 60"), e], dir.path())
            .await
            .expect_err("spawn fails");
        assert!(
            matches!(&err, ServiceError::Spawn { name, .. } if name == "ghost"),
            "{err}"
        );
    }

    /// Wait (real time) until `path` exists.
    async fn wait_for_file(path: &Path, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            assert!(Instant::now() < deadline, "{what} did not run");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn marker_service(name: &str, marker: &Path) -> ServiceEntry {
        sh(
            name,
            &format!("echo $$ > {}; exec sleep 60", marker.display()),
        )
    }

    /// Start order is ready-before-next: while the first service's check has
    /// not passed, the second is not launched at all. Without the barrier the
    /// second service's supervisor would launch it at once and its marker
    /// would appear within the second this test waits.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_later_service_starts_only_after_the_earlier_one_is_ready() {
        let dir = tempfile::tempdir().expect("tmp");
        let sock = dir.path().join("first.sock");
        let first_ran = dir.path().join("first.ran");
        let second_ran = dir.path().join("second.ran");
        let mut first = marker_service("first", &first_ran);
        first.ready = Some(ReadyEntry {
            unix_socket: Some(sock.clone()),
            tcp_port: None,
            timeout_seconds: Some(60),
        });
        let second = marker_service("second", &second_ran);
        let log_dir = dir.path().to_owned();
        let start =
            tokio::spawn(async move { Services::start(vec![first, second], &log_dir).await });

        wait_for_file(&first_ran, "first service").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            !second_ran.exists(),
            "second service launched before the first was ready"
        );
        assert!(!start.is_finished(), "startup finished while not ready");

        // Make the first service ready; only now may the second start.
        let _listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        let s = start.await.expect("join").expect("ready");
        assert_eq!(s.names(), ["first", "second"]);
        wait_for_file(&second_ran, "second service").await;
        s.stop().await;
    }

    /// A service that never gets ready fails startup before any later service
    /// is launched.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_failed_readiness_check_keeps_later_services_from_starting() {
        let dir = tempfile::tempdir().expect("tmp");
        let first_ran = dir.path().join("first.ran");
        let second_ran = dir.path().join("second.ran");
        let mut first = marker_service("first", &first_ran);
        first.ready = Some(ReadyEntry {
            unix_socket: Some(dir.path().join("never.sock")),
            tcp_port: None,
            timeout_seconds: Some(1),
        });
        let second = marker_service("second", &second_ran);
        let err = Services::start(vec![first, second], dir.path())
            .await
            .expect_err("times out");
        assert!(
            matches!(&err, ServiceError::NotReady { name, .. } if name == "first"),
            "{err}"
        );
        assert!(first_ran.exists(), "first service never ran");
        assert!(!second_ran.exists(), "second service was launched");
    }

    /// A cancellation that has already happened starts nothing.
    #[tokio::test]
    async fn an_already_cancelled_startup_launches_nothing() {
        let dir = tempfile::tempdir().expect("tmp");
        let ran = dir.path().join("ran");
        let err = Services::start_until(
            vec![marker_service("svc", &ran)],
            dir.path(),
            std::future::ready(()),
        )
        .await
        .expect_err("cancelled");
        assert!(matches!(err, ServiceError::Cancelled), "{err}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!ran.exists(), "service was launched after cancellation");
    }

    /// True once `pid` is gone or only a zombie awaiting its reaper.
    fn gone(pid: i32) -> bool {
        if kill(Pid::from_raw(pid), None).is_err() {
            return true;
        }
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| {
            s.rsplit(')')
                .next()
                .is_some_and(|r| r.trim_start().starts_with('Z'))
        })
    }

    /// A daemon that ignores `SIGTERM` is killed, with everything in its
    /// process group, once the grace runs out, and `stop()` still returns.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_service_ignoring_sigterm_is_killed_with_its_group_after_the_grace() {
        const GRACE: Duration = Duration::from_millis(500);
        let dir = tempfile::tempdir().expect("tmp");
        let pids = dir.path().join("pids");
        // The marker is written after the trap is installed, so its presence
        // proves the leader ignores SIGTERM. The background `sleep` stays in
        // the leader's process group.
        let e = sh(
            "stubborn",
            &format!(
                "trap '' TERM; sleep 3600 & echo \"$$ $!\" > {p}.tmp && mv {p}.tmp {p}; wait",
                p = pids.display()
            ),
        );
        let s = Services::start_with_grace(vec![e], dir.path(), std::future::pending(), GRACE)
            .await
            .expect("start");
        wait_for_file(&pids, "stubborn service").await;
        let text = std::fs::read_to_string(&pids).expect("pids");
        let ids: Vec<i32> = text
            .split_whitespace()
            .map(|t| t.parse().expect("pid"))
            .collect();
        let [leader, child] = ids[..] else {
            panic!("expected two pids, got {text:?}")
        };
        assert_eq!(
            nix::unistd::getpgid(Some(Pid::from_raw(child))).expect("child pgid"),
            Pid::from_raw(leader),
            "the child is in the leader's group"
        );

        let started = Instant::now();
        tokio::time::timeout(GRACE + READER_DRAIN + Duration::from_secs(5), s.stop())
            .await
            .expect("stop is bounded by the grace");
        let took = started.elapsed();
        // It had to wait out the grace: SIGTERM alone did not stop it.
        assert!(took >= GRACE, "stopped after {took:?}, before the grace");

        let deadline = Instant::now() + Duration::from_secs(5);
        while !(gone(leader) && gone(child)) {
            assert!(
                Instant::now() < deadline,
                "leader alive: {}, child alive: {}",
                !gone(leader),
                !gone(child)
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A leader that exits while a descendant keeps the log pipes open must
    /// still be restarted, and shutdown must stay bounded.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_descendant_holding_the_pipes_does_not_stall_restart_or_stop() {
        let dir = tempfile::tempdir().expect("tmp");
        let counter = dir.path().join("runs");
        let e = sh(
            "leaky",
            &format!("echo x >> {}; sleep 3600 & exit 1", counter.display()),
        );
        let s = Services::start(vec![e], dir.path()).await.expect("start");
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let runs = std::fs::read_to_string(&counter).map_or(0, |t| t.lines().count());
            if runs >= 2 {
                break;
            }
            assert!(Instant::now() < deadline, "service was not restarted");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::timeout(Duration::from_secs(5), s.stop())
            .await
            .expect("stop is bounded");
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_probe_cannot_overrun_the_readiness_deadline() {
        let check = ReadyCheck {
            target: ReadyTarget::Tcp(1),
            timeout: Duration::from_secs(3),
        };
        let started = tokio::time::Instant::now();
        let err = check
            .wait_with("hung", std::future::pending::<bool>)
            .await
            .expect_err("never ready");
        assert!(matches!(err, ServiceError::NotReady { .. }), "{err}");
        // Virtual time: the deadline, not the (infinite) probe, ended the wait.
        assert!(started.elapsed() <= Duration::from_secs(3) + READY_POLL);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancelling_startup_stops_the_services_already_started() {
        let dir = tempfile::tempdir().expect("tmp");
        let marker = dir.path().join("pid");
        let mut e = sh(
            "never-ready",
            &format!("echo $$ > {}; exec sleep 60", marker.display()),
        );
        e.ready = Some(ReadyEntry {
            unix_socket: Some(dir.path().join("absent.sock")),
            tcp_port: None,
            timeout_seconds: Some(300),
        });
        let (tx, rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(800)).await;
            let _ = tx.send(());
        });
        let started = Instant::now();
        let err = Services::start_until(vec![e], dir.path(), async {
            let _ = rx.await;
        })
        .await
        .expect_err("cancelled");
        assert!(matches!(err, ServiceError::Cancelled), "{err}");
        assert!(started.elapsed() < Duration::from_secs(20), "prompt");
        let pid: i32 = std::fs::read_to_string(&marker)
            .expect("service ran")
            .trim()
            .parse()
            .expect("pid");
        // The daemon is gone: signal 0 fails once it is reaped.
        let deadline = Instant::now() + Duration::from_secs(5);
        while kill(Pid::from_raw(pid), None).is_ok() {
            assert!(Instant::now() < deadline, "daemon still running");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
