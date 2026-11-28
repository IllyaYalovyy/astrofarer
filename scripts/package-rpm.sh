#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

command -v rpmbuild >/dev/null
command -v just >/dev/null
command -v jq >/dev/null
version=$(cargo metadata --locked --no-deps --format-version 1 | jq -er '.packages[] | select(.name == "astrofarer") | .version')
revision=$(git rev-parse --short=12 HEAD)
if [[ -n "$(git status --porcelain)" ]]; then
    echo "Commit changes before packaging so the RPM identifies reproducible source." >&2
    exit 1
fi
release="1.$(date -u +%Y%m%d%H%M%S).g${revision}"
build_root="$PWD/target/rpm"
mkdir -p "$PWD/target"
payload=$(mktemp -d "$PWD/target/astrofarer-payload.XXXXXX")
trap 'rm -rf "$payload"' EXIT

just build-release --locked
just rootdir="$payload" install
install -Dm644 LICENSE "$payload/usr/share/licenses/astrofarer/LICENSE"
install -Dm644 README.md "$payload/usr/share/doc/astrofarer/README.md"
mkdir -p "$build_root"
rpmbuild -bb packaging/astrofarer.spec \
    --define "_topdir $build_root" \
    --define "astrofarer_version $version" \
    --define "astrofarer_release $release" \
    --define "payload $payload"
