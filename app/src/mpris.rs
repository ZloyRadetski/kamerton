//! Системный плеер Linux (MPRIS2): медиаклавиши, наушники, виджет KDE/GNOME, экран блокировки.

use crate::bind;
use kamerton_core::{Command, PlayerState, Repeat, SessionHandle};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};
use tokio::task::AbortHandle;
use zbus::{
    connection::Builder,
    interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

const OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
const BUS_NAME: &str = "org.mpris.MediaPlayer2.kamerton";

struct Root;

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    async fn raise(&self) {
        bind::show_window();
    }

    async fn quit(&self) {
        bind::quit_app();
    }

    #[zbus(property)]
    async fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn identity(&self) -> &'static str {
        "Kamerton"
    }

    #[zbus(property)]
    async fn desktop_entry(&self) -> &'static str {
        "kamerton"
    }

    #[zbus(property)]
    async fn supported_uri_schemes(&self) -> Vec<&'static str> {
        Vec::new()
    }

    #[zbus(property)]
    async fn supported_mime_types(&self) -> Vec<&'static str> {
        Vec::new()
    }
}

struct Player {
    session: SessionHandle,
    state: Arc<RwLock<PlayerState>>,
}

impl Player {
    fn snapshot(&self) -> PlayerState {
        self.state.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn playback_status(state: &PlayerState) -> &'static str {
    if state.current.is_none() {
        "Stopped"
    } else if state.playing {
        "Playing"
    } else {
        "Paused"
    }
}

fn loop_status(repeat: Repeat) -> &'static str {
    match repeat {
        Repeat::Off => "None",
        Repeat::All => "Playlist",
        Repeat::One => "Track",
    }
}

fn track_object_path(uid: u64) -> OwnedObjectPath {
    ObjectPath::try_from(format!("/org/kamerton/track/{uid}"))
        .expect("valid track path")
        .into()
}

fn metadata_map(state: &PlayerState) -> HashMap<String, OwnedValue> {
    let mut map: HashMap<String, OwnedValue> = HashMap::new();
    let Some(item) = &state.current else {
        return map;
    };
    let track = &item.track;
    let path = track_object_path(item.uid);
    if let Ok(v) = OwnedValue::try_from(Value::from(path)) {
        map.insert("mpris:trackid".into(), v);
    }
    if let Some(ms) = state.duration_ms.or(track.duration_ms) {
        let us = (ms as i64).saturating_mul(1000);
        if let Ok(v) = OwnedValue::try_from(Value::from(us)) {
            map.insert("mpris:length".into(), v);
        }
    }
    if let Some(url) = track.artwork.best(512)
        && let Ok(v) = OwnedValue::try_from(Value::from(url.to_owned()))
    {
        map.insert("mpris:artUrl".into(), v);
    }
    if let Ok(v) = OwnedValue::try_from(Value::from(track.title.clone())) {
        map.insert("xesam:title".into(), v);
    }
    let artists: Vec<String> = track.artists.iter().map(|a| a.name.clone()).collect();
    if !artists.is_empty()
        && let Ok(v) = OwnedValue::try_from(Value::from(artists))
    {
        map.insert("xesam:artist".into(), v);
    }
    if let Some(album) = &track.album
        && let Ok(v) = OwnedValue::try_from(Value::from(album.clone()))
    {
        map.insert("xesam:album".into(), v);
    }
    map
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    async fn next(&self) {
        self.session.send(Command::Next);
    }

    async fn previous(&self) {
        self.session.send(Command::Previous);
    }

    async fn pause(&self) {
        self.session.send(Command::Pause);
    }

    async fn play_pause(&self) {
        self.session.send(Command::Toggle);
    }

    async fn stop(&self) {
        self.session.send(Command::Pause);
    }

    async fn play(&self) {
        self.session.send(Command::Play);
    }

    async fn seek(&self, offset_us: i64) {
        let state = self.snapshot();
        if state.current.is_none() {
            return;
        }
        let now_ms = state.position_now() as i64;
        let target_ms = (now_ms + offset_us / 1000).max(0) as u64;
        let clamped = state.duration_ms.or_else(|| state.current.as_ref()?.track.duration_ms).map_or(target_ms, |d| target_ms.min(d));
        self.session.send(Command::Seek(clamped));
    }

    async fn set_position(&self, track_id: ObjectPath<'_>, position_us: i64) {
        let state = self.snapshot();
        let Some(item) = &state.current else {
            return;
        };
        if track_id.as_str() != track_object_path(item.uid).as_str() || position_us < 0 {
            return;
        }
        self.session.send(Command::Seek((position_us / 1000) as u64));
    }

    async fn open_uri(&self, _uri: String) {}

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    async fn playback_status(&self) -> &'static str {
        playback_status(&self.snapshot())
    }

    #[zbus(property)]
    async fn loop_status(&self) -> &'static str {
        loop_status(self.snapshot().repeat)
    }

    #[zbus(property)]
    async fn set_loop_status(&self, status: &str) {
        let repeat = match status {
            "Track" => Repeat::One,
            "Playlist" => Repeat::All,
            _ => Repeat::Off,
        };
        self.session.send(Command::SetRepeat(repeat));
    }

    #[zbus(property)]
    async fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    async fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    async fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    async fn shuffle(&self) -> bool {
        self.snapshot().shuffle
    }

    #[zbus(property)]
    async fn set_shuffle(&self, shuffle: bool) {
        self.session.send(Command::SetShuffle(shuffle));
    }

    #[zbus(property)]
    async fn metadata(&self) -> HashMap<String, OwnedValue> {
        metadata_map(&self.snapshot())
    }

    #[zbus(property)]
    async fn volume(&self) -> f64 {
        f64::from(self.snapshot().volume)
    }

    #[zbus(property)]
    async fn set_volume(&self, volume: f64) {
        self.session.send(Command::SetVolume(volume.clamp(0.0, 1.0) as f32));
    }

    #[zbus(property)]
    async fn position(&self) -> i64 {
        let state = self.snapshot();
        if state.current.is_some() {
            (state.position_now() as i64).saturating_mul(1000)
        } else {
            0
        }
    }

    #[zbus(property)]
    async fn can_go_next(&self) -> bool {
        let state = self.snapshot();
        !state.upcoming.is_empty() || state.repeat != Repeat::Off
    }

    #[zbus(property)]
    async fn can_go_previous(&self) -> bool {
        self.snapshot().current.is_some()
    }

    #[zbus(property)]
    async fn can_play(&self) -> bool {
        self.snapshot().current.is_some()
    }

    #[zbus(property)]
    async fn can_pause(&self) -> bool {
        self.snapshot().current.is_some()
    }

    #[zbus(property)]
    async fn can_seek(&self) -> bool {
        self.snapshot().current.is_some()
    }

    #[zbus(property)]
    async fn can_control(&self) -> bool {
        true
    }
}

/// Запустить MPRIS в фоне. Ошибки D-Bus не ломают плеер.
pub fn spawn(runtime: &tokio::runtime::Handle, session: SessionHandle) -> AbortHandle {
    runtime
        .spawn(async move {
            if let Err(error) = run(session).await {
                tracing::warn!("MPRIS не запустился: {error}");
            }
        })
        .abort_handle()
}

async fn run(session: SessionHandle) -> zbus::Result<()> {
    let mut rx = session.state();
    let initial = rx.borrow_and_update().clone();
    let state = Arc::new(RwLock::new(initial.clone()));
    let player = Player { session, state: state.clone() };

    let conn = Builder::session()?
        .name(BUS_NAME)?
        .serve_at(OBJECT_PATH, Root)?
        .serve_at(OBJECT_PATH, player)?
        .build()
        .await?;

    let iface_ref = conn.object_server().interface::<_, Player>(OBJECT_PATH).await?;
    let mut prev = initial;

    while rx.changed().await.is_ok() {
        let next = rx.borrow_and_update().clone();
        if next.closed {
            break;
        }
        *state.write().unwrap_or_else(|e| e.into_inner()) = next.clone();

        let emitter = iface_ref.signal_emitter();
        let iface = iface_ref.get().await;

        if playback_status(&prev) != playback_status(&next) {
            let _ = iface.playback_status_changed(emitter).await;
        }
        if prev.current.as_ref().map(|i| i.uid) != next.current.as_ref().map(|i| i.uid)
            || prev.duration_ms != next.duration_ms
        {
            let _ = iface.metadata_changed(emitter).await;
            let _ = iface.can_play_changed(emitter).await;
            let _ = iface.can_pause_changed(emitter).await;
            let _ = iface.can_previous_or_seek(&iface, emitter).await;
        }
        if prev.upcoming.is_empty() != next.upcoming.is_empty() || prev.repeat != next.repeat {
            let _ = iface.can_go_next_changed(emitter).await;
            let _ = iface.loop_status_changed(emitter).await;
        }
        if prev.shuffle != next.shuffle {
            let _ = iface.shuffle_changed(emitter).await;
        }
        if (prev.volume - next.volume).abs() > 0.005 {
            let _ = iface.volume_changed(emitter).await;
        }
        // Сигнал перемотки, если позиция прыгнула заметно больше обычного хода времени.
        if prev.current.as_ref().map(|i| i.uid) == next.current.as_ref().map(|i| i.uid)
            && next.current.is_some()
            && prev.position_ms.abs_diff(next.position_ms) > 2500
        {
            let _ = Player::seeked(emitter, (next.position_now() as i64).saturating_mul(1000)).await;
        }

        prev = next;
    }
    Ok(())
}

impl Player {
    async fn can_previous_or_seek(&self, iface: &Player, emitter: &SignalEmitter<'_>) -> zbus::Result<()> {
        let _ = iface.can_go_previous_changed(emitter).await;
        let _ = iface.can_seek_changed(emitter).await;
        Ok(())
    }
}
