#!/usr/bin/env bash
set -euo pipefail
root=$1 arch=$2 output=$3
case $arch in
    x86_64) digest=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
    aarch64) digest=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
    *) echo "Unsupported AppImage architecture: $arch" >&2; exit 1 ;;
esac
runtime="$output.runtime"
curl -fsSL --retry 3 "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$arch" -o "$runtime"
echo "$digest  $runtime" | sha256sum -c -
app_id=dev.preen.desktop
sed 's|^Exec=/usr/bin/preen$|Exec=preen|' "$root/usr/share/applications/$app_id.desktop" > "$root/$app_id.desktop"
ln -s usr/bin/preen "$root/AppRun"
ln -s "usr/share/icons/hicolor/512x512/apps/$app_id.png" "$root/$app_id.png"
ln -s "$app_id.png" "$root/.DirIcon"

binary="$root/usr/bin/preen"
libraries=$(ldd "$binary")
bundled_any=0
while read -r soname arrow path _; do
    case "$soname" in
        libxcb*.so.*|libxkbcommon*.so.*|libXau.so.*|libXdmcp.so.*|libbsd.so.*|libmd.so.*)
            [[ $arrow == '=>' && -f $path ]]
            mkdir -p "$root/usr/lib"
            install -m644 "$path" "$root/usr/lib/$soname"
            patchelf --set-rpath '$ORIGIN' "$root/usr/lib/$soname"
            real=$(realpath "$path")
            owner=$(dpkg-query -S "$real" 2>/dev/null || dpkg-query -S "/${real#/usr/}")
            package=${owner%%:*}
            if [[ -f "/usr/share/doc/$package/copyright" ]]; then
                install -Dm644 "/usr/share/doc/$package/copyright" "$root/usr/share/doc/$package/copyright"
            fi
            bundled_any=1
            ;;
    esac
done <<< "$libraries"
if [[ $bundled_any -eq 1 ]]; then
    patchelf --set-rpath '$ORIGIN/../lib' "$binary"
fi
mksquashfs "$root" "$output.squashfs" -noappend -all-root -comp gzip -no-progress
cat "$runtime" "$output.squashfs" > "$output"
chmod 755 "$output"
