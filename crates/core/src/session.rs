//! Сессия: один активный сервис, его очередь и горячая смена.

use crate::{Engine, EngineEvent, Error, MediaId, Queue, QueueItem, Repeat, Result, Service, Track, Transitions, downloads::Store};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{broadcast, mpsc, watch},
    time::{Instant, timeout},
};

const ACTIVATE_LIMIT: Duration = Duration::from_secs(30);
const RELEASE_LIMIT: Duration = Duration::from_secs(10);
const SAVE_EVERY: Duration = Duration::from_secs(30);
/// После стольких нерабочих треков подряд останавливаемся.
const MAX_FAILURES: u32 = 3;
/// Дальше этого места «назад» возвращает к началу трека.
const RESTART_AFTER_MS: u64 = 3_000;

#[derive(Debug, Clone)]
pub enum Command {
    /// Заменить очередь и играть с места `start`.
    PlayTracks {
        tracks: Vec<Track>,
        start: usize,
        /// Плейлист, альбом или исполнитель, из которого играем.
        source: Option<MediaId>,
    },
    /// Запустить радио: треки с `auto_from` помечаются как подобранные рекомендациями.
    PlayRadio {
        tracks: Vec<Track>,
        auto_from: usize,
    },
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    /// Прошлый трек, даже если текущий играет давно.
    PreviousTrack,
    Seek(u64),
    SetVolume(f32),
    SetTransitions(Transitions),
    SetShuffle(bool),
    SetRepeat(Repeat),
    Append(Track),
    /// Дослать остаток списка, начало которого уже играет.
    Extend(Vec<Track>),
    /// Докинуть похожие треки автопродолжением.
    ExtendAuto(Vec<Track>),
    PlayNext(Track),
    RemoveFromQueue(u64),
    MoveInQueue {
        uid: u64,
        to: usize,
    },
    JumpTo(u64),
    ClearUpcoming,
    /// Горячая смена сервиса.
    Switch(String),
    /// Забыть очередь сервиса, например после выхода из аккаунта.
    Forget(String),
    /// Сохранить всё и замолчать перед закрытием.
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Растёт с каждым сообщением, чтобы повтор той же ошибки тоже было видно.
    pub seq: u64,
    pub error: Error,
}

#[derive(Debug, Clone)]
pub struct PlayerState {
    pub service: Option<String>,
    /// К какому сервису сейчас переходим.
    pub switching: Option<String>,
    pub current: Option<Arc<QueueItem>>,
    pub upcoming: Arc<[QueueItem]>,
    pub playing: bool,
    pub buffering: bool,
    pub position_ms: u64,
    /// Когда было верно `position_ms`.
    pub position_at: Instant,
    pub duration_ms: Option<u64>,
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub notice: Option<Notice>,
    pub closed: bool,
}

impl PlayerState {
    /// Позиция прямо сейчас, без ожидания следующего события.
    pub fn position_now(&self) -> u64 {
        let moved = if self.playing && !self.buffering { self.position_at.elapsed().as_millis() as u64 } else { 0 };
        let p = self.position_ms + moved;
        self.duration_ms.map_or(p, |d| p.min(d))
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Slot {
    queue: Queue,
    position_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    active: Option<String>,
    volume: f32,
    slots: HashMap<String, Slot>,
}

impl Default for Saved {
    fn default() -> Self {
        Self { active: None, volume: 0.7, slots: HashMap::new() }
    }
}

#[derive(Clone)]
pub struct Backend {
    pub service: Arc<dyn Service>,
    pub engine: Arc<dyn Engine>,
    /// Скачанные треки, если сервис это умеет.
    pub downloads: Option<Arc<Store>>,
}

#[derive(Clone)]
pub struct SessionHandle {
    commands: mpsc::UnboundedSender<Command>,
    state: watch::Receiver<PlayerState>,
    backends: Arc<Vec<Backend>>,
}

impl SessionHandle {
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
    pub fn state(&self) -> watch::Receiver<PlayerState> {
        self.state.clone()
    }
    pub fn services(&self) -> impl Iterator<Item = &Arc<dyn Service>> {
        self.backends.iter().map(|b| &b.service)
    }
    pub fn service(&self, id: &str) -> Option<Arc<dyn Service>> {
        self.services().find(|s| s.info().id == id).cloned()
    }
    pub fn downloads(&self, id: &str) -> Option<&Arc<Store>> {
        self.backends.iter().find(|b| b.service.info().id == id)?.downloads.as_ref()
    }
    /// Сохранить состояние, остановить звук и дождаться этого.
    pub async fn shutdown(&self) {
        self.send(Command::Shutdown);
        let mut state = self.state();
        let _ = state.wait_for(|s| s.closed).await;
    }
}

pub struct Session {
    backends: Arc<Vec<Backend>>,
    saved: Saved,
    path: Option<PathBuf>,
    last_save: Instant,
    state: PlayerState,
    out: watch::Sender<PlayerState>,
    events: Option<broadcast::Receiver<EngineEvent>>,
    /// Движок запущен и готов принимать команды.
    active: bool,
    /// Текущий трек передан движку.
    loaded: bool,
    /// Очередь или активный сервис менялись: нужно пересобрать `Arc`-снимки `current`/`upcoming`.
    queue_dirty: bool,
    failures: u32,
    transitions: Transitions,
}

impl Session {
    /// `path` — файл, где живут очереди. Секретов в нём нет. Нужен работающий tokio.
    pub fn start(backends: Vec<Backend>, path: Option<PathBuf>) -> SessionHandle {
        let backends = Arc::new(backends);
        let mut saved = path.as_deref().map(read).unwrap_or_default();
        saved.volume = if saved.volume.is_finite() { saved.volume.clamp(0.0, 1.0) } else { 0.7 };
        saved.slots.values_mut().for_each(|s| s.queue.sanitize());
        saved.active = saved.active.filter(|id| backends.iter().any(|b| b.service.info().id == id.as_str()));
        let (out, state_rx) = watch::channel(PlayerState {
            service: None,
            switching: None,
            current: None,
            upcoming: Arc::from([]),
            playing: false,
            buffering: false,
            position_ms: 0,
            position_at: Instant::now(),
            duration_ms: None,
            volume: saved.volume,
            shuffle: false,
            repeat: Repeat::Off,
            notice: None,
            closed: false,
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let state = out.borrow().clone();
        let mut session = Session {
            backends: backends.clone(),
            path,
            last_save: Instant::now(),
            state,
            out,
            events: None,
            active: false,
            loaded: false,
            queue_dirty: true,
            failures: 0,
            transitions: Transitions::default(),
            saved,
        };
        session.show_slot();
        session.publish();
        tokio::spawn(session.run(rx));
        SessionHandle { commands: tx, state: state_rx, backends }
    }

    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        loop {
            tokio::select! {
                biased;
                command = commands.recv() => {
                    let stop = matches!(command, None | Some(Command::Shutdown));
                    let done = match command {
                        None | Some(Command::Shutdown) => self.stop_engine().await,
                        Some(c) => self.command(c).await,
                    };
                    if let Err(e) = done { self.notice(e); }
                    if stop {
                        self.save().await;
                        self.state.closed = true;
                        self.publish();
                        return;
                    }
                }
                event = next_event(&mut self.events) => {
                    if let Err(e) = self.event(event).await { self.notice(e); }
                }
            }
            self.publish();
        }
    }

    fn backend(&self) -> Result<Backend> {
        let id = self.saved.active.as_deref().ok_or(Error::AuthRequired)?;
        self.find(id)
    }
    fn find(&self, id: &str) -> Result<Backend> {
        self.backends.iter().find(|b| b.service.info().id == id).cloned().ok_or_else(|| Error::Other(format!("нет сервиса {id}")))
    }
    fn slot(&mut self) -> &mut Slot {
        let id = self.saved.active.clone().unwrap_or_default();
        self.saved.slots.entry(id).or_default()
    }
    fn current(&mut self) -> Option<Track> {
        self.slot().queue.current().map(|i| i.track.clone())
    }

    /// Показать сохранённое состояние активного сервиса, на паузе.
    fn show_slot(&mut self) {
        self.queue_dirty = true;
        self.state.service = self.saved.active.clone();
        let position = if self.saved.active.is_some() { self.slot().position_ms } else { 0 };
        self.state.playing = false;
        self.state.buffering = false;
        self.set_position(position);
        self.state.duration_ms = if self.saved.active.is_some() { self.current().and_then(|t| t.duration_ms) } else { None };
    }

    fn set_position(&mut self, ms: u64) {
        self.state.position_ms = ms;
        self.state.position_at = Instant::now();
    }

    fn publish(&mut self) {
        if self.queue_dirty {
            let slot = self.saved.active.as_ref().and_then(|id| self.saved.slots.get(id));
            self.state.current = slot.and_then(|s| s.queue.current().cloned().map(Arc::new));
            self.state.upcoming = slot.map(|s| Arc::from(s.queue.upcoming())).unwrap_or_else(|| Arc::from([]));
            self.state.shuffle = slot.is_some_and(|s| s.queue.shuffled());
            self.state.repeat = slot.map_or(Repeat::Off, |s| s.queue.repeat);
            self.queue_dirty = false;
        }
        self.state.volume = self.saved.volume;
        self.out.send_replace(self.state.clone());
    }

    fn notice(&mut self, error: Error) {
        tracing::warn!(%error, "сессия");
        let seq = self.state.notice.as_ref().map_or(0, |n| n.seq) + 1;
        self.state.notice = Some(Notice { seq, error });
    }

    async fn save(&mut self) {
        self.last_save = Instant::now();
        if self.saved.active.is_some() {
            let position = self.state.position_now();
            self.slot().position_ms = position;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        let done = match serde_json::to_vec(&self.saved) {
            Ok(data) => write(&path, &data).await,
            Err(e) => Err(e.into()),
        };
        if let Err(e) = done {
            tracing::warn!(error = %e, "не удалось сохранить очередь");
        }
    }

    // --- движок

    async fn ensure_engine(&mut self) -> Result<Arc<dyn Engine>> {
        let engine = self.backend()?.engine;
        if !self.active {
            // Заранее передаём сохранённую громкость, чтобы поток открылся сразу на нужном уровне.
            let _ = engine.set_volume(self.saved.volume).await;
            self.events = Some(engine.events());
            let started =
                timeout(ACTIVATE_LIMIT, engine.activate()).await.unwrap_or_else(|_| Err(Error::Other("плеер не запустился".into())));
            if let Err(e) = started {
                self.events = None;
                // Процесс мог успеть запуститься наполовину.
                let _ = timeout(RELEASE_LIMIT, engine.release()).await;
                return Err(e);
            }
            self.active = true;
            self.loaded = false;
            engine.set_volume(self.saved.volume).await?;
            engine.set_transitions(self.transitions).await?;
        }
        Ok(engine)
    }

    async fn stop_engine(&mut self) -> Result<()> {
        if self.active {
            let engine = self.backend()?.engine;
            timeout(RELEASE_LIMIT, engine.release()).await.unwrap_or_else(|_| Err(Error::Other("плеер не остановился".into())))?;
            let position = self.state.position_now();
            self.set_position(position);
        }
        self.active = false;
        self.loaded = false;
        self.events = None;
        self.state.playing = false;
        self.state.buffering = false;
        Ok(())
    }

    async fn load_current(&mut self, position_ms: u64, play: bool) -> Result<()> {
        let Some(track) = self.current() else {
            self.state.playing = false;
            return Ok(());
        };
        self.state.duration_ms = track.duration_ms;
        self.set_position(position_ms);
        self.loaded = false;
        self.state.playing = false;
        let engine = self.ensure_engine().await?;
        engine.load(&track, position_ms, play).await?;
        self.loaded = true;
        self.state.playing = play;
        self.state.buffering = play;
        self.push_next().await?;
        self.save().await;
        Ok(())
    }

    /// Сообщить движку, что играть дальше. Звать после каждой правки очереди.
    async fn push_next(&mut self) -> Result<()> {
        if !self.loaded {
            return Ok(());
        }
        let next = self.slot().queue.peek_next().map(|i| i.track.clone());
        self.backend()?.engine.set_next(next.as_ref()).await
    }

    async fn play(&mut self) -> Result<()> {
        if self.current().is_none() {
            return Ok(());
        }
        self.failures = 0;
        if !self.loaded {
            let position = self.state.position_ms;
            return self.load_current(position, true).await;
        }
        self.backend()?.engine.play().await?;
        let position = self.state.position_now();
        self.set_position(position);
        self.state.playing = true;
        Ok(())
    }

    async fn pause(&mut self) -> Result<()> {
        if self.loaded {
            self.backend()?.engine.pause().await?;
        }
        let position = self.state.position_now();
        self.set_position(position);
        self.state.playing = false;
        self.state.buffering = false;
        self.save().await;
        Ok(())
    }

    async fn switch(&mut self, id: String) -> Result<()> {
        if self.saved.active.as_deref() == Some(id.as_str()) {
            return Ok(());
        }
        self.find(&id)?;
        self.state.switching = Some(id.clone());
        self.publish();
        let result = self.switch_inner(id).await;
        self.state.switching = None;
        result
    }

    async fn switch_inner(&mut self, id: String) -> Result<()> {
        // Сначала старый движок замолкает. Не замолчал — не переходим.
        self.stop_engine().await?;
        self.save().await;
        let previous = self.saved.active.replace(id);
        self.show_slot();
        if let Err(e) = self.ensure_engine().await {
            self.saved.active = previous;
            self.show_slot();
            return Err(e);
        }
        self.save().await;
        Ok(())
    }

    async fn command(&mut self, command: Command) -> Result<()> {
        // Без активного сервиса работают только настройки звука и сама смена.
        if self.saved.active.is_none()
            && !matches!(command, Command::Switch(_) | Command::Forget(_) | Command::SetVolume(_) | Command::SetTransitions(_))
        {
            return Err(Error::AuthRequired);
        }
        match command {
            Command::PlayTracks { tracks, start, source } => {
                let id = self.saved.active.clone().unwrap_or_default();
                if tracks.iter().any(|t| t.id.service != id) {
                    return Err(Error::Other("треки другого сервиса".into()));
                }
                if tracks.is_empty() {
                    return Ok(());
                }
                self.failures = 0;
                self.slot().queue.replace(tracks, start, source);
                self.queue_dirty = true;
                self.load_current(0, true).await
            }
            Command::PlayRadio { tracks, auto_from } => {
                let id = self.saved.active.clone().unwrap_or_default();
                if tracks.iter().any(|t| t.id.service != id) {
                    return Err(Error::Other("треки другого сервиса".into()));
                }
                if tracks.is_empty() {
                    return Ok(());
                }
                self.failures = 0;
                self.slot().queue.replace_with_auto(tracks, 0, None, Some(auto_from));
                self.queue_dirty = true;
                self.load_current(0, true).await
            }
            Command::Play => self.play().await,
            Command::Pause => self.pause().await,
            Command::Toggle if self.state.playing => self.pause().await,
            Command::Toggle => self.play().await,
            Command::Next => {
                self.failures = 0;
                let play = self.state.playing;
                if self.slot().queue.advance(false).is_some() {
                    self.queue_dirty = true;
                    self.load_or_show(play).await
                } else {
                    Ok(())
                }
            }
            Command::Previous | Command::PreviousTrack => {
                self.failures = 0;
                let play = self.state.playing;
                let restart = matches!(command, Command::Previous) && self.state.position_now() > RESTART_AFTER_MS;
                if restart || self.slot().queue.back().is_none() {
                    return self.seek(0).await;
                }
                self.queue_dirty = true;
                self.load_or_show(play).await
            }
            Command::Seek(ms) => self.seek(ms).await,
            Command::SetVolume(v) => {
                if v.is_finite() {
                    self.saved.volume = v.clamp(0.0, 1.0);
                    if self.active {
                        self.backend()?.engine.set_volume(self.saved.volume).await?;
                    }
                }
                Ok(())
            }
            Command::SetTransitions(wanted) => {
                self.transitions = wanted;
                if self.active {
                    self.backend()?.engine.set_transitions(wanted).await?;
                }
                Ok(())
            }
            Command::SetShuffle(on) => {
                self.slot().queue.set_shuffle(on);
                self.queue_dirty = true;
                self.push_next().await
            }
            Command::SetRepeat(mode) => {
                self.slot().queue.repeat = mode;
                self.queue_dirty = true;
                self.push_next().await
            }
            Command::Append(track) => self.edit(track, Queue::append).await,
            Command::Extend(tracks) => {
                // Сервис успели сменить: этому списку в новой очереди не место.
                if tracks.iter().any(|t| Some(&t.id.service) != self.saved.active.as_ref()) {
                    return Ok(());
                }
                self.slot().queue.extend(tracks);
                self.queue_dirty = true;
                self.push_next().await
            }
            Command::ExtendAuto(tracks) => {
                if tracks.iter().any(|t| Some(&t.id.service) != self.saved.active.as_ref()) {
                    return Ok(());
                }
                self.slot().queue.extend_auto(tracks);
                self.queue_dirty = true;
                self.push_next().await
            }
            Command::PlayNext(track) => self.edit(track, Queue::insert_next).await,
            Command::RemoveFromQueue(uid) => {
                self.slot().queue.remove(uid);
                self.queue_dirty = true;
                self.push_next().await
            }
            Command::MoveInQueue { uid, to } => {
                self.slot().queue.move_to(uid, to);
                self.queue_dirty = true;
                self.push_next().await
            }
            Command::JumpTo(uid) => {
                self.failures = 0;
                if self.slot().queue.jump(uid) {
                    self.queue_dirty = true;
                    self.load_current(0, true).await
                } else {
                    Ok(())
                }
            }
            Command::ClearUpcoming => {
                self.slot().queue.clear_upcoming();
                self.queue_dirty = true;
                self.push_next().await
            }
            Command::Switch(id) => self.switch(id).await,
            Command::Forget(id) => {
                if self.saved.active.as_ref() == Some(&id) {
                    self.stop_engine().await?;
                    self.saved.active = None;
                }
                self.saved.slots.remove(&id);
                self.show_slot();
                self.save().await;
                Ok(())
            }
            Command::Shutdown => Ok(()),
        }
    }

    async fn edit(&mut self, track: Track, how: fn(&mut Queue, Track)) -> Result<()> {
        if Some(&track.id.service) != self.saved.active.as_ref() {
            return Err(Error::Other("трек другого сервиса".into()));
        }
        how(&mut self.slot().queue, track);
        self.queue_dirty = true;
        if self.state.duration_ms.is_none() {
            self.state.duration_ms = self.current().and_then(|t| t.duration_ms);
        }
        self.push_next().await
    }

    /// На паузе листание только показывает трек и не будит движок.
    async fn load_or_show(&mut self, play: bool) -> Result<()> {
        if play || self.loaded {
            return self.load_current(0, play).await;
        }
        self.slot().position_ms = 0;
        self.show_slot();
        Ok(())
    }

    async fn seek(&mut self, ms: u64) -> Result<()> {
        let ms = self.state.duration_ms.map_or(ms, |d| ms.min(d));
        if self.loaded {
            self.backend()?.engine.seek(ms).await?;
        }
        self.set_position(ms);
        Ok(())
    }

    // --- события движка

    fn is_current(&mut self, id: &MediaId) -> bool {
        self.loaded && self.current().is_some_and(|t| t.id == *id)
    }

    async fn event(&mut self, event: EngineEvent) -> Result<()> {
        match event {
            EngineEvent::Status { track, playing, buffering, position_ms, duration_ms } if self.is_current(&track) => {
                if playing && !buffering {
                    self.failures = 0;
                }
                self.state.playing = playing;
                self.state.buffering = buffering;
                self.state.duration_ms = duration_ms.or(self.state.duration_ms);
                self.set_position(position_ms);
                if self.last_save.elapsed() >= SAVE_EVERY {
                    self.save().await;
                }
                Ok(())
            }
            EngineEvent::Advanced { from, to } if self.is_current(&from) => {
                let expected = self.slot().queue.advance(true).map(|i| i.track.clone());
                self.queue_dirty = true;
                match expected {
                    Some(track) if track.id == to => {
                        self.state.duration_ms = track.duration_ms;
                        self.set_position(0);
                        self.push_next().await?;
                        self.save().await;
                        Ok(())
                    }
                    // Очередь изменили в последний момент: играем то, что в ней.
                    Some(_) => self.load_current(0, true).await,
                    None => self.finish().await,
                }
            }
            EngineEvent::Ended { track } if self.is_current(&track) => {
                if self.slot().queue.advance(true).is_some() {
                    self.queue_dirty = true;
                    self.load_current(0, true).await
                } else {
                    self.finish().await
                }
            }
            EngineEvent::Failed { track, error } if self.is_current(&track) => {
                self.failures += 1;
                let skip = matches!(error, Error::Unavailable(_)) && self.failures < MAX_FAILURES;
                self.notice(error);
                if skip && self.slot().queue.advance(false).is_some() {
                    self.queue_dirty = true;
                    return self.load_current(0, true).await;
                }
                self.loaded = false;
                let position = self.state.position_now();
                self.set_position(position);
                self.state.playing = false;
                self.state.buffering = false;
                Ok(())
            }
            EngineEvent::VolumeChanged(v) => {
                if v.is_finite() {
                    let clamped = v.clamp(0.0, 1.0);
                    if (self.saved.volume - clamped).abs() > 1e-4 {
                        self.saved.volume = clamped;
                        if self.last_save.elapsed() >= SAVE_EVERY {
                            self.save().await;
                        }
                    }
                }
                Ok(())
            }
            EngineEvent::EngineFailed(error) => {
                let stopped = self.stop_engine().await;
                self.notice(error);
                stopped
            }
            // Опоздавшее событие про прошлый трек.
            _ => Ok(()),
        }
    }

    /// Очередь кончилась: стоим в начале последнего трека.
    async fn finish(&mut self) -> Result<()> {
        let engine = self.backend()?.engine;
        engine.pause().await?;
        self.loaded = false;
        self.state.playing = false;
        self.state.buffering = false;
        self.set_position(0);
        self.save().await;
        Ok(())
    }
}

async fn next_event(events: &mut Option<broadcast::Receiver<EngineEvent>>) -> EngineEvent {
    loop {
        let Some(rx) = events else {
            return std::future::pending().await;
        };
        match rx.recv().await {
            Ok(event) => return event,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => {
                *events = None;
                return EngineEvent::EngineFailed(Error::Other("плеер закрылся".into()));
            }
        }
    }
}

fn read(path: &Path) -> Saved {
    let Ok(data) = std::fs::read(path) else {
        return Saved::default();
    };
    serde_json::from_slice(&data).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "файл очереди повреждён, начинаем с пустой");
        let _ = std::fs::rename(path, path.with_extension("broken"));
        Saved::default()
    })
}

/// Через временный файл, чтобы сбой не испортил прошлую запись.
async fn write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let tmp = path.with_extension("tmp");
    tokio::fs::write(&tmp, data).await?;
    tokio::fs::rename(&tmp, path).await
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
