# Kamerton

Лёгкий музыкальный плеер с единым интерфейсом для YouTube Music и Spotify. Написан на Rust + Slint без веб-движка, с акцентом на низкое потребление памяти и плавную работу на компьютере и телефоне.

## Возможности

- **Несколько сервисов в одном плеере:** YouTube Music и Spotify с независимыми очередями и сохранением позиции воспроизведения.
- **Синхронизированные тексты песен:** поддержка пословной подсветки, сдвига таймингов, визуальных эффектов и нескольких источников текстов.
- **Офлайн-загрузки (YouTube Music):** сохранение треков, альбомов и плейлистов на диск с лимитом места.
- **Статистика прослушиваний:** локальная история без отправки данных наружу.
- **Плавный звук:** crossfade, мягкие паузы и переходы, системная интеграция (MPRIS и трей на Linux, уведомление и экран блокировки на Android).
- **Встроенные обновления:** проверка новых релизов на GitHub с проверкой SHA-256 и обновлением в один клик.

## Установка

Готовые сборки публикуются на странице [GitHub Releases](https://github.com/ZloyRadetski/kamerton/releases).

### Linux (AppImage)

1. Скачайте `kamerton-vX.Y.Z-linux-x86_64.AppImage`.
2. Сделайте файл исполняемым и запустите:
   ```sh
   chmod +x kamerton-vX.Y.Z-linux-x86_64.AppImage
   ./kamerton-vX.Y.Z-linux-x86_64.AppImage
   ```
   Опционально: для анимированных обложек и клипов нужен `ffmpeg` в `PATH`.

### Windows

1. Скачайте `kamerton-vX.Y.Z-windows-x86_64.zip`.
2. Распакуйте в любую папку (например, `%LOCALAPPDATA%\Kamerton`) и запустите `kamerton.exe`.

### Android

1. Скачайте `kamerton-vX.Y.Z-android-arm64.apk` (64-битные устройства `arm64-v8a`, Android 9+).
2. Установите APK, разрешив установку из браузера или файлового менеджера.

## Важно про сервисы

- **YouTube Music:** используется внутренний API YouTube, как в других открытых клиентах. Это может противоречить условиям использования YouTube. Для стабильного воспроизведения рекомендуется YouTube Premium.
- **Spotify:** воспроизведение работает через официальный движок Spotify **Soloist**. Kamerton не распространяет и не скачивает Soloist — пользователь скачивает его самостоятельно и указывает свой Spotify Client ID (требуется подписка Spotify Premium).

## Сборка из исходников

Требуется Rust `1.101+`.

### Linux

```sh
# Зависимости для сборки (Ubuntu / Debian):
sudo apt install libasound2-dev libfontconfig1-dev pkg-config

cargo build --release --locked -p kamerton
```

### Windows

```powershell
cargo build --release --locked -p kamerton
```

### Android (`arm64-v8a`)

Понадобятся JDK 17+, Android SDK (`android-36`, `build-tools 36.0.0`, NDK), `libclang` и target `aarch64-linux-android`:

```sh
packaging/android/build.sh
```

## Лицензия

Распространяется под лицензией **GNU General Public License v3.0** — см. [LICENSE](LICENSE).
Шрифты Onest и Unbounded используются под лицензией SIL Open Font License 1.1 (`app/ui/fonts/`).
