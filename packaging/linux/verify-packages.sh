#!/usr/bin/env bash
set -euo pipefail
version=${1#v}
arch=$(uname -m)
deb_arch=$(dpkg --print-architecture)
dist=$(realpath "${PREEN_DIST_DIR:-target/dist}")
bundle="preen-$version-linux-$arch"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
cd "$stage"
tar -xzf "$dist/$bundle.tar.gz"
test "$("./$bundle/preen" --version)" = "Preen $version"

deb="$dist/preen_${version}_$deb_arch.deb"
test "$(dpkg-deb -f "$deb" Version)" = "$version"
test "$(dpkg-deb -f "$deb" Architecture)" = "$deb_arch"
dpkg-deb -x "$deb" deb
test "$(deb/usr/bin/preen --version)" = "Preen $version"
test -s "deb/usr/share/applications/dev.preen.desktop.desktop"
test -s "deb/usr/share/preen/skills/preen/SKILL.md"

if [[ -f "$dist/$bundle.rpm" ]]; then
    rpm="$dist/$bundle.rpm"
    mkdir rpmdb
    test "$(rpm --dbpath "$stage/rpmdb" -qp --queryformat '%{VERSION} %{ARCH}' "$rpm")" = "$version $arch"
    mkdir rpm
    (cd rpm && rpm2cpio "$rpm" | cpio -idm --quiet)
    test "$(rpm/usr/bin/preen --version)" = "Preen $version"
    test -s "rpm/usr/share/applications/dev.preen.desktop.desktop"
    test -s "rpm/usr/share/preen/skills/preen/SKILL.md"
fi

if [[ -f "$dist/$bundle.AppImage" ]]; then
    image="$dist/$bundle.AppImage"
    test "$(APPIMAGE_EXTRACT_AND_RUN=1 "$image" --version)" = "Preen $version"
fi
