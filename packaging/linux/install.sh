#!/bin/sh
# Установить Kamerton текущему пользователю: программа в ~/.local/bin, ярлык и значок.
# Запуск: packaging/linux/install.sh [путь к программе]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
src=$(realpath "${1:-$root/target/release/kamerton}")
[ -x "$src" ] || { echo "нет программы: $src" >&2; exit 1; }
bin=$HOME/.local/bin/kamerton
data=${XDG_DATA_HOME:-$HOME/.local/share}

# Через временное имя: работающая программа не мешает замене.
if [ "$src" != "$(realpath -m "$bin")" ]; then
    install -Dm755 "$src" "$bin.new"
    mv -f "$bin.new" "$bin"
fi
install -Dm644 "$root/kamerton_logo.svg" "$data/icons/hicolor/scalable/apps/kamerton.svg"
install -Dm644 "$root/app/ui/art/icon.png" "$data/icons/hicolor/128x128/apps/kamerton.png"
mkdir -p "$data/applications"
awk -v bin="$bin" '/^Exec=/ { print "Exec=\"" bin "\""; next } { print }' "$here/kamerton.desktop" > "$data/applications/kamerton.desktop"
# Обновить кэш меню, если есть чем.
update-desktop-database "$data/applications" 2>/dev/null || true
if [ -f "$data/icons/hicolor/icon-theme.cache" ]; then gtk-update-icon-cache -qtf "$data/icons/hicolor" 2>/dev/null || true; fi
echo "готово: $bin, $data/applications/kamerton.desktop"
