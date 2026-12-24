#!/usr/bin/env bash
# Builds the RPM for this Fedora release from the source RPM, as COPR does.
set -euo pipefail
cd "$(dirname "$0")/.."

./scripts/package-srpm.sh
rm -rf target/rpm/RPMS
rpmbuild --rebuild target/rpm/SRPMS/astrofarer-*.src.rpm --define "_topdir $PWD/target/rpm"
