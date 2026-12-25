#!/usr/bin/env bash
# Checks that Astrofarer's version was increased.
#   --worktree BASE      in the working tree, for a ktask candidate
#   --commits BASE TIP   in each new commit, by as much as its type needs
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/version.sh

# check BASE [REVISION]: sets `part` to the increased part of the version.
check() {
    local old new locked where=${2:-working tree}
    old=$(manifest_version "$1")
    new=$(manifest_version "${2:-}")
    require_version "$old"
    require_version "$new"
    part=$(increased_part "$old" "$new")
    [[ -n "$part" ]] ||
        fail "$where: increase the version in Cargo.toml and Cargo.lock (found $new, must be newer than $old)."
    locked=$(locked_version "${2:-}")
    [[ "$locked" == "$new" ]] || fail "$where: Cargo.lock must record Astrofarer $new, not '$locked'."
}

# required_part MESSAGE: the least part to increase for a Conventional Commit.
required_part() {
    local subject=${1%%$'\n'*}
    if [[ "$subject" =~ ^[a-z]+(\([^\)]*\))?!: ]] || grep -qE '^BREAKING[ -]CHANGE:' <<<"$1"; then
        echo major
    elif [[ "$subject" =~ ^feat(\([^\)]*\))?: ]]; then
        echo minor
    else
        echo patch
    fi
}

case "${1:-}:$#" in
    --worktree:2)
        base=$(git rev-parse --verify "$2^{commit}")
        # ktask runs the same check on the clean starting tree and the candidate.
        if [[ "$(git rev-parse HEAD)" != "$base" || -n "$(git status --porcelain)" ]]; then
            check "$base"
        fi
        ;;
    --commits:3)
        commits=$(git rev-list --reverse "$2..$3" --)
        for commit in $commits; do
            check "$commit^1" "$commit"
            required=$(required_part "$(git log -1 --format=%B "$commit")")
            case "$required:$part" in
                patch:* | minor:minor | *:major) ;;
                *) fail "$commit: this kind of commit needs a new $required version, not a new $part version." ;;
            esac
        done
        ;;
    *) fail "usage: $0 --worktree BASE | --commits BASE TIP" ;;
esac
