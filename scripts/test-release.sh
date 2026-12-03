#!/usr/bin/env bash
# Regression tests for scripts/release.sh, runnable locally and in CI's
# `scripts` job. Builds a throwaway fixture repository (Cargo.toml,
# Cargo.lock, Chart.yaml, the real release.sh) with a bare repository as
# `origin`, and puts stub `gh` and `cargo` binaries first on PATH, so no
# network, GitHub, Rust toolchain or cargo-release is needed.
#
# The stub `cargo release version <level>` only rewrites the version in
# Cargo.toml and Cargo.lock, which is all the real subcommand does here; the
# stub `gh` records its calls and answers `pr list` from a file the test
# writes when it "merges" the release PR.

set -Eeuo pipefail

SCRIPT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/release.sh"
readonly SCRIPT
ROOT="$(mktemp -d)"
readonly ROOT
trap 'rm -rf "$ROOT"' EXIT

readonly ORIGIN="$ROOT/origin.git"
readonly WORK="$ROOT/work"
readonly BIN="$ROOT/bin"
readonly GH_LOG="$ROOT/gh.log"
readonly MERGED="$ROOT/merged-oid"
readonly CHART=deploy/helm/sandbawks/Chart.yaml

failures=0
indent() { while IFS= read -r line; do echo "    $line"; done; }
pass() { echo "ok - $*"; }
fail() { echo "not ok - $*"; failures=$((failures + 1)); }
check() { # check <description> <command...>
    local description="$1"
    shift
    if "$@"; then pass "$description"; else fail "$description"; fi
}
# Runs release.sh in the work tree; succeeds only if it fails with a message
# containing $1.
refuses() { # refuses <expected message fragment> <release.sh args...>
    local expected="$1" output
    shift
    if output="$(cd "$WORK" && "$WORK/scripts/release.sh" "$@" 2>&1)"; then
        echo "  release.sh $* unexpectedly succeeded:" >&2
        indent <<<"$output" >&2
        return 1
    fi
    grep -qF -- "$expected" <<<"$output" || {
        echo "  expected '$expected' in:" >&2
        indent <<<"$output" >&2
        return 1
    }
}
release() { (cd "$WORK" && "$WORK/scripts/release.sh" "$@" >/dev/null 2>&1); }
in_work() { git -C "$WORK" "$@"; }
in_origin() { git -C "$ORIGIN" "$@"; }
origin_tags() { in_origin tag --list | tr '\n' ' '; }
origin_branch_file() { in_origin show "refs/heads/$1:$2"; }

make_stubs() {
    mkdir -p "$BIN"
    cat >"$BIN/gh" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$*" >>"$GH_LOG"
case "\$1 \$2" in
    "pr create") echo "https://example.invalid/pull/1" ;;
    "pr list") cat "$MERGED" 2>/dev/null || true ;;
    *) echo "stub gh: unexpected \$*" >&2; exit 1 ;;
esac
EOF
    cat >"$BIN/cargo" <<'EOF'
#!/usr/bin/env bash
# Stub of `cargo release`: `--version`, and `version <level|X.Y.Z> ...`.
[ "$1" = release ] || { echo "stub cargo: unexpected $*" >&2; exit 1; }
shift
if [ "$1" = --version ]; then echo "cargo-release 0.25.18"; exit 0; fi
[ "$1" = version ] || { echo "stub cargo release: unexpected $*" >&2; exit 1; }
old="$(sed -n '/^\[workspace.package\]/,/^\[/{ s/^version = "\(.*\)"/\1/p }' Cargo.toml)"
IFS=. read -r major minor patch <<<"$old"
case "$2" in
    patch) new="${major}.${minor}.$((patch + 1))" ;;
    minor) new="${major}.$((minor + 1)).0" ;;
    major) new="$((major + 1)).0.0" ;;
    [0-9]*.[0-9]*.[0-9]*) new="$2" ;;
    *) echo "stub cargo release version: unexpected $2" >&2; exit 1 ;;
esac
sed -i "s/^version = \"${old}\"/version = \"${new}\"/" Cargo.toml Cargo.lock
EOF
    chmod +x "$BIN/gh" "$BIN/cargo"
}

make_fixture() {
    git init --quiet --bare --initial-branch=main "$ORIGIN"
    git init --quiet --initial-branch=main "$WORK"
    in_work config user.email release-test@example.invalid
    in_work config user.name release-test
    mkdir -p "$WORK/scripts" "$WORK/changelog" "$WORK/$(dirname "$CHART")"
    cp "$SCRIPT" "$WORK/scripts/release.sh"
    cat >"$WORK/Cargo.toml" <<'EOF'
[workspace]
members = ["crates/fixture"]

[workspace.package]
version = "0.1.29"

[workspace.dependencies]
serde = { version = "1.0.0" }
EOF
    cat >"$WORK/Cargo.lock" <<'EOF'
[[package]]
name = "fixture"
version = "0.1.29"

[[package]]
name = "serde"
version = "1.0.0"
EOF
    printf 'apiVersion: v2\nname: sandbawks\nversion: 0.1.29\nappVersion: "0.1.29"\n' >"$WORK/$CHART"
    touch "$WORK/changelog/.keep"
    in_work add -A
    in_work commit --quiet -m "initial"
    in_work tag --annotate v0.1.29 -m "sandbawks 0.1.29"
    in_work remote add origin "$ORIGIN"
    in_work push --quiet origin main v0.1.29
}

# Merges release/$1 into origin's main with a merge commit, the way GitHub
# merges the PR, and makes the stub `gh pr list` report that merge commit.
merge_release_pr() {
    local branch="release/$1" scratch="$ROOT/merger"
    rm -rf "$scratch"
    git clone --quiet "$ORIGIN" "$scratch"
    git -C "$scratch" -c user.email=gh@example.invalid -c user.name=gh \
        merge --quiet --no-ff "origin/${branch}" -m "Merge pull request #1 from x/${branch}"
    git -C "$scratch" push --quiet origin main
    git -C "$scratch" rev-parse HEAD >"$MERGED"
}

make_stubs
make_fixture
export PATH="$BIN:$PATH"

base_main="$(in_origin rev-parse main)"

# --- prepare ---------------------------------------------------------------
check "prepare refuses an unknown level" refuses "level must be patch, minor or major" prepare huge

touch "$WORK/untracked"
check "prepare refuses a dirty tree" refuses "working tree is not clean" prepare patch
rm "$WORK/untracked"

check "prepare patch succeeds" release prepare patch
check "prepare leaves origin main unchanged" test "$(in_origin rev-parse main)" = "$base_main"
check "prepare pushes no tag" test "$(origin_tags)" = "v0.1.29 "
check "prepare creates no local tag" test "$(in_work tag --list | tr '\n' ' ')" = "v0.1.29 "
check "prepare leaves local main unchanged" test "$(in_work rev-parse main)" = "$base_main"
check "prepare pushes the release branch" in_origin show-ref --verify --quiet refs/heads/release/v0.1.30
check "release branch is one commit on main" \
    test "$(in_origin rev-parse release/v0.1.30^)" = "$base_main"
check "release commit subject" \
    test "$(in_origin log -1 --format=%s release/v0.1.30)" = "chore: release v0.1.30"
check "workspace version bumped" \
    grep -qx 'version = "0.1.30"' <(origin_branch_file release/v0.1.30 Cargo.toml)
check "dependency versions untouched" \
    grep -qF 'serde = { version = "1.0.0" }' <(origin_branch_file release/v0.1.30 Cargo.toml)
check "Cargo.lock member bumped" \
    grep -qx 'version = "0.1.30"' <(origin_branch_file release/v0.1.30 Cargo.lock)
check "chart version bumped" \
    grep -qx 'version: 0.1.30' <(origin_branch_file release/v0.1.30 "$CHART")
check "chart appVersion bumped" \
    grep -qx 'appVersion: "0.1.30"' <(origin_branch_file release/v0.1.30 "$CHART")
check "release notes committed" \
    grep -q '^changelog/.*-release-v0.1.30.md$' \
    <(in_origin show --name-only --format= release/v0.1.30)
check "gh pr create called for the branch" \
    grep -q '^pr create --base main --head release/v0.1.30 ' "$GH_LOG"

check "prepare refuses an existing release branch" \
    refuses "branch release/v0.1.30 already exists on origin" prepare patch

# --- tag before merge -------------------------------------------------------
in_work switch --quiet main
check "tag refuses before the release PR merges" \
    refuses "no PR from release/v0.1.29 has merged" tag

# --- merge, then tag with local main behind ---------------------------------
merge_release_pr v0.1.30
merge_oid="$(cat "$MERGED")"
in_work fetch --quiet origin
check "local main is behind origin main" \
    test "$(in_work rev-parse main)" != "$(in_work rev-parse origin/main)"
check "tag succeeds after the merge" release tag
check "origin has exactly the old and new release tags" test "$(origin_tags)" = "v0.1.29 v0.1.30 "
check "release tag is annotated" test "$(in_origin cat-file -t refs/tags/v0.1.30)" = tag
check "release tag targets the merge commit" \
    test "$(in_origin rev-parse 'v0.1.30^{commit}')" = "$merge_oid"
check "release tag message" \
    test "$(in_origin for-each-ref --format='%(contents:subject)' refs/tags/v0.1.30)" = "sandbawks 0.1.30"

check "rerunning tag is a no-op success" release tag
check "rerun leaves the tag on the merge commit" \
    test "$(in_origin rev-parse 'v0.1.30^{commit}')" = "$merge_oid"

touch "$WORK/untracked"
check "tag refuses a dirty tree" refuses "working tree is not clean" tag
rm "$WORK/untracked"

# --- a tag that points somewhere else --------------------------------------
in_work tag --delete v0.1.30 >/dev/null
in_origin tag --delete v0.1.30 >/dev/null
in_work tag --annotate v0.1.30 "$base_main" -m "wrong place"
check "tag refuses an existing tag on another commit" refuses "already points at" tag
in_work tag --delete v0.1.30 >/dev/null
check "tag recovers once the stray tag is gone" release tag

# --- prepare refusals on the next version -----------------------------------
in_work fetch --quiet origin
in_work reset --quiet --hard origin/main
in_origin tag v0.1.31 "$merge_oid"
# prepare fetches tags first, so a tag on origin is caught by the local check.
check "prepare refuses a release tag already on origin" \
    refuses "tag v0.1.31 already exists" prepare patch
in_work tag --delete v0.1.31 >/dev/null
in_origin tag --delete v0.1.31 >/dev/null

sed -i 's/^version: .*/version: 0.2.0/' "$WORK/$CHART"
in_work commit --quiet -am "chart runs ahead"
in_work push --quiet origin main
check "prepare refuses a chart version already past the release" \
    refuses "Chart.yaml version 0.2.0 is not below 0.1.31" prepare patch

# A feature PR bumped the chart's patch version ahead of the code: a patch
# release skips past it so code and chart share one version again.
sed -i 's/^version: .*/version: 0.1.31/' "$WORK/$CHART"
in_work commit --quiet -am "chart patch runs ahead"
in_work push --quiet origin main
check "prepare patch skips past a chart one patch ahead" release prepare patch
check "release branch is named for the skipped-to version" \
    in_origin show-ref --verify --quiet refs/heads/release/v0.1.32
check "workspace version skips to the chart's next patch" \
    grep -qx 'version = "0.1.32"' <(origin_branch_file release/v0.1.32 Cargo.toml)
check "Cargo.lock member skips too" \
    grep -qx 'version = "0.1.32"' <(origin_branch_file release/v0.1.32 Cargo.lock)
check "chart version and appVersion meet the code" \
    test "$(grep -E '^(version|appVersion):' <(origin_branch_file release/v0.1.32 "$CHART") | tr '\n' ' ')" = 'version: 0.1.32 appVersion: "0.1.32" '

if [ "$failures" -ne 0 ]; then
    echo "test-release: ${failures} check(s) failed" >&2
    exit 1
fi
echo "test-release: all checks passed"
