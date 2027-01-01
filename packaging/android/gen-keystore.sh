#!/bin/sh
# Создать постоянный релизный ключ подписи Android (PKCS12) вне репозитория
# и показать команды для добавления секретов в GitHub Actions.
# Запуск: packaging/android/gen-keystore.sh [папка для ключа]
set -eu
dir=${1:-${KAMERTON_ANDROID:-$HOME/.local/share/kamerton-android}/signing}
key="$dir/kamerton-release.p12"
pass_file="$dir/release-password"
alias_name="kamerton"

if [ -e "$key" ]; then
    echo "ключ уже существует: $key" >&2
    echo "если хочешь пересоздать — сначала перенеси или удали существующий файл вручную." >&2
    exit 1
fi

keytool_bin=${KEYTOOL:-$(command -v keytool || true)}
if [ -z "$keytool_bin" ] && [ -x "${KAMERTON_ANDROID:-$HOME/.local/share/kamerton-android}/jdk/bin/keytool" ]; then
    keytool_bin="${KAMERTON_ANDROID:-$HOME/.local/share/kamerton-android}/jdk/bin/keytool"
fi
if [ -z "$keytool_bin" ]; then
    echo "не найден keytool (установи JDK или задай KEYTOOL=/путь/к/keytool)" >&2
    exit 1
fi

mkdir -p "$dir"
chmod 700 "$dir"
(umask 077; head -c 32 /dev/urandom | base64 | tr -d '\n' > "$pass_file")

"$keytool_bin" -genkeypair \
    -keystore "$key" \
    -storetype PKCS12 \
    -storepass:file "$pass_file" \
    -alias "$alias_name" \
    -keyalg RSA \
    -keysize 4096 \
    -validity 10000 \
    -dname "CN=Kamerton"
chmod 600 "$key"

cat <<EOF

Готово:
  Ключ:   $key
  Пароль: $pass_file
  Alias:  $alias_name

ВАЖНО: сохрани резервную копию $key и $pass_file в надёжном месте.
Потеря этого ключа сделает невозможным обновление APK поверх установленных версий.

Добавить секреты в GitHub через gh CLI:
  base64 -w0 "$key" | gh secret set ANDROID_KEYSTORE_BASE64
  gh secret set ANDROID_KEYSTORE_PASSWORD < "$pass_file"
  printf '%s' "$alias_name" | gh secret set ANDROID_KEY_ALIAS
EOF
