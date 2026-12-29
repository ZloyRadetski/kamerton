package com.radetski.kamerton;

import android.app.Activity;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.WindowInsets;
import android.webkit.CookieManager;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;

/** Страница входа Google. Отдаёт приложению только cookie YouTube Music и забывает их. */
public class LoginActivity extends Activity {
    private static final String SITE = "https://music.youtube.com";
    private static final String START =
            "https://accounts.google.com/ServiceLogin?service=youtube&uilel=3&passive=true&continue=https%3A%2F%2Fmusic.youtube.com%2F";

    private final Handler handler = new Handler(Looper.getMainLooper());
    private WebView web;
    private boolean done;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        FrameLayout root = new FrameLayout(this);
        web = new WebView(this);
        root.addView(web);
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            if (android.os.Build.VERSION.SDK_INT >= 30) {
                android.graphics.Insets bars = insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout() | WindowInsets.Type.ime());
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom);
            }
            return insets;
        });
        setContentView(root);

        web.getSettings().setJavaScriptEnabled(true);
        web.getSettings().setDomStorageEnabled(true);
        web.getSettings().setAllowFileAccess(false);
        web.getSettings().setAllowContentAccess(false);
        // Без своего клиента ссылки уходили бы в браузер.
        web.setWebViewClient(new WebViewClient());
        CookieManager.getInstance().setAcceptThirdPartyCookies(web, true);
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(0, this::goBack);
        }
        CookieManager.getInstance().removeAllCookies(ignored -> {
            if (web != null) {
                web.loadUrl(START);
                handler.postDelayed(this::check, 500);
            }
        });
    }

    @Override
    public void onBackPressed() {
        goBack();
    }

    private void goBack() {
        if (web != null && web.canGoBack()) {
            web.goBack();
        } else {
            finish();
        }
    }

    private void check() {
        if (web == null || done) {
            return;
        }
        String url = web.getUrl();
        String cookies = CookieManager.getInstance().getCookie(SITE);
        boolean home = url != null && "music.youtube.com".equals(Uri.parse(url).getHost());
        if (home && cookies != null && cookies.contains("SAPISID=") && cookies.contains("LOGIN_INFO=")) {
            done = true;
            Bridge.finishLogin(cookies);
            finish();
            return;
        }
        handler.postDelayed(this::check, 500);
    }

    @Override
    protected void onDestroy() {
        handler.removeCallbacksAndMessages(null);
        if (!done) {
            Bridge.finishLogin(null);
        }
        web.stopLoading();
        web.destroy();
        web = null;
        // Вход дальше живёт только в приложении: вторая копия сменила бы его cookie.
        CookieManager.getInstance().removeAllCookies(null);
        WebStorage.getInstance().deleteAllData();
        super.onDestroy();
    }
}
