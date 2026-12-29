package com.radetski.kamerton;

import android.app.NativeActivity;
import android.media.AudioManager;
import android.os.Bundle;

/** Окно приложения. Всё содержимое рисует Slint. */
public class MainActivity extends NativeActivity {
    static {
        // Окно загружает библиотеку само, но нативные методы Bridge видны только после этого вызова.
        System.loadLibrary("kamerton_app");
    }

    @Override
    protected void onCreate(Bundle state) {
        Bridge.attach(this);
        setVolumeControlStream(AudioManager.STREAM_MUSIC);
        super.onCreate(state);
    }

    /** Slint закрывает окно, когда «Назад» никто не обработал, а с ним оборвалась бы и музыка. */
    @Override
    public void finish() {
        Bridge.onBack();
    }

    @Override
    protected void onDestroy() {
        Bridge.detach(this);
        super.onDestroy();
    }
}
