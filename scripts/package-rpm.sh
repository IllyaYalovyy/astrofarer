#!/usr/bin/env bash
# Builds the RPM for this Fedora release in this checkout, reusing its release build.
set -euo pipefail
cd "$(dirname "$0")/.."

./scripts/package-srpm.sh
rm -rf target/rpm/RPMS
# Without dependency checks, as Rust may come from rustup and not from Fedora's packages
rpmbuild -bb --build-in-place --nodeps target/rpm/SPECS/astrofarer.spec --define "_topdir $PWD/target/rpm"
