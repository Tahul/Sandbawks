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
- Stop is `SIGTERM` in reverse start order, then `SIGKILL` to the group after 10 s.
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
