package com.radetski.kamerton;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/** Держит музыку живой в фоне: уведомление, экран блокировки, наушники, звонки. Работает в главном потоке. */
public class PlaybackService extends Service {
    private static final String CHANNEL = "playback";
    private static final int NOTIFICATION = 1;
    /** Сколько держать уведомление на паузе. */
    private static final long IDLE_MS = 10 * 60 * 1000;

    private static PlaybackService running;
    private static boolean starting;
    private static Playback current;

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final ExecutorService loader = Executors.newSingleThreadExecutor();
    private final Runnable idle = this::stopSelf;
    private MediaSession session;
    private AudioManager audio;
    private AudioFocusRequest focus;
    private PowerManager.WakeLock wake;
    private boolean focused;
    /** Нас прервал звонок: после него продолжим сами. */
    private boolean interrupted;
    private String coverUrl = "";
    private Bitmap cover;

    static void update(Context context, Playback next) {
        current = next;
        if (running != null) {
            running.show();
        } else if (next.present && next.playing && !starting) {
            starting = true;
            try {
                context.startForegroundService(new Intent(context, PlaybackService.class));
            } catch (IllegalStateException denied) {
                // Из фона система запускать не дала: музыка играет, попробуем при следующем обновлении.
                starting = false;
            }
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        running = this;
        starting = false;
        NotificationChannel channel = new NotificationChannel(CHANNEL, "Kamerton", NotificationManager.IMPORTANCE_LOW);
        channel.setShowBadge(false);
        getSystemService(NotificationManager.class).createNotificationChannel(channel);
        wake = getSystemService(PowerManager.class).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "kamerton:playback");
        wake.setReferenceCounted(false);

        audio = getSystemService(AudioManager.class);
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build())
                .setOnAudioFocusChangeListener(this::focusChanged, handler)
                .build();
        registerReceiver(unplugged, new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY));

        session = new MediaSession(this, "Kamerton");
        session.setCallback(new MediaSession.Callback() {
            @Override
            public void onPlay() {
                Bridge.onCommand(Bridge.PLAY, 0);
            }

            @Override
            public void onPause() {
                interrupted = false;
                Bridge.onCommand(Bridge.PAUSE, 0);
            }

            @Override
            public void onStop() {
                onPause();
            }

            @Override
            public void onSkipToNext() {
                Bridge.onCommand(Bridge.NEXT, 0);
            }

            @Override
            public void onSkipToPrevious() {
                Bridge.onCommand(Bridge.PREVIOUS, 0);
            }

            @Override
            public void onSeekTo(long position) {
                Bridge.onCommand(Bridge.SEEK, position);
            }
        }, handler);
        session.setActive(true);
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        show();
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public void onDestroy() {
        running = null;
        handler.removeCallbacksAndMessages(null);
        unregisterReceiver(unplugged);
        audio.abandonAudioFocusRequest(focus);
        session.release();
        loader.shutdownNow();
        wake.release();
        super.onDestroy();
    }

    private final BroadcastReceiver unplugged = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            interrupted = false;
            Bridge.onCommand(Bridge.PAUSE, 0);
        }
    };

    private void focusChanged(int change) {
        if (change == AudioManager.AUDIOFOCUS_GAIN) {
            focused = true;
            if (interrupted) {
                interrupted = false;
                Bridge.onCommand(Bridge.PLAY, 0);
            }
        } else if (change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
            interrupted = current.playing;
            Bridge.onCommand(Bridge.PAUSE, 0);
        } else if (change == AudioManager.AUDIOFOCUS_LOSS) {
            focused = false;
            interrupted = false;
            Bridge.onCommand(Bridge.PAUSE, 0);
        }
    }

    private void show() {
        Playback now = current;
        if (now.playing) {
            interrupted = false;
            if (!focused) {
                focused = audio.requestAudioFocus(focus) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
                if (!focused) {
                    Bridge.onCommand(Bridge.PAUSE, 0);
                }
            }
            handler.removeCallbacks(idle);
            wake.acquire(60 * 60 * 1000);
        } else {
            if (focused && !interrupted) {
                audio.abandonAudioFocusRequest(focus);
                focused = false;
            }
            wake.release();
            handler.removeCallbacks(idle);
            handler.postDelayed(idle, IDLE_MS);
        }
        loadCover(now.artwork);

        MediaMetadata.Builder data = new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, now.title)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, now.artist)
                .putString(MediaMetadata.METADATA_KEY_ALBUM, now.album);
        if (now.duration > 0) {
            data.putLong(MediaMetadata.METADATA_KEY_DURATION, now.duration);
        }
        if (cover != null) {
            data.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, cover);
        }
        session.setMetadata(data.build());
        int state = !now.playing ? PlaybackState.STATE_PAUSED
                : now.buffering ? PlaybackState.STATE_BUFFERING : PlaybackState.STATE_PLAYING;
        session.setPlaybackState(new PlaybackState.Builder()
                .setActions(PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE | PlaybackState.ACTION_PLAY_PAUSE
                        | PlaybackState.ACTION_SKIP_TO_NEXT | PlaybackState.ACTION_SKIP_TO_PREVIOUS
                        | PlaybackState.ACTION_SEEK_TO | PlaybackState.ACTION_STOP)
                .setState(state, now.position, state == PlaybackState.STATE_PLAYING ? 1f : 0f)
                .build());

        Notification notification = notification(now);
        // После startForegroundService показать уведомление нужно всегда, даже если уже пауза.
        if (android.os.Build.VERSION.SDK_INT >= 29) {
            startForeground(NOTIFICATION, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
        } else {
            startForeground(NOTIFICATION, notification);
        }
        if (!now.present) {
            stopSelf();
        }
    }

    private Notification notification(Playback now) {
        PendingIntent open = PendingIntent.getActivity(this, 0, new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Builder(this, CHANNEL)
                .setSmallIcon(R.drawable.ic_note)
                .setContentTitle(now.title)
                .setContentText(now.artist)
                .setLargeIcon(cover)
                .setContentIntent(open)
                .setOngoing(now.playing)
                .setShowWhen(false)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setCategory(Notification.CATEGORY_TRANSPORT)
                .setStyle(new Notification.MediaStyle().setMediaSession(session.getSessionToken()))
                .build();
    }

    private void loadCover(String url) {
        if (url.equals(coverUrl)) {
            return;
        }
        coverUrl = url;
        cover = null;
        if (!url.startsWith("https://")) {
            return;
        }
        loader.execute(() -> {
            Bitmap image = download(url);
            handler.post(() -> {
                if (image != null && running == this && url.equals(coverUrl)) {
                    cover = image;
                    show();
                }
            });
        });
    }

    private static Bitmap download(String url) {
        try {
            HttpURLConnection connection = (HttpURLConnection) new URL(url).openConnection();
            connection.setConnectTimeout(10_000);
            connection.setReadTimeout(10_000);
            try (InputStream body = connection.getInputStream()) {
                return BitmapFactory.decodeStream(body);
            } finally {
                connection.disconnect();
            }
        } catch (Exception failed) {
            return null;
        }
    }
}
