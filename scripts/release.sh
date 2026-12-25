#!/usr/bin/env bash
# The steps of a release; see "Releases" in DEVELOPMENT.md.
#   prepare VERSION   sets the version, dates the changelog and commits that
#   notes TAG         checks a tag and prints its section of the changelog
#   publish           pushes main and the tag of the current version
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/version.sh

maintainer='Illya Yalovyy <1623643+IllyaYalovyy@users.noreply.github.com>'

# section HEADING: the changelog below the `## HEADING` line, without blank lines around it.
section() {
    awk -v heading="## [$1]" '
        /^## / { inside = index($0, heading) == 1; next }
        inside && (started || NF) { started = 1; if (NF) { printf "%s%s\n", blank, $0; blank = "" } else blank = blank "\n" }
    ' CHANGELOG.md
}

require_clean() {
    [[ -z "$(git status --porcelain)" ]] || fail 'Commit or remove other changes first.'
}

prepare() {
    local old new=$1 path
    require_version "$new"
    require_clean
    old=$(manifest_version)
    [[ -n "$(increased_part "$old" "$new")" ]] || fail "$new must be newer than $old."
    [[ "$(locked_version)" == "$old" ]] || fail "Cargo.lock must record Astrofarer $old."
    [[ -n "$(section Unreleased)" ]] || fail 'CHANGELOG.md: nothing is listed under Unreleased.'

    for path in Cargo.toml Cargo.lock; do
        sed -i "/^name = \"astrofarer\"\$/{n;s/^version = \".*\"\$/version = \"$new\"/}" "$path"
    done
    sed -i "s/^## \[Unreleased\]\$/&\n\n## [$new] - $(date -u +%F)/" CHANGELOG.md
    {
        printf 'astrofarer (%s) noble; urgency=medium\n\n' "$new"
        printf '  * See /CHANGELOG.md in the source for the changes in %s.\n\n' "$new"
        printf ' -- %s  %s\n\n' "$maintainer" "$(LC_ALL=C date -uR)"
        cat debian/changelog
    } > debian/changelog.new
    mv debian/changelog.new debian/changelog

    [[ "$(manifest_version) $(locked_version)" == "$new $new" && -n "$(section "$new")" ]] ||
        fail 'The version was not set everywhere; see git diff.'
    git commit -qam "chore: release $new"
    git show --stat --format='%h %s' HEAD
    echo "Review this commit, then publish it with: just publish"
}

notes() {
    local version changes
    version=$(manifest_version)
    [[ "$1" == "v$version" ]] || fail "Tag $1 does not match version $version in Cargo.toml."
    git merge-base --is-ancestor HEAD origin/main || fail 'The release is not on main.'
    changes=$(section "$version")
    [[ -n "$changes" ]] || fail "CHANGELOG.md has no section for $version."
    printf '%s\n' "$changes"
}

publish() {
    local version tag
    version=$(manifest_version)
    tag="v$version"
    require_clean
    [[ "$(git branch --show-current)" == main ]] || fail 'Releases are published from main.'
    [[ -n "$(section "$version")" ]] || fail "$version is not a release; prepare one with: just release VERSION"
    git fetch -q origin main
    [[ -z "$(git ls-remote --tags origin "refs/tags/$tag")" ]] || fail "$tag is already published."
    git merge-base --is-ancestor origin/main HEAD || fail 'main is behind origin/main; update it first.'
    scripts/check-version.sh --commits origin/main HEAD

    git log --format='  %h %s' origin/main..HEAD
    read -rp "Push these commits and publish Astrofarer $version? [y/N] " answer
    [[ "$answer" == [yY] ]] || fail 'Nothing was pushed.'
    git tag -f "$tag"
    git push --atomic origin main "$tag"
    echo "GitHub publishes $tag once all checks pass: https://github.com/IllyaYalovyy/astrofarer/actions"
}

case "${1:-}:$#" in
    prepare:2) prepare "$2" ;;
    notes:2) notes "$2" ;;
    publish:1) publish ;;
    *) fail "usage: $0 prepare VERSION | notes TAG | publish" ;;
esac
