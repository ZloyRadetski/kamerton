#!/bin/sh
# Собрать Kamerton для Android (arm64).
# Запуск: packaging/android/build.sh [куда положить apk]
# Инструменты: $KAMERTON_ANDROID (по умолчанию ~/.local/share/kamerton-android) с папками
#   sdk/platforms/android-36, sdk/build-tools/36.0.0, sdk/ndk/*, jdk и, если Rust ставился отдельно, rustup и cargo.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
tools=${KAMERTON_ANDROID:-$HOME/.local/share/kamerton-android}
out=${CARGO_TARGET_DIR:-$root/target}/apk
apk=${1:-$out/kamerton.apk}
api=28

export JAVA_HOME="$tools/jdk" ANDROID_HOME="$tools/sdk"
ANDROID_NDK_ROOT=$(ls -d "$ANDROID_HOME"/ndk/* | tail -1)
export ANDROID_NDK_ROOT ANDROID_NDK_HOME="$ANDROID_NDK_ROOT" ANDROID_NDK="$ANDROID_NDK_ROOT"
export ANDROID_PLATFORM=android-36 ANDROID_BUILD_TOOLS_VERSION=36.0.0
if [ -d "$tools/rustup" ]; then export RUSTUP_HOME="$tools/rustup"; PATH="$tools/cargo/bin:$PATH"; fi
export PATH="$JAVA_HOME/bin:$PATH"
llvm=$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64
export CC_aarch64_linux_android="$llvm/bin/aarch64-linux-android$api-clang"
export CXX_aarch64_linux_android="$llvm/bin/aarch64-linux-android$api-clang++"
export AR_aarch64_linux_android="$llvm/bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android="--sysroot=$llvm/sysroot --target=aarch64-linux-android$api"

bt=$ANDROID_HOME/build-tools/36.0.0
jar=$ANDROID_HOME/platforms/android-36/android.jar

cd "$root"
# Библиотека нужна только телефону, поэтому её вид задаётся здесь, а не в Cargo.toml.
# `-z defs`: нехватка символов должна ломать сборку, а не запуск на телефоне. Для Skia нужен NDK r30 или новее.
cargo rustc --release --locked -p kamerton --lib --crate-type cdylib --target aarch64-linux-android -- -Clink-arg=-Wl,-z,defs
lib=${CARGO_TARGET_DIR:-$root/target}/aarch64-linux-android/release/libkamerton_app.so

rm -rf "$out/work"
mkdir -p "$out/work/gen" "$out/work/classes" "$out/work/dex" "$out/work/root/lib/arm64-v8a"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
"$bt/aapt2" compile --dir "$here/res" -o "$out/work/res.zip"
"$bt/aapt2" link -o "$out/work/base.apk" -I "$jar" --manifest "$here/AndroidManifest.xml" --java "$out/work/gen" \
    --min-sdk-version $api --target-sdk-version 36 \
    --version-code "$(git rev-list --count HEAD)" --version-name "$version" "$out/work/res.zip"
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
key=$tools/signing/kamerton.p12
if [ ! -f "$key" ]; then
    mkdir -p "$tools/signing"; chmod 700 "$tools/signing"
    (umask 077; head -c 24 /dev/urandom | base64 > "$tools/signing/password")
    keytool -genkeypair -keystore "$key" -storetype PKCS12 -storepass:file "$tools/signing/password" -alias kamerton \
        -keyalg RSA -keysize 3072 -validity 10000 -dname "CN=Kamerton" 2>/dev/null
    chmod 600 "$key"
fi
mkdir -p "$(dirname "$apk")"
"$bt/apksigner" sign --ks "$key" --ks-pass "file:$tools/signing/password" --out "$apk" "$out/work/aligned.apk"
echo "готово: $apk"
