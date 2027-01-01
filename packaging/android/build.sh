#!/bin/sh
# Собрать Kamerton для Android (arm64).
# Запуск: packaging/android/build.sh [куда положить apk]
# Локальные инструменты: $KAMERTON_ANDROID (по умолчанию ~/.local/share/kamerton-android) с папками
#   sdk/platforms/android-36, sdk/build-tools/36.0.0, sdk/ndk/*, jdk и, если Rust ставился отдельно, rustup и cargo.
# В CI можно задать готовые JAVA_HOME, ANDROID_HOME, ANDROID_NDK_ROOT и переменные подписи:
#   KAMERTON_KEYSTORE, KAMERTON_KEYSTORE_PASSWORD (или KAMERTON_KEYSTORE_PASS_FILE), KAMERTON_KEY_ALIAS.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
tools=${KAMERTON_ANDROID:-$HOME/.local/share/kamerton-android}
out=${CARGO_TARGET_DIR:-$root/target}/apk
apk=${1:-$out/kamerton.apk}
api=28

: "${JAVA_HOME:=$tools/jdk}"
: "${ANDROID_HOME:=$tools/sdk}"
: "${ANDROID_PLATFORM:=android-36}"
: "${ANDROID_BUILD_TOOLS_VERSION:=36.0.0}"
export JAVA_HOME ANDROID_HOME ANDROID_PLATFORM ANDROID_BUILD_TOOLS_VERSION

if [ -z "${ANDROID_NDK_ROOT:-}" ]; then
    ANDROID_NDK_ROOT=$(ls -d "$ANDROID_HOME"/ndk/* | sort -V | tail -1)
fi
export ANDROID_NDK_ROOT ANDROID_NDK_HOME="$ANDROID_NDK_ROOT" ANDROID_NDK="$ANDROID_NDK_ROOT"

if [ -d "$tools/rustup" ]; then export RUSTUP_HOME="$tools/rustup"; PATH="$tools/cargo/bin:$PATH"; fi
export PATH="$JAVA_HOME/bin:$PATH"
llvm=$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64
export CC_aarch64_linux_android="$llvm/bin/aarch64-linux-android$api-clang"
export CXX_aarch64_linux_android="$llvm/bin/aarch64-linux-android$api-clang++"
export AR_aarch64_linux_android="$llvm/bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android="--sysroot=$llvm/sysroot --target=aarch64-linux-android$api"

bt=$ANDROID_HOME/build-tools/$ANDROID_BUILD_TOOLS_VERSION
jar=$ANDROID_HOME/platforms/$ANDROID_PLATFORM/android.jar

cd "$root"
# Библиотека нужна только телефону, поэтому её вид задаётся здесь, а не в Cargo.toml.
# `-z defs`: нехватка символов должна ломать сборку, а не запуск на телефоне. Для Skia нужен NDK r30 или новее.
cargo rustc --release --locked -p kamerton --lib --crate-type cdylib --target aarch64-linux-android -- -Clink-arg=-Wl,-z,defs
lib=${CARGO_TARGET_DIR:-$root/target}/aarch64-linux-android/release/libkamerton_app.so

rm -rf "$out/work"
mkdir -p "$out/work/gen" "$out/work/classes" "$out/work/dex" "$out/work/root/lib/arm64-v8a"

version=${KAMERTON_VERSION_NAME:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
# Детерминированный versionCode из SemVer: MAJOR*1_000_000 + MINOR*10_000 + PATCH*100 + суффикс (99 для стабильного релиза).
# Так pre-release (например 0.1.0-rc.1 -> 10001) всегда обновится на стабильный 0.1.0 (-> 10099), и нет зависимости от git-истории.
if [ -n "${KAMERTON_VERSION_CODE:-}" ]; then
    version_code=$KAMERTON_VERSION_CODE
else
    base_ver=${version%%-*}
    pre_part=""
    case "$version" in
        *-*) pre_part=${version#*-} ;;
    esac
    IFS=. read -r v_maj v_min v_pat <<EOF
$base_ver
EOF
    v_maj=${v_maj:-0}; v_min=${v_min:-0}; v_pat=${v_pat:-0}
    if [ -z "$pre_part" ]; then
        v_pre=99
    else
        # Первое число в pre-release (например rc.1 -> 1, beta.2 -> 2), ограничено 1..98.
        v_pre=$(printf '%s' "$pre_part" | sed -n 's/[^0-9]*\([0-9][0-9]*\).*/\1/p')
        v_pre=${v_pre:-1}
        [ "$v_pre" -gt 98 ] && v_pre=98
        [ "$v_pre" -lt 1 ] && v_pre=1
    fi
    version_code=$((v_maj * 1000000 + v_min * 10000 + v_pat * 100 + v_pre))
fi

"$bt/aapt2" compile --dir "$here/res" -o "$out/work/res.zip"
"$bt/aapt2" link -o "$out/work/base.apk" -I "$jar" --manifest "$here/AndroidManifest.xml" --java "$out/work/gen" \
    --min-sdk-version $api --target-sdk-version 36 \
    --version-code "$version_code" --version-name "$version" "$out/work/res.zip"
find "$here/java" "$out/work/gen" -name '*.java' > "$out/work/sources"
javac -nowarn -Xlint:-options -source 17 -target 17 -classpath "$jar" -d "$out/work/classes" "@$out/work/sources"
find "$out/work/classes" -name '*.class' > "$out/work/list"
"$bt/d8" --release --min-api $api --lib "$jar" --output "$out/work/dex" "@$out/work/list"

cp "$lib" "$out/work/root/lib/arm64-v8a/"
cp "$out/work/dex/classes.dex" "$out/work/root/"
cp "$out/work/base.apk" "$out/work/unaligned.apk"
(cd "$out/work/root" && jar --update --no-compress --no-manifest --file "$out/work/unaligned.apk" classes.dex lib)
"$bt/zipalign" -f -P 16 4 "$out/work/unaligned.apk" "$out/work/aligned.apk"

# Ключ подписи хранится вне проекта. Потеряешь его — обновить приложение поверх не выйдет.
key_alias=${KAMERTON_KEY_ALIAS:-kamerton}
if [ -n "${KAMERTON_KEYSTORE:-}" ]; then
    key=$KAMERTON_KEYSTORE
    if [ -n "${KAMERTON_KEYSTORE_PASSWORD:-}" ]; then
        ks_pass="env:KAMERTON_KEYSTORE_PASSWORD"
    elif [ -n "${KAMERTON_KEYSTORE_PASS_FILE:-}" ]; then
        ks_pass="file:$KAMERTON_KEYSTORE_PASS_FILE"
    else
        echo "задай KAMERTON_KEYSTORE_PASSWORD или KAMERTON_KEYSTORE_PASS_FILE" >&2
        exit 1
    fi
elif [ "${CI:-}" = "true" ]; then
    echo "в CI обязательно задать KAMERTON_KEYSTORE и KAMERTON_KEYSTORE_PASSWORD" >&2
    exit 1
else
    key=$tools/signing/kamerton.p12
    ks_pass="file:$tools/signing/password"
    if [ ! -f "$key" ]; then
        mkdir -p "$tools/signing"; chmod 700 "$tools/signing"
        (umask 077; head -c 24 /dev/urandom | base64 > "$tools/signing/password")
        keytool -genkeypair -keystore "$key" -storetype PKCS12 -storepass:file "$tools/signing/password" -alias "$key_alias" \
            -keyalg RSA -keysize 3072 -validity 10000 -dname "CN=Kamerton" 2>/dev/null
        chmod 600 "$key"
    fi
fi

mkdir -p "$(dirname "$apk")"
"$bt/apksigner" sign --ks "$key" --ks-key-alias "$key_alias" --ks-pass "$ks_pass" --out "$apk" "$out/work/aligned.apk"
echo "готово: $apk (versionName=$version, versionCode=$version_code)"
