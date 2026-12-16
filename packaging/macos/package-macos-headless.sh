#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ $(uname -s) == Darwin ]] || { echo 'Build macOS packages on macOS.' >&2; exit 1; }
id=$(cargo pkgid --locked)
version=${id##*@}
[[ ${1:-v$version} == "v$version" ]] || { echo 'Release version mismatch.' >&2; exit 1; }
arch=${RELEASE_ARCH:-$(uname -m)}
[[ $arch == arm64 ]] && arch=aarch64
build_dir=${CARGO_TARGET_DIR:-target}
PREEN_RELEASE_BUILD=headless cargo build --release --locked --no-default-features --bin preen --target-dir "$build_dir"
binary="$build_dir/release/preen"
[[ $("$binary" --version) == "Preen $version" ]]
dest="${PREEN_DIST_DIR:-$PWD/target/dist}"
mkdir -p "$dest"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
bundle="preen-${version}-macos-${arch}-headless"
name="${bundle}.tar.gz"
mkdir -p "$stage/$bundle/skills/preen"
install -m755 "$binary" "$stage/$bundle/preen"
strip -x "$stage/$bundle/preen" 2>/dev/null || true
cp skills/preen/SKILL.md "$stage/$bundle/skills/preen/"
if "$stage/$bundle/preen" --has-gui; then
    echo "Headless macOS binary unexpectedly compiled with GUI feature!" >&2
    exit 1
fi
tar -czf "$dest/$name" -C "$stage" "$bundle"
printf '%s\n' "$dest/$name"
