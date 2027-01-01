#!/bin/sh
# Собрать Kamerton в формате AppImage (Linux x86_64).
# Запуск: packaging/linux/build-appimage.sh [путь к бинарнику] [куда положить AppImage]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
version=${KAMERTON_VERSION_NAME:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)}
src=$(realpath "${1:-${CARGO_TARGET_DIR:-$root/target}/release/kamerton}")
out_dir=${CARGO_TARGET_DIR:-$root/target}/appimage
out=${2:-$out_dir/kamerton-v$version-linux-x86_64.AppImage}

[ -x "$src" ] || { echo "нет исполняемого файла: $src" >&2; exit 1; }

tool=${APPIMAGETOOL:-appimagetool}
if ! command -v "$tool" >/dev/null 2>&1 && [ ! -x "$tool" ]; then
    echo "не найден appimagetool (задай APPIMAGETOOL или добавь в PATH)" >&2
    exit 1
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/kamerton-appimage.XXXXXX")
trap 'rm -rf "$work"' EXIT
appdir="$work/Kamerton.AppDir"

mkdir -p \
    "$appdir/usr/bin" \
    "$appdir/usr/share/applications" \
    "$appdir/usr/share/icons/hicolor/scalable/apps" \
    "$appdir/usr/share/icons/hicolor/128x128/apps" \
    "$appdir/usr/share/licenses/kamerton"

install -m755 "$src" "$appdir/usr/bin/kamerton"
install -m644 "$here/kamerton.desktop" "$appdir/kamerton.desktop"
install -m644 "$here/kamerton.desktop" "$appdir/usr/share/applications/kamerton.desktop"
install -m644 "$root/kamerton_logo.svg" "$appdir/kamerton.svg"
install -m644 "$root/kamerton_logo.svg" "$appdir/usr/share/icons/hicolor/scalable/apps/kamerton.svg"
install -m644 "$root/app/ui/art/icon.png" "$appdir/kamerton.png"
install -m644 "$root/app/ui/art/icon.png" "$appdir/usr/share/icons/hicolor/128x128/apps/kamerton.png"
ln -s kamerton.png "$appdir/.DirIcon"
if [ -f "$root/LICENSE" ]; then
    install -m644 "$root/LICENSE" "$appdir/usr/share/licenses/kamerton/LICENSE"
fi

cat > "$appdir/AppRun" <<'EOF'
#!/bin/sh
set -eu
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/kamerton" "$@"
EOF
chmod 755 "$appdir/AppRun"

mkdir -p "$(dirname "$out")"
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$tool" --no-appstream "$appdir" "$out"
chmod 755 "$out"
echo "готово: $out"
