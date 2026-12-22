#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ $(uname -s) == Darwin ]] || { echo 'Build this package on macOS.' >&2; exit 1; }
if [[ -z "${BINDGEN_EXTRA_CLANG_ARGS:-}" ]] && command -v xcrun >/dev/null 2>&1; then
    export BINDGEN_EXTRA_CLANG_ARGS="-isysroot $(xcrun --sdk macosx --show-sdk-path)"
fi
id=$(cargo pkgid --locked)
version=${id##*@}
[[ ${1:-v$version} == "v$version" ]] || { echo 'Release version mismatch.' >&2; exit 1; }
case $(uname -m) in
    arm64) arch=aarch64 ;;
    x86_64) arch=x86_64 ;;
    *) exit 1 ;;
esac
build_dir=${CARGO_TARGET_DIR:-target}
PREEN_RELEASE_BUILD=dmg cargo build --release --locked --bin preen --target-dir "$build_dir"
binary="$build_dir/release/preen"
[[ $("$binary" --version) == "Preen $version" ]]
dest="$PWD/target/dist"
mkdir -p "$dest"
stage=$(mktemp -d "$dest/.preen-mac.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
app="$stage/image/Preen.app"
resources="$app/Contents/Resources"
mkdir -p "$app/Contents/MacOS" "$resources/skills/preen" "$resources/licenses" "$stage/Preen.iconset"
install -m755 "$binary" "$app/Contents/MacOS/preen"
cp skills/preen/SKILL.md "$resources/skills/preen/"
cp licenses/gpui-input-APACHE-2.0.txt "$resources/licenses/"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" assets/icon.png --out "$stage/Preen.iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" assets/icon.png --out "$stage/Preen.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$stage/Preen.iconset" -o "$resources/Preen.icns"
cp packaging/macos/Info.plist "$app/Contents/Info.plist"
if [[ -x /usr/libexec/PlistBuddy ]]; then
    /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" "$app/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleVersion $version" "$app/Contents/Info.plist"
fi
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
ln -s /Applications "$stage/image/Applications"
name="preen-$version-macos-$arch.dmg"
sudo mdutil -i off "$stage/image" >/dev/null 2>&1 || true
sync
dmg_ok=0
for attempt in 1 2 3 4 5; do
    rm -f "$stage/$name"
    if hdiutil create -quiet -format UDZO -volname Preen -srcfolder "$stage/image" "$stage/$name"; then
        dmg_ok=1
        break
    fi
    echo "hdiutil create failed on attempt ${attempt}/5 (macOS diskimages-helper / Spotlight race); retrying in $((attempt * 3))s..." >&2
    sleep $((attempt * 3))
done
[[ $dmg_ok -eq 1 ]]
hdiutil verify "$stage/$name"
mv "$stage/$name" "$dest/$name"
