#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "$0")/../.."
[[ $(uname -s) == Linux ]] || { echo 'Build Linux packages on Linux.' >&2; exit 1; }

release_build=1
case ${1:-} in
    --deb|--rpm|--appimage|--headless) release_build=${1#--}; shift ;;
esac
if [[ $# -gt 0 ]]; then
    if [[ $# -ne 1 || ! $1 =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
        echo "Usage: $0 [--deb|--rpm|--appimage|--headless] [vMAJOR.MINOR.PATCH]" >&2
        exit 1
    fi
    expected=${1#v}
    package_id=$(cargo pkgid --locked)
    if [[ ${package_id##*@} != "$expected" ]]; then
        printf 'Cargo.toml 的版本与发行标签 %s 不一致\n' "$1" >&2
        exit 1
    fi
fi

build_dir=${CARGO_TARGET_DIR:-target}
if [[ $release_build == headless ]]; then
    PREEN_RELEASE_BUILD=headless cargo build --locked --release --no-default-features --bin preen --target-dir "$build_dir"
else
    PREEN_RELEASE_BUILD=$release_build cargo build --locked --release --bin preen --target-dir "$build_dir"
fi
binary="$build_dir/release/preen"
version=$("$binary" --version)
if [[ $# -eq 1 && $version != "Preen $expected" ]]; then
    printf '可执行文件的版本 %s 与发行标签 %s 不一致\n' "$version" "$1" >&2
    exit 1
fi
version=${version#Preen }
dest=${PREEN_DIST_DIR:-"$PWD/target/dist"}
mkdir -p "$dest"
dest=$(realpath -- "$dest")
stage=$(mktemp -d "$dest/.preen-package.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT

arch=$(uname -m)
bundle="preen-$version-linux-$arch"
app_id=dev.preen.desktop

if [[ $release_build != 1 && $release_build != headless ]]; then
    root="$stage/debian/preen"
    install -Dm755 "$binary" "$root/usr/bin/preen"
    strip --strip-unneeded "$root/usr/bin/preen"
    install -Dm644 "packaging/linux/$app_id.desktop" "$root/usr/share/applications/$app_id.desktop"
    install -Dm644 "assets/logo.svg" "$root/usr/share/icons/hicolor/scalable/apps/$app_id.svg"
    install -Dm644 "assets/icon.png" "$root/usr/share/icons/hicolor/512x512/apps/$app_id.png"
    install -Dm644 licenses/gpui-input-APACHE-2.0.txt "$root/usr/share/doc/preen/gpui-input-APACHE-2.0.txt"
    install -Dm644 skills/preen/SKILL.md "$root/usr/share/preen/skills/preen/SKILL.md"
fi

if [[ $release_build == rpm ]]; then
    name="$bundle.rpm"
    mkdir -p "$stage/rpmbuild/SOURCES"
    tar -czf "$stage/rpmbuild/SOURCES/preen.tar.gz" -C "$root" usr
    rpmbuild -bb --target "$arch" --define "_topdir $stage/rpmbuild" \
        --define "preen_version $version" packaging/linux/preen.spec
    mv -- "$stage/rpmbuild/RPMS/$arch/preen-$version-1.$arch.rpm" "$dest/$name"
elif [[ $release_build == appimage ]]; then
    name="$bundle.AppImage"
    ./packaging/linux/build-appimage.sh "$root" "$arch" "$stage/$name"
    mv -- "$stage/$name" "$dest/$name"
elif [[ $release_build == deb ]]; then
    arch=$(dpkg --print-architecture)
    name="preen_${version}_${arch}.deb"
    installed_size=$(du -sk "$root" | cut -f1)
    install -d -m755 "$root/DEBIAN"
    cat > "$stage/debian/control" <<'EOF'
Source: preen

Package: preen
Architecture: any
Description: Local AI Skills and MCP server manager
EOF
    dependencies=$(cd "$stage" && dpkg-shlibdeps -O -e "debian/preen/usr/bin/preen")
    [[ $dependencies == shlibs:Depends=* ]]
    cat > "$root/DEBIAN/control" <<EOF
Package: preen
Version: $version
Section: devel
Priority: optional
Architecture: $arch
Maintainer: Haoran <haoran@izhimu.cn>
Homepage: https://github.com/izhimu/Preen
Installed-Size: $installed_size
Depends: ${dependencies#shlibs:Depends=}, apt, pkexec | policykit-1, fontconfig, ca-certificates, hicolor-icon-theme, libvulkan1, libwayland-client0
Description: Local AI Skills, MCP servers, 21-Agent lifecycle, quota router, and workflow manager
 Preen manages local SKILL.md skill packages, MCP server configurations, 21 AI agents,
 live provider quota pools, and deterministic Stage DAG workflows across 16 coding clients.
EOF
    dpkg-deb --root-owner-group -Zxz --build "$root" "$stage/$name"
    mv -- "$stage/$name" "$dest/$name"
elif [[ $release_build == headless ]]; then
    headless_bundle="${bundle}-headless"
    name="${headless_bundle}.tar.gz"
    install -Dm755 "$binary" "$stage/$headless_bundle/preen"
    strip --strip-unneeded "$stage/$headless_bundle/preen"
    install -Dm644 skills/preen/SKILL.md "$stage/$headless_bundle/skills/preen/SKILL.md"
    tar -czf "$stage/$name" -C "$stage" "$headless_bundle"
    mv -- "$stage/$name" "$dest/$name"
else
    name="$bundle.tar.gz"
    install -Dm755 "$binary" "$stage/$bundle/preen"
    strip --strip-unneeded "$stage/$bundle/preen"
    install -Dm644 licenses/gpui-input-APACHE-2.0.txt "$stage/$bundle/licenses/gpui-input-APACHE-2.0.txt"
    install -Dm644 skills/preen/SKILL.md "$stage/$bundle/skills/preen/SKILL.md"
    tar -czf "$stage/$name" -C "$stage" "$bundle"
    mv -- "$stage/$name" "$dest/$name"
fi
printf '%s\n' "$dest/$name"
