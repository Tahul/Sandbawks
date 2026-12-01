# Template services and defaultUser (issue #64)

Date: 2026-11-30T23:51:34Z

## Problem

envd is PID 1 and starts only what clients ask it to. `dockerd` has to be running
before an agent's first `docker` command, and shouldn't depend on the agent
starting it as root. Part of epic #65.

## Change

- `sandbawks-types`: `ServiceSpec` / `ServiceReady` as `SandboxTemplateSpec.services`
  and the `SandboxSpec.services` override; `validate_services`;
  `PersistenceMode::validate_services`. `defaultUser` on both specs. New
  constants `ENVD_SERVICES_ENV` and `ENVD_DEFAULT_USER_ENV`.
- Controller: `resolve_pod_inputs` fills an absent Sandbox slot from the template
  and validates; `pod_spec_for` sets `SANDBAWKS_ENVD_SERVICES` (JSON) and
  `SANDBAWKS_ENVD_DEFAULT_USER` on envd, only when set.
- envd: new `services` module. `Services::start_from_env` runs after the volume
  populate step and before any listener is bound. `Services::stop` runs after the
  servers drain, before the state file is written.
- API gateway: create returns 400 `invalid_services` for a bad or snapshot-mode template.
- CRDs regenerated; Sandbox and SandboxTemplate reference and the Kata how-to updated.

## Decisions

- Readiness is gated by ordering, not a new probe: the kubelet probe is a TCP
  check on the gRPC port, and envd binds it only after every service's check
  passes. A sandbox with no services takes the same path as before (an empty
  list returns at once), so kind-smoke's SDK flow is unchanged.
- A readiness check connects to the socket or loopback port (a stale socket file
  does not pass). Default timeout 60 s, at most 600. A timeout fails envd's
  startup, and with `restartPolicy: Never` the Pod fails, like a populate failure.
- Services are children of envd registered with the process-global orphan
  reaper (`process::spawn_reaped`), the sole `waitpid` caller, in their own
  process group. Restart is always, with backoff 1 s doubling to 30 s, reset after
  a 30 s run.
- Logs go to envd's log and `/var/tmp/envd/run/services/<name>.log` (truncated at
  start, not rotated, best effort).
- Services start one at a time in list order, each ready before the next (see
  review round 3). Stop is `SIGTERM` in reverse start order, then `SIGKILL` to
  the group after 10 s.
- A service's `user` is resolved strictly at startup (unlike a request's user,
  an unknown default-user name is an error). A non-root envd can only run a
  service as itself.
- `services` is rejected when the effective persistence mode is `snapshot`
  (gateway 400 `invalid_services`, controller `resolve_pod_inputs`). A gVisor
  checkpoint would capture the daemons, but the pause-time rootfs fingerprint
  (#236) needs a quiet filesystem and `dockerd` keeps writing. In `filesystem`
  mode the pause deletes the Pod and the resumed envd starts the services again.
- `defaultUser` is passed through trimmed; blank is dropped. It is not validated
  against the image, since envd treats a missing default user as "run as envd".
- Neither env var is customer-overridable: a `spec.env` pin of the same key is dropped.

## Review round 1 (PR #71)

- A service with no readiness check now counts as ready only after its first
  launch succeeded; a failed first launch (`ServiceError::Spawn`) fails envd's
  startup and stops the services already started.
- When a service's main process exits, envd `SIGKILL`s its process group, then
  gives the log readers 1 s and aborts them. A descendant holding stdout or
  stderr can no longer stall the restart or `stop()`. The same cleanup runs on stop.
- The reserved env names are now stripped from `spec.env` unconditionally, not
  only when the structured field is set. Before, a pin in `spec.env` with
  `services` unset bypassed admission (including the snapshot-mode rejection)
  and the user rules. The gateway does not validate `spec.env` names, so the
  controller is the single place this is enforced. (The older
  `SANDBAWKS_ENVD_POPULATE` pin has the same conditional strip; not changed here.)
- Pods with services get `terminationGracePeriodSeconds` = 30 + 11 per service
  (`service_termination_grace_seconds`): envd stops services one after another,
  each up to 10 s plus 1 s of pipe drain, on top of the default 30 s that covers
  its server drain. Pods without services are unchanged.
- envd's `run` now stops the services on every return path after they started
  (it wraps a new `serve` function), so an early bind failure no longer leaves them.
- The envd crate docs no longer call the services stubs (CLM-0123).
- A controller test now feeds a snapshot-mode Sandbox with services to
  `resolve_pod_inputs`.

## Review round 2 (PR #71)

- envd installs its SIGTERM/SIGINT handlers first thing in `run`, before the
  volume populate and the service start. A signal during either stops the
  services already started (`Services::start_until`, new
  `ServiceError::Cancelled`) and exits 0 without binding a listener. Before,
  deleting a Pod during a long readiness wait could not stop the daemons: the
  handler was installed only after the listeners bound. `main` also bounds the
  runtime teardown to 1 s so an abandoned populate copy cannot hold the exit.
  Regression test: `tests/services_shutdown.rs` (a subprocess SIGTERMed while
  a never-ready service runs).
- Each readiness probe now runs under the time left to the deadline, so a
  connect that hangs cannot overrun `timeoutSeconds`, and a connection that
  would only complete after the deadline is not accepted.
- `defaultUser` now works for SDK work. The SDK sends `user` on every request,
  so with `defaultUser: dev` the request still named `user`. When the configured
  default is not `user`, `envd::user::effective_request` treats a request naming
  `user` as naming nobody, so it runs as the default user; any other name is
  honoured. With no `defaultUser` nothing changes. Edge case: on such a sandbox
  an account literally named `user` can't be selected by name. Applies to
  commands and file operations alike (both resolve through
  `resolve_for_request`). Template services' own `user` field is unaffected.

## Review round 3 (PR #71)

Date: 2026-12-01T00:42:13Z (review 6122995417).

- "envd starts the services, in order" was not enforced: each service's first
  launch ran inside its own `tokio::spawn`ed supervisor, so on the
  multithreaded runtime a later service could launch first, and reverse stop
  order was not reverse launch order. The order is now ready-before-next, like
  a compose `depends_on: service_healthy`: `Services::start_until` launches a
  service's first process itself, waits for its readiness check, and only then
  launches the next; the supervisor takes over from the first launch. A later
  service can rely on an earlier one (`containerd` before `dockerd`), and a
  failed launch or check means the later services never start. Cost: startup
  can take up to the sum of the readiness timeouts instead of roughly the
  largest. Launch-only ordering was rejected because it would not let a
  service depend on an earlier one's socket.
- A cancellation already pending before a launch now starts nothing more.
- `terminate` no longer signals a leader whose exit was already reported (stop
  and exit ready together), whose pid may have been reused.
- Tests: `a_later_service_starts_only_after_the_earlier_one_is_ready` and
  `a_failed_readiness_check_keeps_later_services_from_starting` (both fail on
  the round-2 code), `an_already_cancelled_startup_launches_nothing`.

## Review round 4 (PR #71)

Date: 2026-12-01T00:59:59Z (review 6123214750).

- The Sandbox reference said services don't get a user-specific `HOME`. They
  do: when a root envd runs a service as a named `user`, `apply_to_command`
  sets that account's `HOME`, `USER` and `LOGNAME` and starts it in its home
  directory; the service's `env` is applied afterwards and can override them.
  The reference and the `user` field's CRD description now say so.
- The forced-stop path is tested: `Services` takes the `SIGTERM` grace as a
  parameter internally (`start_with_grace`, `STOP_GRACE` outside tests), and
  `a_service_ignoring_sigterm_is_killed_with_its_group_after_the_grace` runs a
  service that ignores `SIGTERM` with a child in its group, stops it with a
  0.5 s grace, and checks that `stop()` waited out the grace, returned within
  a bound, and that both processes are gone. It fails if the group `SIGKILL`
  escalation is removed.

