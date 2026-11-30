# Seed filesystem-persistence volumes from an image directory (issue #56)

Date: 2026-11-30T12:50:51Z

## Problem

A `volumeClaimTemplates` PVC mounted at a path hides what the image has there.
Clients that assume all work happens in `/home/user` could not have that path
durable without starting from an empty home.

## Change

- `sandbawks-types`: `POPULATE_FROM_ANNOTATION` (`sandbawks.dev/populate-from`),
  `ENVD_POPULATE_ENV` (`SANDBAWKS_ENVD_POPULATE`), `POPULATED_MARKER` and the
  `VolumePopulate` wire type.
- Controller (`pod_adapter.rs`): `vct_populate_from`, `populate_entries`, and
  `validate_populate_sources` (absolute, no `..`, not equal to or under the
  mount; run in `create_pod` next to the VCT name check). `pod_spec_for` sets
  the env var, a JSON list of `{mount_path, source, uid, gid}`, only when a
  template opts in, so existing PodSpecs are unchanged. `uid` is `runAsUser`,
  `gid` is `runAsGroup` else `fsGroup`.
- envd: new `populate` module, called from `run` before the server starts. Per
  volume: marker present -> skip; otherwise no-clobber recursive copy (modes,
  symlinks, mtimes; chown only when root), then write `.sandbawks-populated`.
  Any failure aborts startup and writes no marker. Also re-checks that the
  canonical source is not under the mount.
- Docs: how-to section and the `sandbox.md` reference.

## Decisions

- envd does not depend on `sandbawks-types` (it would pull `kube` and
  `k8s-openapi` into the static binary). It mirrors the env name, marker name
  and JSON shape; a test using `sandbawks-types` as a dev-dependency pins them.
- Copy logic uses `std::fs` and `nix` (`utimensat`, `fchownat`), not `walkdir`
  or `cp`. The workspace `nix` features gain `user`.
- Sockets, FIFOs and device nodes are skipped with a warning.
- The mount path is checked at runtime too; a missing mount directory is an error.

## Not run

The kind smoke test (PVC at `/home/user` seeded from `/etc/skel`, delete, pause,
resume) was not run locally; CI runs it nightly.

## Known limit

A directory created by a run that then failed keeps the source's permission bits
(made owner-writable) and, as root, its owner, but not its source mtime: the
retry sees an existing directory and will not touch it, because it cannot tell
it from one the user made. File contents, modes and mtimes are unaffected.

## Review follow-up (PR #57)

- A source that contains the mount (for example `/home` for a mount at
  `/home/user`) is now rejected by the controller and by envd (canonical paths),
  because the copy would recurse into its own destination. The error variant is
  `SourceOverlapsMount`.
- Files are written to a `.sandbawks-tmp-<name>` sibling, given their final
  mode, owner and mtime, then renamed into place, so an interrupted write never
  leaves a truncated file that a retry would accept as complete.
- The marker is published the same way (temporary file, chown, rename), so a
  failed chown can no longer leave a marker behind.
