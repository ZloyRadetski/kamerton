#!/bin/sh
# Добавить Kamerton в меню программ текущего пользователя: ярлык и значок.
# Запуск: packaging/linux/install.sh [путь к программе]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
bin=$(realpath "${1:-$root/target/release/kamerton}")
[ -x "$bin" ] || { echo "нет программы: $bin" >&2; exit 1; }
data=${XDG_DATA_HOME:-$HOME/.local/share}

install -Dm644 "$root/kamerton_logo.svg" "$data/icons/hicolor/scalable/apps/kamerton.svg"
install -Dm644 "$root/app/ui/art/icon.png" "$data/icons/hicolor/128x128/apps/kamerton.png"
mkdir -p "$data/applications"
awk -v bin="$bin" '/^Exec=/ { print "Exec=\"" bin "\""; next } { print }' "$here/kamerton.desktop" > "$data/applications/kamerton.desktop"
# Обновить кэш меню, если есть чем.
update-desktop-database "$data/applications" 2>/dev/null || true
if [ -f "$data/icons/hicolor/icon-theme.cache" ]; then gtk-update-icon-cache -qtf "$data/icons/hicolor" 2>/dev/null || true; fi
echo "готово: $data/applications/kamerton.desktop"
