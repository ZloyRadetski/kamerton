package com.radetski.kamerton;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.ActivityNotFoundException;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageInstaller;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import java.io.File;
import java.io.FileInputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.util.Arrays;
import java.util.Locale;
import java.util.concurrent.CompletableFuture;
import javax.crypto.AEADBadTagException;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** Связь с Rust. Статические методы зовёт нативный код из любых потоков. */
final class Bridge {
    static final int PLAY = 0;
    static final int PAUSE = 1;
    static final int NEXT = 2;
    static final int PREVIOUS = 3;
    static final int SEEK = 4;

    private static final String KEY = "kamerton.secrets";
    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    private static volatile Context app;
    private static volatile Activity activity;
    private static CompletableFuture<String> login;

    private Bridge() {}

    /** Команда из уведомления, с экрана блокировки или наушников. */
    static native void onCommand(int command, long argument);

    /** «Назад» нажали, а в окне его никто не обработал. */
    static native void onBack();

    /** Итог установки APK через PackageInstaller: 0 — успех, 1 — отменено, 2 — ошибка. */
    static native void onUpdateResult(int status, String message);

    static void notifyUpdateResult(int status, String message) {
        try {
            onUpdateResult(status, message != null ? message : "");
        } catch (UnsatisfiedLinkError ignored) {
            // Библиотека может быть ещё не загружена, если процесс пересоздался.
        }
    }

    /** Плоскости кадра для Film. Буферы живут только во время вызова. */
    static native void onPicture(long place, ByteBuffer y, ByteBuffer u, ByteBuffer v, int yRow, int colorRow, int colorStep,
            int width, int height);

    static Object filmOpen(String address, String headers, boolean looped, long startMs) throws Exception {
        return new Film(address, headers, looped, startMs);
    }

    static long filmNext(Object film, long from, long place) throws Exception {
        return ((Film) film).next(from, place);
    }

    static void filmClose(Object film) {
        ((Film) film).close();
    }

    static void attach(Activity owner) {
        app = owner.getApplicationContext();
        activity = owner;
    }

    static void detach(Activity owner) {
        if (activity == owner) {
            activity = null;
        }
        app.stopService(new Intent(app, PlaybackService.class));
    }

    static String language() {
        return Locale.getDefault().getLanguage();
    }

    static void toBackground() {
        MAIN.post(() -> {
            Activity current = activity;
            if (current != null) {
                current.moveTaskToBack(true);
            }
        });
    }

    static void openUrl(String url) {
        if (!url.startsWith("https://")) {
            return;
        }
        MAIN.post(() -> {
            try {
                app.startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            } catch (ActivityNotFoundException ignored) {
                // Браузера нет — открывать нечем.
            }
        });
    }

    static void haptic() {
        MAIN.post(() -> {
            Activity current = activity;
            if (current != null && current.getWindow() != null) {
                current.getWindow().getDecorView().performHapticFeedback(
                        android.view.HapticFeedbackConstants.LONG_PRESS);
            }
        });
    }

    /**
     * Запустить системную установку скачанного APK через PackageInstaller.
     * Возвращает: 0 — сессия передана системе, 1 — нужно разрешение на установку из этого источника.
     */
    static int installApk(String path) throws Exception {
        Context ctx = app;
        if (ctx == null) {
            throw new IllegalStateException("нет контекста приложения");
        }
        if (!ctx.getPackageManager().canRequestPackageInstalls()) {
            Intent settings = new Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:" + ctx.getPackageName()))
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            MAIN.post(() -> {
                try {
                    ctx.startActivity(settings);
                } catch (ActivityNotFoundException ignored) {
                }
            });
            return 1;
        }
        File file = new File(path);
        PackageInstaller installer = ctx.getPackageManager().getPackageInstaller();
        PackageInstaller.SessionParams params =
                new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setSize(file.length());
        int sessionId = installer.createSession(params);
        PackageInstaller.Session session = installer.openSession(sessionId);
        try {
            try (InputStream in = new FileInputStream(file);
                 OutputStream out = session.openWrite("kamerton.apk", 0, file.length())) {
                byte[] buf = new byte[65536];
                int n;
                while ((n = in.read(buf)) >= 0) {
                    out.write(buf, 0, n);
                }
                session.fsync(out);
            }
            int flags = PendingIntent.FLAG_UPDATE_CURRENT;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                flags |= PendingIntent.FLAG_MUTABLE;
            }
            Intent callback = new Intent(ctx, UpdateReceiver.class);
            PendingIntent pending = PendingIntent.getBroadcast(ctx, sessionId, callback, flags);
            session.commit(pending.getIntentSender());
        } catch (Exception e) {
            session.abandon();
            throw e;
        } finally {
            session.close();
        }
        return 0;
    }

    /** Показать окно входа и дождаться cookie. null — окно закрыли. */
    static String login() throws Exception {
        CompletableFuture<String> result = new CompletableFuture<>();
        synchronized (Bridge.class) {
            if (login != null) {
                login.complete(null);
            }
            login = result;
        }
        MAIN.post(() -> {
            Activity current = activity;
            if (current == null) {
                result.complete(null);
            } else {
                current.startActivity(new Intent(current, LoginActivity.class));
            }
        });
        return result.get();
    }

    static synchronized void finishLogin(String cookies) {
        if (login != null) {
            login.complete(cookies);
            login = null;
        }
    }

    static void update(boolean present, boolean playing, boolean buffering, String title, String artist, String album,
            String artwork, long duration, long position) {
        MAIN.post(() -> PlaybackService.update(app,
                new Playback(present, playing, buffering, title, artist, album, artwork, duration, position)));
    }

    // Секреты лежат в личной папке приложения, зашифрованные ключом, который не покидает хранилище ключей телефона.

    static synchronized String secretGet(String name) throws Exception {
        String stored = secrets().getString(name, null);
        if (stored == null) {
            return null;
        }
        byte[] data = Base64.decode(stored, Base64.NO_WRAP);
        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, data, 0, 12));
            cipher.updateAAD(name.getBytes(StandardCharsets.UTF_8));
            return new String(cipher.doFinal(data, 12, data.length - 12), StandardCharsets.UTF_8);
        } catch (AEADBadTagException lost) {
            // Ключ сменился, и прочитать запись уже нельзя: нужен новый вход.
            secrets().edit().remove(name).commit();
            return null;
        }
    }

    static synchronized void secretSet(String name, String value) throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, key());
        cipher.updateAAD(name.getBytes(StandardCharsets.UTF_8));
        byte[] body = cipher.doFinal(value.getBytes(StandardCharsets.UTF_8));
        byte[] iv = cipher.getIV();
        byte[] data = Arrays.copyOf(iv, iv.length + body.length);
        System.arraycopy(body, 0, data, iv.length, body.length);
        store(secrets().edit().putString(name, Base64.encodeToString(data, Base64.NO_WRAP)));
    }

    static synchronized void secretDelete(String name) throws Exception {
        store(secrets().edit().remove(name));
    }

    private static void store(SharedPreferences.Editor editor) throws GeneralSecurityException {
        if (!editor.commit()) {
            throw new GeneralSecurityException("не удалось записать");
        }
    }

    private static SharedPreferences secrets() {
        return app.getSharedPreferences("secrets", Context.MODE_PRIVATE);
    }

    private static SecretKey key() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        SecretKey existing = (SecretKey) store.getKey(KEY, null);
        if (existing != null) {
            return existing;
        }
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(KEY, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return generator.generateKey();
    }
}
