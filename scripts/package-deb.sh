#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Build against the target distribution's libraries, never Fedora's binaries.
source /etc/os-release
if [[ "$VERSION_ID" != 24.04 || ( "$ID" != ubuntu && "$ID" != pop ) ]]; then
    echo 'Build this package on Pop!_OS/Ubuntu 24.04, or use the Debian build container.' >&2
    exit 1
fi
for tool in cargo jq dpkg-deb dpkg-gencontrol dpkg-shlibdeps just; do
    command -v "$tool" >/dev/null
done
if [[ -n "$(git status --porcelain)" ]]; then
    echo 'Commit changes before packaging.' >&2
    exit 1
fi
version=$(cargo metadata --locked --no-deps --format-version 1 | jq -er '.packages[] | select(.name == "astrofarer") | .version')
revision=$(git rev-parse --short=12 HEAD)
version="$version+astrofarer.$(date -u +%Y%m%d%H%M%S).g$revision"
architecture=$(dpkg --print-architecture)
mkdir -p target
stage=$(mktemp -d "$PWD/target/astrofarer-deb.XXXXXX")
trap 'rm -rf "$stage"' EXIT

just build-release --locked
just rootdir="$stage" install
install -Dm644 debian/copyright "$stage/usr/share/doc/astrofarer/copyright"
install -Dm644 LICENSE "$stage/usr/share/doc/astrofarer/LICENSE"
install -Dm644 README.md "$stage/usr/share/doc/astrofarer/README.md"
mkdir -p "$stage/DEBIAN"
dpkg-shlibdeps -O \
    -e"$stage/usr/bin/astrofarer" \
    -e"$stage/usr/bin/astrofarer-applet" \
    -e"$stage/usr/bin/astrofarer-thumbnailer" > "$stage/substvars"
printf 'misc:Depends=\n' >> "$stage/substvars"
dpkg-gencontrol -pastrofarer -DSource=astrofarer -v"$version" -P"$stage" -T"$stage/substvars"
rm "$stage/substvars"
output_dir=${DEB_OUTPUT_DIR:-"$PWD/target/deb"}
mkdir -p "$output_dir"
chmod 755 "$stage"
dpkg-deb --root-owner-group --build "$stage" "$output_dir/astrofarer_${version}_${architecture}.deb"
