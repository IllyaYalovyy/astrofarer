#!/usr/bin/env bash
# Writes a source RPM with all crates to target/rpm/SRPMS, for COPR and package-rpm.sh.
set -euo pipefail
cd "$(dirname "$0")/.."

for tool in cargo jq rpmbuild zstd; do
    command -v "$tool" >/dev/null || { echo "$tool is needed." >&2; exit 1; }
done
if [[ -n "$(git status --porcelain)" ]]; then
    echo "Commit changes before packaging so the RPM identifies reproducible source." >&2
    exit 1
fi
version=$(cargo metadata --locked --no-deps --format-version 1 | jq -er '.packages[] | select(.name == "astrofarer") | .version')
revision=$(git rev-parse --short=12 HEAD)
if git tag --points-at HEAD | grep -Fxq "v$version"; then
    release=1
else
    # Sorts before the release of the same version
    release="0.$(TZ=UTC git log -1 --format=%cd --date=format-local:%Y%m%d%H%M%S).g$revision"
fi

top="$PWD/target/rpm"
rm -rf "$top/SOURCES" "$top/SPECS" "$top/SRPMS"
mkdir -p "$top/SOURCES" "$top/SPECS"
git archive --prefix="astrofarer-$version/" -o "$top/SOURCES/astrofarer-$version.tar.gz" HEAD

stage=$(mktemp -d "$PWD/target/astrofarer-vendor.XXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/.cargo"
cargo vendor --locked --versioned-dirs "$stage/vendor" > "$stage/config"
sed "s|\"$stage/vendor\"|\"vendor\"|" "$stage/config" > "$stage/.cargo/config.toml"
grep -Fxq 'directory = "vendor"' "$stage/.cargo/config.toml"
tar --zstd --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$(git log -1 --format=%ct)" \
    -C "$stage" -cf "$top/SOURCES/astrofarer-$version-vendor.tar.zst" .cargo vendor

{
    echo "%global astrofarer_version $version"
    echo "%global astrofarer_release $release"
    echo "%global astrofarer_build_id astrofarer $(git log -1 --format='%h, %cs')"
    cat packaging/astrofarer.spec
} > "$top/SPECS/astrofarer.spec"
# Without dist, as COPR builds the same file for several Fedora releases
rpmbuild -bs "$top/SPECS/astrofarer.spec" --define "_topdir $top" --undefine dist
