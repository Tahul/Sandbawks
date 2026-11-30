# CI: bump cargo-llvm-cov and pin the coverage job's toolchain

_2026-11-30 14:47 UTC. Part of PR #57 (issue #56)._

## Problem

The `rust` job's coverage gate (`--fail-under-lines 76`) failed on PR #57 at
44.11% lines, even though every test passed. The report was wrong, not the
tests. `envd/src/populate.rs` showed 3.8% while its 13 tests ran, unrelated
files such as `sandbawks-api/src/routes/exec.rs` dropped to 0%, and the report
counted about 15.6k lines instead of about 26k.

Between main's last Rust run (2026-11-10, rustc 1.99.1, 80.49% lines) and this
PR, `dtolnay/rust-toolchain@stable` moved to rustc 1.100.1. The job still ran
the pinned `cargo-llvm-cov` 0.6.16, which mis-reads the newer coverage data.
The same command run locally with cargo-llvm-cov 0.8.7 on the PR head
(`d3172ce`) reports 79.85% lines, and `populate.rs` reports 92.92%.

## Change (`.github/workflows/ci.yml`, `rust` job only)

- `LLVM_COV_VERSION`: `0.6.16` to `0.8.7`.
- Toolchain pinned to `1.100.1` (`dtolnay/rust-toolchain@master` with
  `toolchain:`) instead of `@stable`, so a stable release can no longer
  silently break the gate. Bump the two together.

The `crd-yaml-up-to-date` job and `docs.yml` still use `@stable`. They don't
collect coverage.

## kind-smoke: Garage CPU request (`deploy/kind/fixtures/install-garage.sh`)

`kind-smoke` failed before any Sandbawks component was deployed. The Garage
snapshot-store pod was never scheduled:

```
0/2 nodes are available: 1 Insufficient cpu, 1 node(s) had untolerated taint
{node-role.kubernetes.io/control-plane: }
```

The fixture requested `cpu: "4"`, a value tuned for the GiB pause/resume bench
on the old 32-core build host. The job now runs on `ubuntu-latest`, which has
4 vCPUs in total, so a 4-CPU request can never fit next to the kind system
pods. The request now comes from `SANDBAWKS_GARAGE_CPU_REQUEST` and defaults to
`500m`. The limit stays at 8. For the bench, set the variable to `4` (or `8` for
Guaranteed QoS). This is the cause of issue #19.

## kind-smoke: `mc` image (`deploy/kind/fixtures/pause-resume-smoke.sh`)

With Garage scheduling, kind-smoke reached the pause/resume smoke test. The
pause itself succeeded (`status.phase=Paused` after 2s, manifest uploaded). The
test then failed listing the snapshot bundle, because its helper pod could not
pull `docker.io/minio/mc:latest` (`pull access denied, repository does not
exist`). Upstream MinIO no longer publishes `mc` images (`quay.io/minio/mc:latest`
has no manifest either). The default is now `cgr.dev/chainguard/minio-client:latest`,
whose entrypoint is `/usr/bin/mc` and which honours `MC_HOST_<alias>`, so the
`kubectl run ... -- ls --recursive ...` call is unchanged. `SANDBAWKS_MC_IMAGE`
still overrides it.
