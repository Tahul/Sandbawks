//! Root-gated tests for running processes as the requested user (issue #63),
//! driven through [`envd::process::ProcessService`] so the metadata
//! resolution, the pipe and PTY spawn wiring and the slave chown are covered.
//!
//! They need root and a `nobody` account (uid 65534), and skip otherwise.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::time::Duration;

use base64::Engine as _;
use futures::StreamExt;
use tonic::Request;

use envd::process::ProcessService;
use envd::proto::process::process_event::data_event::Output as DataOutput;
use envd::proto::process::process_event::Event as ProcessEventKind;
use envd::proto::process::process_server::Process;
use envd::proto::process::{pty::Size as PtySize, ProcessConfig, Pty, StartRequest};

/// Script run as the user: uid, gid, groups, environment, cwd, and the owner
/// uid of the controlling terminal (empty for a pipe).
const SCRIPT: &str = "echo uid=$(id -u) gid=$(id -g) HOME=$HOME USER=$USER LOGNAME=$LOGNAME \
    PWD=$(pwd) tty=$(stat -c %u $(tty) 2>/dev/null); echo groups=$(id -G); echo END";

fn can_run() -> bool {
    let nobody = std::fs::read_to_string("/etc/passwd")
        .map(|t| {
            envd::user::parse_passwd(&t)
                .iter()
                .any(|p| p.name == "nobody" && p.uid == 65534)
        })
        .unwrap_or(false);
    let ok = nix::unistd::Uid::effective().is_root() && nobody;
    if !ok {
        eprintln!("skipped: needs root and a `nobody` account");
    }
    ok
}

async fn run_as_nobody(pty: bool) -> String {
    let svc = ProcessService::new();
    let b64 = base64::engine::general_purpose::STANDARD.encode("nobody:");
    let mut req = Request::new(StartRequest {
        process: Some(ProcessConfig {
            cmd: "sh".into(),
            args: vec!["-c".into(), SCRIPT.into()],
            envs: HashMap::new(),
            cwd: None,
        }),
        pty: pty.then_some(Pty {
            size: Some(PtySize { rows: 24, cols: 80 }),
        }),
        tag: None,
        stdin: Some(false),
    });
    req.metadata_mut()
        .insert("authorization", format!("Basic {b64}").parse().unwrap());
    let mut stream = svc.start(req).await.expect("start").into_inner();
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let Ok(Some(Ok(item))) = tokio::time::timeout(Duration::from_secs(10), stream.next()).await
        else {
            break;
        };
        if let Some(ProcessEventKind::Data(d)) = item.event.and_then(|e| e.event) {
            match d.output {
                Some(DataOutput::Stdout(b)) | Some(DataOutput::Pty(b)) => out.extend(b),
                _ => {}
            }
            if out.windows(3).any(|w| w == b"END") {
                break;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn assert_switched(out: &str) {
    assert!(out.contains("uid=65534 gid=65534"), "{out}");
    assert!(out.contains("USER=nobody LOGNAME=nobody"), "{out}");
    assert!(out.contains("HOME="), "{out}");
    assert!(out.contains("groups=65534"), "{out}");
}

#[tokio::test]
async fn start_pipe_runs_as_the_requested_user() {
    if !can_run() {
        return;
    }
    let out = run_as_nobody(false).await;
    assert_switched(&out);
}

#[tokio::test]
async fn start_pty_runs_as_the_requested_user_and_owns_the_slave() {
    if !can_run() {
        return;
    }
    let out = run_as_nobody(true).await;
    assert_switched(&out);
    assert!(out.contains("tty=65534"), "slave not owned by user: {out}");
}
