//! Subprocess regression test for shutdown during service startup (#64).
//!
//! envd is PID 1 in a sandbox, so a SIGTERM it has no handler for is ignored.
//! Services are started before the listeners bind and can wait up to ten
//! minutes for readiness, so the signal handlers are installed first and a
//! SIGTERM during that wait must stop the daemons and exit promptly.

use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;

fn pick_free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    l.local_addr().expect("addr").port()
}

fn alive(pid: i32) -> bool {
    kill(Pid::from_raw(pid), None).is_ok()
}

#[test]
fn sigterm_while_a_service_is_not_ready_stops_it_and_exits() {
    let bin = env!("CARGO_BIN_EXE_envd");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).expect("mkdir");
    let pidfile = dir.path().join("daemon.pid");
    let never = dir.path().join("never.sock");

    let services = serde_json::json!([{
        "name": "never-ready",
        "command": "sh",
        "args": ["-c", format!("echo $$ > {}; exec sleep 600", pidfile.display())],
        "ready": { "unixSocket": never, "timeoutSeconds": 600 },
    }]);

    let grpc = format!("127.0.0.1:{}", pick_free_port());
    let http = format!("127.0.0.1:{}", pick_free_port());
    let mut child = Command::new(bin)
        .args(["--listen", &grpc, "--http-listen", &http])
        .arg("--state-file")
        .arg(dir.path().join("state.json"))
        .arg("--root")
        .arg(&root)
        .args(["--log-level", "error"])
        .env("SANDBAWKS_ENVD_SERVICES", services.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn envd");

    // Wait for the daemon to be running.
    let deadline = Instant::now() + Duration::from_secs(20);
    let daemon: i32 = loop {
        if let Some(pid) = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|t| t.trim().parse().ok())
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "service never started");
        std::thread::sleep(Duration::from_millis(50));
    };
    // Envd is now inside the readiness wait.
    std::thread::sleep(Duration::from_millis(500));
    kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("SIGTERM");

    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = kill(Pid::from_raw(daemon), Signal::SIGKILL);
            panic!("envd did not exit after SIGTERM during service startup");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "exit status {status:?}");

    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(daemon) {
        if Instant::now() >= deadline {
            let _ = kill(Pid::from_raw(daemon), Signal::SIGKILL);
            panic!("the daemon outlived envd");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // The listeners were never bound.
    assert!(
        std::net::TcpStream::connect_timeout(
            &grpc.parse().expect("addr"),
            Duration::from_millis(200)
        )
        .is_err(),
        "gRPC listener should never have bound"
    );
}
