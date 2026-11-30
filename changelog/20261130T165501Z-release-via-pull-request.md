# Releases go through a pull request

## Problem

`just release-patch` (and `-minor`, `-major`) committed the version bump on
local `main` with `cargo release`, then pushed `main` and the tags. The default
branch's ruleset now requires every change to land through a pull request
merged with a merge commit, so the push is refused. The recipe also left per-crate
`<crate>-vX.Y.Z` tags behind (cargo-release's default with no config), and it
changed `Chart.yaml`'s `appVersion` without its `version`, which the
`chart-version-bump` PR check rejects.

## Change

The release now works the way okf_mcp and autobots do: bump on a branch, merge a
PR, then tag the merged commit.

- `just release-patch|minor|major` runs `scripts/release.sh prepare <level>`.
  From a fresh `origin/main`, on a new `release/vX.Y.Z` branch, it:
  - bumps the workspace version in `Cargo.toml` and `Cargo.lock` with
    `cargo release version <level> --execute --isolated`, which only edits
    files;
  - sets `Chart.yaml`'s `version` and `appVersion` to the new version;
  - writes `changelog/<ts>-release-vX.Y.Z.md`, listing the first-parent commits
    since the last `v*` tag;
  - commits `chore: release vX.Y.Z`, pushes the branch and opens the PR.

  It pushes no tag and never touches local `main`.
- `just release-tag` (`scripts/release.sh tag`), run after the PR merges, reads
  the version on `origin/main` and finds the merged PR from `release/vX.Y.Z`.
  It checks that the merge commit is on `origin/main` and carries that version,
  then pushes a single annotated tag `vX.Y.Z` ("sandbawks X.Y.Z") on the merge
  commit. That tag runs the existing release workflows (kind-smoke.yaml's
  `build-images`, chart-publish.yaml).
- The `tag-workspace-version` helper is gone, because `release-tag` replaces it.

Both steps refuse to run on a dirty tree:
- `prepare` also refuses an unknown level, a tag or release branch that already
  exists, and a chart `version` that has already reached the new version.
- `tag` also refuses when no release PR has merged, and when an existing tag
  points somewhere else. Rerunning it after a successful push is a no-op.

## Verification

`shellcheck` and `bash -n` pass. I ran the whole flow against a local clone of
`origin/main` (f26120f), with a bare repository as `origin` and a stub `gh`:
- `prepare patch` produced a single `chore: release v0.1.30` commit. It changed
  `Cargo.toml`, `Cargo.lock`, `Chart.yaml` (`version` and `appVersion` both
  0.1.30) and the notes file, pushed only `release/v0.1.30`, and called
  `gh pr create`.
- `tag` before the merge was refused. After a `--no-ff` merge it pushed an
  annotated `v0.1.30` on the merge commit, even with local `main` behind.
  Rerunning it was a no-op.
- A second `prepare` was refused because the branch existed. A dirty tree and
  an unknown level were refused.

These cases are now committed as `scripts/test-release.sh` (`just test-release`),
which CI's `scripts` job runs. The test builds a throwaway fixture repository
with a bare `origin`, a stub `gh` and a stub `cargo release version`, so it
needs no network, Rust toolchain or cargo-release. Its 32 checks cover:
- what `prepare` changes and pushes, and that it pushes no tag;
- the annotated tag on the merge commit;
- rerunning `tag`;
- the refusals: a dirty tree, an unknown level, an existing branch or tag, a
  tag that points elsewhere, and a chart that is already ahead.

Added after Brooke's review on PR #58. Nothing has gone through real GitHub yet,
so the first real release PR is still the end-to-end test.

## Not changed

The `0.1.29` pins in `deploy/helm/sandbawks/values.yaml` (`envd.tag`) and in the
site's how-to and reference pages were never bumped by the old recipe either.
