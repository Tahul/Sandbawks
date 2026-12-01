//! `envd` — the in-sandbox agent for sandbawks.
//!
//! `envd` runs inside the per-sandbox template image as PID 1 (or close
//! to it) and exposes the filesystem, process-execution, and PTY surface
//! area that the controller and end-users drive over gRPC.
//!
//! # Module map
//!
//! The modules below are declared here so the public layout of the
//! crate is visible from a single file:
//!
//! - [`mod@proto`] — `tonic-build`-generated gRPC stubs from the
//!   vendored E2B-compatible `.proto` files. Wired up at T2 (#55).
//! - [`mod@filesystem`] — `FilesystemService` impl: read/write/list,
//!   streaming uploads and downloads, watches (T3+).
//! - [`mod@process`] — `ProcessService` impl: spawn, stream stdio,
//!   signal, wait (T4+).
//! - [`mod@pty`] — `PtyService` impl: allocate, resize, attach (T5+).
//! - [`mod@state`] — shared in-process state (handle tables, cancel
//!   tokens, config) wired into each service (T6+).
//! - [`mod@fingerprint`] — deterministic content fingerprint of the
//!   writable rootfs, the resume divergence oracle (Plan 07 hardening,
//!   #236).
//! - [`mod@gen_ai`] — OpenTelemetry GenAI `execute_tool` spans for the
//!   agentic commands clients run via the E2B protocol (#426).
//! - [`mod@populate`] — seeds freshly mounted volumes from image
//!   directories (#56).
//! - [`mod@user`] — run-as-user resolution for requests (#63).
//! - [`mod@services`] — template background daemons envd starts, waits
//!   for and supervises at boot (#64).
//!
//! The `filesystem`, `process`, `pty` and `state` services are implemented;
//! the generated `proto` surface backs them.

/// Stable crate-name string used by smoke tests to confirm linking.
///
/// Smoke tests (`tests/smoke.rs`) use it to confirm the crate links.
pub const CRATE_NAME: &str = "envd";

pub mod filesystem;
pub mod fingerprint;
pub mod gen_ai;
pub mod grpc_metrics;
pub mod populate;
pub mod process;
pub mod proto;
pub mod pty;
pub mod services;
pub mod state;
pub mod trace;
pub mod user;
