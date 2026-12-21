#!/usr/bin/env bash
# Build and smoke-test the committed source in a disposable Fedora container.
set -euo pipefail

version=$(awk -F '"' '/^version = / {print $2; exit}' Cargo.toml)
test -n "$version"
topdir=$(rpm --eval '%{_topdir}')
rpmdev-setuptree

source="rustyuki-${version}"
git archive --format=tar.gz --prefix="${source}/" -o "${topdir}/SOURCES/${source}.tar.gz" HEAD
sed "s/^Version:.*/Version:        ${version}/" .github/rpm/rustyuki.spec > "${topdir}/SPECS/rustyuki.spec"
rpmbuild -ba "${topdir}/SPECS/rustyuki.spec"

mkdir -p dist
find "${topdir}/RPMS" -type f -name '*.rpm' -exec cp {} dist/ \;
find "${topdir}/SRPMS" -type f -name '*.src.rpm' -exec cp {} dist/ \;

dnf install -y dist/rustyuki-*.x86_64.rpm
rustyuki --version | grep -Fx "rustyuki ${version}"
rustyuki --help >/dev/null
rustyuki install --dry-run --kernel-version 0.0.0-smoke
rpm -q --whatprovides /usr/bin/sha256sum
test -x /usr/lib/kernel/install.d/90-rustyuki.install
test -f /etc/rustyuki/config.toml
test -f /usr/lib/systemd/system/rustyuki-boot-confirm.service
