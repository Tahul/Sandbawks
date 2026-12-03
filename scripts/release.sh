#!/usr/bin/env bash
# Cut a release through a pull request, the way okf_mcp and autobots do, so
# nothing is ever pushed to `main` directly (the default branch's ruleset
# requires a PR merged with a merge commit).
#
#   scripts/release.sh prepare <patch|minor|major>
#       From origin/main, on a new `release/vX.Y.Z` branch: bump the workspace
#       version (Cargo.toml + Cargo.lock, via cargo-release), set Chart.yaml's
#       `version` and `appVersion` to it, write the release notes under
#       changelog/, commit, push the branch and open the PR. Pushes no tag.
#
#   scripts/release.sh tag
#       After the release PR has merged: tag its merge commit `vX.Y.Z`
#       (annotated) and push only that tag. The tag push runs the release
#       workflows (kind-smoke.yaml's image builds, chart-publish.yaml).
#
# Both steps refuse to run on a dirty tree and never touch local `main`, so
# they work from any checkout or worktree. Re-running `tag` after a
# successful push is a no-op.

set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

readonly CHART=deploy/helm/sandbawks/Chart.yaml
readonly STABLE='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

die() { echo "release: $*" >&2; exit 1; }
log() { echo "release: $*"; }

# The `version` under [workspace.package] of a Cargo.toml read on stdin. The
# file has many other `version =` lines (dependencies), so the section is
# matched first, the same way chart-publish.yaml reads it.
workspace_version() {
    sed -n '/^\[workspace.package\]/,/^\[/{ s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p }' | head -1
}

chart_field() { # chart_field <version|appVersion> < Chart.yaml
    sed -n "s/^$1:[[:space:]]*\"\{0,1\}\([^\"]*\)\"\{0,1\}[[:space:]]*\$/\1/p" | head -1
}

# Succeeds when semver $1 is strictly greater than $2.
version_gt() {
    [ "$1" != "$2" ] && [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -1)" = "$1" ]
}

next_version() { # next_version <current> <patch|minor|major>
    local major minor patch
    IFS=. read -r major minor patch <<<"$1"
    case "$2" in
        patch) echo "${major}.${minor}.$((patch + 1))" ;;
        minor) echo "${major}.$((minor + 1)).0" ;;
        major) echo "$((major + 1)).0.0" ;;
    esac
}

require_clean() {
    [ -z "$(git status --porcelain)" ] || die "working tree is not clean; commit or set work aside first"
}

fetch_main() {
    git fetch --quiet --no-tags origin +refs/heads/main:refs/remotes/origin/main
    git fetch --quiet --tags origin
}

remote_has() { # remote_has <full ref>
    [ -n "$(git ls-remote --refs origin "$1")" ]
}

prepare() {
    local level="${1:-}"
    case "$level" in
        patch | minor | major) ;;
        *) die "level must be patch, minor or major, not '${level}'" ;;
    esac
    command -v gh >/dev/null || die "gh is required"
    cargo release --version >/dev/null 2>&1 || die "cargo-release is required (cargo install cargo-release)"
    require_clean
    fetch_main

    local current target tag branch chart_version
    current="$(git show origin/main:Cargo.toml | workspace_version)"
    [[ "$current" =~ $STABLE ]] || die "workspace version '${current}' is not MAJOR.MINOR.PATCH"
    target="$(next_version "$current" "$level")"
    chart_version="$(git show "origin/main:${CHART}" | chart_field version)"

    # The chart-version-bump PR check fails a PR that changes Chart.yaml without
    # changing its `version`, so the release sets it to the release version.
    # A feature PR that edits the chart must bump its patch version, which runs
    # the chart ahead of the code. A patch release then skips past the chart's
    # version so code and chart land on the same version again; any other gap
    # (a chart ahead by a minor or major) is refused rather than go backwards.
    if ! version_gt "$target" "$chart_version"; then
        [ "$level" = patch ] && [ "${chart_version%.*}" = "${target%.*}" ] \
            || die "Chart.yaml version ${chart_version} is not below ${target}; bump it by hand"
        target="$(next_version "$chart_version" patch)"
        log "Chart.yaml is already at ${chart_version}; releasing ${target} to bring code and chart together"
    fi
    tag="v${target}"
    branch="release/${tag}"
    git rev-parse -q --verify "refs/tags/${tag}" >/dev/null && die "tag ${tag} already exists locally"
    remote_has "refs/tags/${tag}" && die "tag ${tag} already exists on origin"
    remote_has "refs/heads/${branch}" && die "branch ${branch} already exists on origin"

    log "preparing ${tag} (from ${current}) on ${branch}"
    git switch --quiet --create "$branch" origin/main

    # `version` is cargo-release's file-editing step only: it bumps the shared
    # workspace version and every member in Cargo.lock, and neither commits,
    # tags nor pushes. --isolated ignores any per-user cargo-release config.
    # It is given the computed version rather than the level, which may have
    # been moved past a chart that ran ahead.
    cargo release version "$target" --execute --no-confirm --isolated
    [ "$(workspace_version <Cargo.toml)" = "$target" ] || die "cargo-release did not produce ${target}"

    sed -i -e "s/^version:.*/version: ${target}/" \
        -e "s/^appVersion:.*/appVersion: \"${target}\"/" "$CHART"

    local timestamp notes previous
    timestamp="$(date -u +%Y%m%dT%H%M%SZ)"
    notes="changelog/${timestamp}-release-${tag}.md"
    previous="$(git describe --tags --abbrev=0 --match 'v[0-9]*' origin/main 2>/dev/null || true)"
    {
        echo "# Release ${tag}"
        echo
        echo "Bumps the workspace version from ${current} to ${target} (\`Cargo.toml\`,"
        echo "\`Cargo.lock\`) and sets \`${CHART}\`'s \`version\` and \`appVersion\` to it."
        echo "\`${tag}\` is tagged on this PR's merge commit with \`just release-tag\`."
        echo
        echo "## Changes since ${previous:-the start of history}"
        echo
        git log --first-parent --format='- %h %s' "${previous:+${previous}..}origin/main"
    } >"$notes"

    git add Cargo.toml Cargo.lock "$CHART" "$notes"
    git commit --quiet -m "chore: release ${tag}"
    git push --quiet --set-upstream origin "$branch"

    local url
    url="$(gh pr create --base main --head "$branch" \
        --title "chore: release ${tag}" \
        --body "Release ${tag}, prepared by \`just release-${level}\`. Release notes: \`${notes}\`.

Merge with a merge commit once CI is green, then run \`just release-tag\` to tag the merge commit and push \`${tag}\`.")"
    log "opened ${url}"
    log "after it merges, run: just release-tag"
}

tag_release() {
    command -v gh >/dev/null || die "gh is required"
    require_clean
    fetch_main

    local version tag branch merge
    version="$(git show origin/main:Cargo.toml | workspace_version)"
    [[ "$version" =~ $STABLE ]] || die "workspace version '${version}' on main is not MAJOR.MINOR.PATCH"
    tag="v${version}"
    branch="release/${tag}"

    merge="$(gh pr list --state merged --base main --head "$branch" \
        --json mergeCommit --jq '.[0].mergeCommit.oid // empty')"
    [ -n "$merge" ] || die "main is at ${version} and no PR from ${branch} has merged; run just release-<level> and merge its PR first"
    git merge-base --is-ancestor "$merge" origin/main || die "merge commit ${merge} is not on origin/main"
    [ "$(git show "${merge}:Cargo.toml" | workspace_version)" = "$version" ] \
        || die "merge commit ${merge} does not carry version ${version}"

    local existing
    existing="$(git rev-parse -q --verify "refs/tags/${tag}^{commit}" || true)"
    if [ -n "$existing" ]; then
        [ "$existing" = "$merge" ] || die "tag ${tag} already points at ${existing}, not ${merge}"
        log "tag ${tag} already exists at ${merge}"
    else
        git tag --annotate "$tag" "$merge" --message "sandbawks ${version}"
    fi
    # Push the one tag only; never a branch.
    git push --quiet origin "refs/tags/${tag}:refs/tags/${tag}"
    log "pushed ${tag} at ${merge}"
}

case "${1:-}" in
    prepare) prepare "${2:-}" ;;
    tag) tag_release ;;
    *) die "usage: scripts/release.sh prepare <patch|minor|major> | scripts/release.sh tag" ;;
esac
