//! Движок: команды меняют состояние под коротким замком, а поток-диспетчер
//! следит за дорожками, устройством и рассылает события.

use crate::{
    decode::Pipe,
    http::{self, Origin, Tuning},
    output::{Format, Output, VolumeCallback, VolumeControl, default_output},
    render::{CANCELLED, Change, Cmd, Controls, Deck, Lease, PENDING, Renderer, STARTED},
};
use async_trait::async_trait;
use kamerton_core::{AudioStream, Engine, EngineEvent, Error, MediaId, Result, StreamResolver, Track, Transitions, downloads::Store};
use rtrb::{Consumer, Producer};
use std::{
    any::Any,
    collections::VecDeque,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering::*},
    },
    thread::{self, JoinHandle, Thread},
    time::{Duration, Instant},
};
use tokio::{
    runtime::{Handle, Runtime},
    sync::{broadcast, oneshot},
};

const TICK: Duration = Duration::from_millis(20);
const IDLE_TICK: Duration = Duration::from_millis(200);
const STATUS_EVERY: Duration = Duration::from_secs(1);
/// Плавные пауза и смена трека вручную.
const PAUSE_MS: u32 = 300;
const CHANGE_MS: u32 = 150;
/// Треки короче не накладываем: у них наложение съело бы заметную часть.
const SHORTEST_TO_OVERLAP_MS: u64 = 30_000;
const REOPEN_TRIES: u32 = 5;
const REOPEN_PAUSE: Duration = Duration::from_millis(400);

/// Плеер потоков: берёт адрес у сервиса и сам проигрывает звук.
pub struct StreamEngine {
    shared: Arc<Shared>,
    worker: tokio::sync::Mutex<Option<Worker>>,
}

struct Shared {
    resolver: Arc<dyn StreamResolver>,
    output: Arc<dyn Output>,
    tuning: Arc<Tuning>,
    events: broadcast::Sender<EngineEvent>,
    /// `f32` в битах, как задал пользователь.
    volume: AtomicU32,
    /// Если вывод сам управляет громкостью (PulseAudio/PipeWire), держим здесь ручку для `set_volume`.
    volume_control: Mutex<Option<Arc<dyn VolumeControl>>>,
    transitions: Mutex<Transitions>,
    core: Mutex<Option<Core>>,
    /// Скачанные треки: играем их с диска.
    downloads: Option<Arc<Store>>,
    /// Клиент для звука: один на все запуски плеера.
    client: OnceLock<reqwest::Client>,
}

impl Shared {
    fn media_client(&self) -> Result<reqwest::Client> {
        if let Some(client) = self.client.get() {
            return Ok(client.clone());
        }
        let client = http::client(&self.tuning)?;
        Ok(self.client.get_or_init(|| client).clone())
    }

    fn current_volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Relaxed)).clamp(0.0, 1.0)
    }

    fn software_gain(&self) -> f32 {
        if lock(&self.volume_control).is_some() { 1.0 } else { volume_gain(self.current_volume()) }
    }

    fn volume_callback(self: &Arc<Self>) -> VolumeCallback {
        let shared = Arc::downgrade(self);
        Arc::new(move |volume| {
            if !volume.is_finite() {
                return;
            }
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let clamped = volume.clamp(0.0, 1.0);
            shared.volume.store(clamped.to_bits(), Relaxed);
            let _ = shared.events.send(EngineEvent::VolumeChanged(clamped));
        })
    }
}

struct Worker {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Worker {
    fn signal(&self) {
        self.stop.store(true, Release);
        self.thread.thread().unpark();
    }
}

struct Current {
    track: Track,
    /// `None`, когда трек доиграл или сломался.
    pipe: Option<Pipe>,
    /// Позиция без потока.
    position_ms: u64,
    stream: Option<AudioStream>,
    drained_at: Option<Instant>,
}

struct Next {
    track: Track,
    /// Появляется ближе к концу текущего.
    pipe: Option<Pipe>,
}

#[derive(PartialEq, Clone, Copy)]
struct Status {
    playing: bool,
    buffering: bool,
    duration_ms: Option<u64>,
}

/// Всё, что живёт между `activate` и `release`.
struct Core {
    shared: Arc<Shared>,
    io: Handle,
    app: Handle,
    client: reqwest::Client,
    controls: Arc<Controls>,
    commands: Producer<Cmd>,
    trash: Consumer<Deck>,
    outbox: VecDeque<Cmd>,
    format: Format,
    waker: Thread,
    playing: bool,
    current: Option<Current>,
    next: Option<Next>,
    /// Прошлый трек, пока он затихает под новый.
    outgoing: Option<Pipe>,
    crossfade_ms: u64,
    addresses: http::Addresses,
    /// Для какого следующего трека адрес уже спросили.
    asked: Option<MediaId>,
    /// Загрузки сейчас ждут нас.
    holding: bool,
    /// Отменённые потоки, которые ещё не вышли.
    finishing: Vec<JoinHandle<()>>,
    sent: Option<(Status, Instant)>,
    dirty: bool,
}

fn volume_gain(volume: f32) -> f32 {
    // Кубическая кривая: ближе к тому, как громкость слышится.
    volume.clamp(0.0, 1.0).powi(3)
}

impl Core {
    fn emit(&self, event: EngineEvent) {
        let _ = self.shared.events.send(event);
    }

    fn send(&mut self, cmd: Cmd) {
        self.outbox.push_back(cmd);
        self.flush();
    }

    fn flush(&mut self) {
        while self.trash.pop().is_ok() {}
        while !self.commands.is_full() {
            let Some(cmd) = self.outbox.pop_front() else {
                break;
            };
            let _ = self.commands.push(cmd);
        }
    }

    fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        self.controls.playing.store(playing, Release);
        self.dirty = true;
        self.waker.unpark();
    }

    fn set_gain(&self, gain: f32) {
        self.controls.gain.store(gain.to_bits(), Release);
    }

    fn set_transitions(&mut self, wanted: Transitions) {
        let (pause, change) = if wanted.smooth { (PAUSE_MS, CHANGE_MS) } else { (0, 0) };
        self.controls.pause_ms.store(pause, Relaxed);
        self.controls.change_ms.store(change, Relaxed);
        self.crossfade_ms = u64::from(wanted.crossfade_ms);
    }

    fn origin(&self, track: &Track, stream: Option<AudioStream>) -> Origin {
        Origin::new(
            track.id.clone(),
            self.shared.resolver.clone(),
            self.app.clone(),
            self.client.clone(),
            self.shared.tuning.clone(),
            stream,
            self.addresses.clone(),
        )
        .with_store(self.shared.downloads.as_ref())
    }

    fn spawn(&self, track: &Track, position_ms: u64, stream: Option<AudioStream>) -> Result<(Pipe, Deck)> {
        let origin = self.origin(track, stream);
        Pipe::spawn(track.clone(), position_ms, self.format.rate, origin, self.io.clone())
            .map_err(|e| Error::Other(format!("нет потока декодера: {e}")))
    }

    fn drop_pipe(&mut self, pipe: Option<Pipe>) {
        self.finishing.extend(pipe.and_then(Pipe::cancel));
    }

    /// Отменить подготовку следующего. `false` — поздно, он уже играет.
    fn cancel_next_pipe(&mut self) -> bool {
        let Some(next) = &mut self.next else {
            return true;
        };
        let Some(pipe) = &next.pipe else { return true };
        if pipe.shared.state.compare_exchange(PENDING, CANCELLED, AcqRel, Acquire) == Err(STARTED) {
            return false;
        }
        let pipe = next.pipe.take();
        self.send(Cmd::Next(None));
        self.drop_pipe(pipe);
        true
    }

    /// Рендерер перешёл на следующий трек: переходим и мы.
    fn take_advance(&mut self) {
        let started = self.next.as_ref().and_then(|n| n.pipe.as_ref()).is_some_and(|p| p.shared.state.load(Acquire) == STARTED);
        if !started {
            return;
        }
        let Some(Next { track, pipe }) = self.next.take() else {
            return;
        };
        let to = track.id.clone();
        let old = self.current.replace(Current { track, pipe, position_ms: 0, stream: None, drained_at: None });
        if let Some(old) = old {
            let from = old.track.id.clone();
            // При наложении прошлый ещё звучит: его декодер нужен до конца.
            let faded = std::mem::replace(&mut self.outgoing, old.pipe);
            self.drop_pipe(faded);
            self.release_outgoing();
            self.emit(EngineEvent::Advanced { from, to });
        }
        self.dirty = true;
    }

    fn release_outgoing(&mut self) {
        if self.outgoing.as_ref().is_some_and(|p| p.shared.drained.load(Acquire)) {
            let pipe = self.outgoing.take();
            self.drop_pipe(pipe);
        }
    }

    /// Сказать рендереру, с какого места начинать следующий поверх текущего.
    fn plan_overlap(&self) {
        let Some(pipe) = self.current.as_ref().and_then(|c| c.pipe.as_ref()) else { return };
        let known = |pipe: &Pipe| pipe.info.lock().unwrap_or_else(|e| e.into_inner()).duration_ms.or(pipe.track.duration_ms);
        let long = |ms: Option<u64>| ms.filter(|ms| *ms >= SHORTEST_TO_OVERLAP_MS);
        let duration = long(known(pipe)).filter(|_| {
            self.next.as_ref().and_then(|n| n.pipe.as_ref()).is_some_and(|next| {
                // Альбом часто сведён встык, а повтор трека с самим собой не смешиваем.
                let together = next.track.album_id.is_some() && next.track.album_id == pipe.track.album_id;
                !together && next.track.id != pipe.track.id && long(known(next)).is_some()
            })
        });
        let frames = |ms: u64| ms * u64::from(self.format.rate) / 1000;
        let shared = &pipe.shared;
        if let Some(duration) = duration {
            shared.ends_at.store(frames(duration.saturating_sub(pipe.start_ms)), Relaxed);
        }
        shared.overlap.store(duration.map_or(0, |_| frames(self.crossfade_ms)), Relaxed);
    }

    /// Заменить текущий трек новым потоком с нужного места.
    fn start(&mut self, track: Track, position_ms: u64, stream: Option<AudioStream>, change: Change) -> Result<()> {
        let old = self.current.take();
        self.drop_pipe(old.and_then(|c| c.pipe));
        let faded = self.outgoing.take();
        self.drop_pipe(faded);
        match self.spawn(&track, position_ms, stream) {
            Ok((pipe, deck)) => {
                self.send(Cmd::Current(Some(deck), change));
                self.current = Some(Current { track, pipe: Some(pipe), position_ms, stream: None, drained_at: None });
                self.dirty = true;
                self.waker.unpark();
                Ok(())
            }
            Err(e) => {
                self.send(Cmd::Current(None, Change::Quick));
                Err(e)
            }
        }
    }

    fn seek(&mut self, position_ms: u64) -> Result<()> {
        // Подготовленный следующий выбрасываем: он мог бы начаться прямо во время перехода.
        if !self.cancel_next_pipe() {
            self.take_advance();
            return Ok(());
        }
        let Some(current) = self.current.take() else {
            return Ok(());
        };
        let stream = current.pipe.as_ref().and_then(|p| p.origin.known()).or(current.stream);
        self.drop_pipe(current.pipe);
        self.start(current.track, position_ms, stream, Change::Quick)
    }

    fn position(&self, current: &Current) -> (u64, Option<u64>) {
        let Some(pipe) = &current.pipe else {
            return (current.position_ms, current.track.duration_ms);
        };
        let duration = pipe.info.lock().unwrap_or_else(|e| e.into_inner()).duration_ms.or(current.track.duration_ms);
        let heard = pipe.shared.played.load(Acquire) * 1000 / u64::from(self.format.rate.max(1));
        let latency = u64::from(self.controls.latency_us.load(Relaxed)) / 1000;
        let position = pipe.start_ms + heard.saturating_sub(latency);
        (duration.map_or(position, |d| position.min(d)), duration)
    }

    /// Ошибка текущего трека, конец и переход.
    fn watch_current(&mut self) {
        let Some(pipe) = self.current.as_ref().and_then(|c| c.pipe.as_ref()) else {
            return;
        };
        let track = pipe.track.id.clone();
        let drained = pipe.shared.drained.load(Acquire);
        let error = pipe.info.lock().unwrap_or_else(|e| e.into_inner()).error.clone();
        if let Some(error) = error {
            // Сначала доигрываем то, что успели получить.
            if drained || pipe.shared.produced.load(Acquire) == 0 {
                self.fail(track, error);
            }
            return;
        }
        if !(drained && pipe.shared.eof.load(Acquire) && self.playing) {
            return;
        }
        if self.next.is_some() {
            let failed = self
                .next
                .as_ref()
                .and_then(|n| n.pipe.as_ref())
                .is_some_and(|p| p.shared.failed.load(Acquire) && p.shared.produced.load(Acquire) == 0);
            // Следующий не получился: пусть сессия загрузит его сама.
            if failed && self.cancel_next_pipe() {
                self.next = None;
            }
            // Иначе ждём, пока он накопит данные и рендерер перейдёт.
            return;
        }
        let latency = Duration::from_micros(u64::from(self.controls.latency_us.load(Relaxed)));
        let Some(current) = &mut self.current else {
            return;
        };
        if current.drained_at.get_or_insert_with(Instant::now).elapsed() < latency {
            return;
        }
        let (position, duration) = match self.current.as_ref() {
            Some(c) => self.position(c),
            None => return,
        };
        let pipe = self.current.as_mut().and_then(|c| {
            c.position_ms = duration.unwrap_or(position);
            c.stream = c.pipe.as_ref().and_then(|p| p.origin.known());
            c.pipe.take()
        });
        self.send(Cmd::Current(None, Change::Quick));
        self.drop_pipe(pipe);
        self.set_playing(false);
        self.dirty = false;
        self.sent = None;
        self.emit(EngineEvent::Ended { track });
    }

    fn fail(&mut self, track: MediaId, error: Error) {
        // Рендерер уже ушёл на следующий: ошибка прошлого трека ни на что не влияет.
        if !self.cancel_next_pipe() {
            self.take_advance();
            return;
        }
        self.next = None;
        tracing::warn!(%error, "трек не играет");
        let pipe = self.current.as_mut().and_then(|c| c.pipe.take());
        self.send(Cmd::Current(None, Change::Quick));
        self.drop_pipe(pipe);
        self.current = None;
        self.set_playing(false);
        self.dirty = false;
        self.sent = None;
        self.emit(EngineEvent::Failed { track, error });
    }

    /// Как только текущий зазвучал, узнать адрес следующего: тогда «вперёд» сработает сразу.
    fn ask_next_address(&mut self) {
        let sounds = self.current.as_ref().and_then(|c| c.pipe.as_ref()).is_some_and(|p| p.shared.produced.load(Acquire) > 0);
        let Some(next) = self.next.as_ref().filter(|n| sounds && n.pipe.is_none() && self.asked.as_ref() != Some(&n.track.id)) else {
            return;
        };
        self.asked = Some(next.track.id.clone());
        let origin = self.origin(&next.track, None);
        if origin.local().is_some() {
            return;
        }
        self.io.spawn(async move {
            if let Err(error) = origin.stream().await {
                tracing::debug!(%error, "адрес следующего трека пока не получен");
            }
        });
    }

    fn prefetch(&mut self) {
        let Some(current) = &self.current else { return };
        let Some(pipe) = &current.pipe else { return };
        let Some(next) = &self.next else { return };
        if next.pipe.is_some() {
            return;
        }
        let (position, duration) = self.position(current);
        let near_end = duration.is_some_and(|d| d.saturating_sub(position) <= self.shared.tuning.prefetch_ms + self.crossfade_ms);
        if !(near_end || pipe.shared.eof.load(Acquire)) {
            return;
        }
        // Повтор одного трека: адрес уже есть.
        let stream = if next.track.id == current.track.id { pipe.origin.known() } else { None };
        match self.spawn(&next.track, 0, stream) {
            Ok((pipe, deck)) => {
                self.send(Cmd::Next(Some(deck)));
                if let Some(next) = &mut self.next {
                    next.pipe = Some(pipe);
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "следующий трек не подготовлен");
                self.next = None;
            }
        }
    }

    fn status(&mut self) {
        let Some(current) = &self.current else { return };
        let Some(pipe) = &current.pipe else {
            if !std::mem::take(&mut self.dirty) {
                return;
            }
            let (position_ms, duration_ms) = self.position(current);
            self.emit(EngineEvent::Status {
                track: current.track.id.clone(),
                playing: self.playing,
                buffering: false,
                position_ms,
                duration_ms,
            });
            return;
        };
        let drained = pipe.shared.drained.load(Acquire);
        let next = self.next.as_ref().map(|n| n.pipe.as_ref().map(|p| &p.shared));
        // Рендерер перешёл уже после `take_advance`: статус будет на следующем тике.
        if next.flatten().is_some_and(|s| s.state.load(Acquire) == STARTED) {
            return;
        }
        // Следующий с данными начнётся в ближайшем колбэке: это не ожидание.
        let waiting_next = drained && next.is_some_and(|s| s.is_none_or(|s| s.produced.load(Acquire) == 0));
        let buffering = self.playing && (waiting_next || (!drained && pipe.shared.starving.load(Acquire)));
        let (position_ms, duration_ms) = self.position(current);
        let status = Status { playing: self.playing, buffering, duration_ms };
        let due = match self.sent {
            Some((last, at)) => last != status || (status.playing && !status.buffering && at.elapsed() >= STATUS_EVERY),
            None => true,
        };
        if due || self.dirty {
            let track = current.track.id.clone();
            self.dirty = false;
            self.sent = Some((status, Instant::now()));
            self.emit(EngineEvent::Status { track, playing: status.playing, buffering, position_ms, duration_ms });
        }
    }

    fn tick(&mut self) {
        self.flush();
        self.finishing.retain(|t| !t.is_finished());
        self.take_advance();
        self.release_outgoing();
        self.watch_current();
        self.prefetch();
        self.plan_overlap();
        self.ask_next_address();
        self.status();
        self.hold_downloads();
    }

    /// Пока играющему треку не хватает звука, сеть нужна ему.
    fn hold_downloads(&mut self) {
        let Some(store) = &self.shared.downloads else { return };
        let hungry = self.playing && self.sent.as_ref().is_none_or(|(s, _)| s.buffering) && self.current.is_some();
        if hungry != self.holding {
            self.holding = hungry;
            store.hold(hungry);
        }
    }

    /// Устройство сменилось: дорожки посчитаны под старую частоту, делаем заново.
    fn restart(&mut self) {
        self.take_advance();
        let position = self.current.as_ref().map(|c| self.position(c).0);
        if let Some(position) = position
            && self.current.as_ref().is_some_and(|c| c.pipe.is_some())
            && let Err(e) = self.seek(position)
        {
            self.emit(EngineEvent::EngineFailed(e));
        }
    }

    fn close(&mut self) -> Vec<JoinHandle<()>> {
        self.set_playing(false);
        self.hold_downloads();
        if let Some(pipe) = self.next.take().and_then(|n| n.pipe) {
            pipe.shared.state.store(CANCELLED, Release);
            self.drop_pipe(Some(pipe));
        }
        let pipe = self.current.take().and_then(|c| c.pipe);
        self.drop_pipe(pipe);
        let faded = self.outgoing.take();
        self.drop_pipe(faded);
        std::mem::take(&mut self.finishing)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Открытое устройство. Живёт только в потоке-диспетчере.
struct Device {
    home: Arc<Mutex<Option<Renderer>>>,
    broken: Arc<AtomicBool>,
    stream: Option<Box<dyn Any>>,
}

impl Device {
    fn open(&mut self, shared: &Arc<Shared>) -> Result<Format> {
        let lease = Lease::take(&self.home).ok_or_else(|| Error::Other("вывод звука занят".into()))?;
        self.broken.store(false, Release);
        let opened = shared.output.open(lease, self.broken.clone(), shared.current_volume(), shared.volume_callback())?;
        *lock(&shared.volume_control) = opened.volume;
        self.stream = Some(opened.stream);
        Ok(opened.format)
    }

    fn close(&mut self, shared: &Shared) {
        *lock(&shared.volume_control) = None;
        self.stream = None;
    }
}

struct Dispatcher {
    shared: Arc<Shared>,
    device: Device,
    runtime: Runtime,
    stop: Arc<AtomicBool>,
}

impl Dispatcher {
    fn run(mut self) {
        let mut idle_since = Instant::now();
        let mut failures = 0;
        let mut retry_at = Instant::now();
        while !self.stop.load(Acquire) {
            let broken = self.device.broken.load(Acquire);
            if broken {
                self.device.close(&self.shared);
            }
            let playing = lock(&self.shared.core).as_ref().is_some_and(|c| c.playing);
            if playing {
                idle_since = Instant::now();
            }
            if self.device.stream.is_some() && idle_since.elapsed() >= self.shared.tuning.idle_close {
                self.device.close(&self.shared);
            }
            // Открываем без замка: устройство может отвечать долго.
            if self.device.stream.is_none() && (playing || broken) && Instant::now() >= retry_at {
                self.ensure_renderer();
                match self.device.open(&self.shared) {
                    Ok(format) => {
                        failures = 0;
                        let gain = self.shared.software_gain();
                        if let Some(core) = lock(&self.shared.core).as_mut() {
                            core.set_gain(gain);
                            if std::mem::replace(&mut core.format, format) != format {
                                core.restart();
                            }
                        }
                    }
                    Err(e) => {
                        failures += 1;
                        retry_at = Instant::now() + REOPEN_PAUSE;
                        // Пока не открылось, флаг держим: попытки продолжаются и на паузе.
                        self.device.broken.store(true, Release);
                        if failures >= REOPEN_TRIES {
                            failures = 0;
                            self.device.broken.store(false, Release);
                            if let Some(core) = lock(&self.shared.core).as_mut() {
                                core.set_playing(false);
                                core.emit(EngineEvent::EngineFailed(e));
                            }
                        }
                    }
                }
            }
            if let Some(core) = lock(&self.shared.core).as_mut() {
                // Без устройства команды разбираем сами, чтобы дорожки не копились.
                if self.device.stream.is_none()
                    && let Some(renderer) = lock(&self.device.home).as_mut()
                {
                    renderer.apply();
                }
                core.tick();
            }
            thread::park_timeout(if playing || self.device.broken.load(Acquire) { TICK } else { IDLE_TICK });
        }
        self.device.close(&self.shared);
        let core = lock(&self.shared.core).take();
        if let Some(mut core) = core {
            let threads = core.close();
            drop(core);
            for t in threads {
                let _ = t.join();
            }
        }
        self.runtime.shutdown_timeout(Duration::from_secs(1));
    }

    /// Бэкенд не вернул рендерер вместе с потоком — делаем новый и перезапускаем трек.
    fn ensure_renderer(&mut self) {
        if lock(&self.device.home).is_some() {
            return;
        }
        if let Some(core) = lock(&self.shared.core).as_mut() {
            let (renderer, commands, trash) = Renderer::new(core.controls.clone());
            *lock(&self.device.home) = Some(renderer);
            core.commands = commands;
            core.trash = trash;
            core.outbox.clear();
            core.restart();
        }
    }
}

fn dispatch(shared: Arc<Shared>, app: Handle, stop: Arc<AtomicBool>, ready: oneshot::Sender<Result<()>>) {
    let prepare = || -> Result<(Device, Runtime, Core)> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("player-io")
            .enable_all()
            .build()
            .map_err(|e| Error::Other(format!("не запустить сеть плеера: {e}")))?;
        let client = shared.media_client()?;
        let controls = Arc::new(Controls::default());
        let (renderer, commands, trash) = Renderer::new(controls.clone());
        let home = Arc::new(Mutex::new(Some(renderer)));
        let mut device = Device { home, broken: Arc::default(), stream: None };
        let format = device.open(&shared)?;
        let mut core = Core {
            shared: shared.clone(),
            io: runtime.handle().clone(),
            app,
            client,
            controls,
            commands,
            trash,
            outbox: VecDeque::new(),
            format,
            waker: thread::current(),
            playing: false,
            current: None,
            next: None,
            outgoing: None,
            crossfade_ms: 0,
            addresses: Default::default(),
            asked: None,
            holding: false,
            finishing: vec![],
            sent: None,
            dirty: false,
        };
        core.set_gain(shared.software_gain());
        core.set_transitions(*lock(&shared.transitions));
        Ok((device, runtime, core))
    };
    match prepare() {
        Ok((device, runtime, core)) => {
            *lock(&shared.core) = Some(core);
            let _ = ready.send(Ok(()));
            Dispatcher { shared, device, runtime, stop }.run();
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
}

impl StreamEngine {
    /// Движок с выводом на устройство по умолчанию.
    pub fn new(resolver: Arc<dyn StreamResolver>, downloads: Option<Arc<Store>>) -> Self {
        Self::with_output(resolver, default_output(), Tuning::default(), downloads)
    }

    pub(crate) fn with_output(resolver: Arc<dyn StreamResolver>, output: Arc<dyn Output>, tuning: Tuning, downloads: Option<Arc<Store>>) -> Self {
        let shared = Shared {
            resolver,
            output,
            tuning: Arc::new(tuning),
            events: broadcast::channel(64).0,
            volume: AtomicU32::new(1.0f32.to_bits()),
            volume_control: Mutex::new(None),
            transitions: Mutex::default(),
            core: Mutex::new(None),
            downloads,
            client: OnceLock::new(),
        };
        Self { shared: Arc::new(shared), worker: tokio::sync::Mutex::new(None) }
    }

    /// HTTP-клиент, которым плеер качает звук. Отдайте его сервису: если проверить адрес этим же клиентом,
    /// плееру достанется уже открытое соединение.
    pub fn media_client(&self) -> Result<reqwest::Client> {
        self.shared.media_client()
    }

    /// Сделать что-то с работающим движком и разбудить диспетчер.
    fn with_core<T>(&self, f: impl FnOnce(&mut Core) -> Result<T>) -> Result<T> {
        let mut core = lock(&self.shared.core);
        let core = core.as_mut().ok_or_else(|| Error::Other("плеер не запущен".into()))?;
        let result = f(core);
        core.waker.unpark();
        result
    }
}

impl Drop for StreamEngine {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.get_mut() {
            worker.signal();
        }
    }
}

#[async_trait]
impl Engine for StreamEngine {
    async fn activate(&self) -> Result<()> {
        let mut worker = self.worker.lock().await;
        if worker.is_some() {
            return Ok(());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, done) = oneshot::channel();
        let (shared, app, flag) = (self.shared.clone(), Handle::current(), stop.clone());
        let thread = thread::Builder::new()
            .name("player".into())
            .spawn(move || dispatch(shared, app, flag, ready))
            .map_err(|e| Error::Other(format!("не запустить плеер: {e}")))?;
        // Сохраняем сразу: брошенный `activate` всё равно остановит `release`.
        *worker = Some(Worker { stop, thread });
        let result = done.await.unwrap_or_else(|_| Err(Error::Other("плеер не запустился".into())));
        if result.is_err() {
            *worker = None;
        }
        result
    }

    async fn release(&self) -> Result<()> {
        let mut worker = self.worker.lock().await;
        if let Some(w) = worker.take() {
            w.signal();
            tokio::task::spawn_blocking(move || w.thread.join())
                .await
                .map_err(|_| Error::Other("плеер не остановился".into()))?
                .map_err(|_| Error::Other("плеер завершился с ошибкой".into()))?;
        }
        Ok(())
    }

    async fn load(&self, track: &Track, position_ms: u64, play: bool) -> Result<()> {
        self.with_core(|core| {
            // Подготовленный следующий может оказаться этим же треком: адрес пригодится.
            let stream = core.next.as_ref().and_then(|n| n.pipe.as_ref()).filter(|p| p.track.id == track.id).and_then(|p| p.origin.known());
            if let Some(pipe) = core.next.take().and_then(|n| n.pipe) {
                // Даже если он уже начался, `load` заменяет всё: событий не шлём.
                pipe.shared.state.store(CANCELLED, Release);
                core.send(Cmd::Next(None));
                core.drop_pipe(Some(pipe));
            }
            core.sent = None;
            core.set_playing(play);
            core.start(track.clone(), position_ms, stream, Change::Track)
        })
    }

    async fn set_next(&self, track: Option<&Track>) -> Result<()> {
        self.with_core(|core| {
            core.take_advance();
            if core.next.as_ref().map(|n| &n.track.id) == track.map(|t| &t.id) {
                return Ok(());
            }
            if !core.cancel_next_pipe() {
                core.take_advance();
            }
            core.next = track.map(|t| Next { track: t.clone(), pipe: None });
            Ok(())
        })
    }

    async fn play(&self) -> Result<()> {
        self.with_core(|core| {
            // После конца трека играем его заново.
            let finished = core.current.as_ref().filter(|c| c.pipe.is_none()).map(|c| (c.track.clone(), c.stream.clone()));
            core.set_playing(true);
            match finished {
                Some((track, stream)) => core.start(track, 0, stream, Change::Quick),
                None => Ok(()),
            }
        })
    }

    async fn pause(&self) -> Result<()> {
        self.with_core(|core| {
            core.set_playing(false);
            Ok(())
        })
    }

    async fn seek(&self, position_ms: u64) -> Result<()> {
        self.with_core(|core| core.seek(position_ms))
    }

    async fn set_volume(&self, volume: f32) -> Result<()> {
        if !volume.is_finite() {
            return Err(Error::InvalidInput("неверная громкость".into()));
        }
        let clamped = volume.clamp(0.0, 1.0);
        self.shared.volume.store(clamped.to_bits(), Relaxed);
        let control = lock(&self.shared.volume_control).clone();
        if let Some(ctrl) = control {
            ctrl.set_volume(clamped);
            if let Some(core) = lock(&self.shared.core).as_ref() {
                core.set_gain(1.0);
            }
        } else if let Some(core) = lock(&self.shared.core).as_ref() {
            core.set_gain(volume_gain(clamped));
        }
        Ok(())
    }

    async fn set_transitions(&self, wanted: Transitions) -> Result<()> {
        *lock(&self.shared.transitions) = wanted;
        if let Some(core) = lock(&self.shared.core).as_mut() {
            core.set_transitions(wanted);
        }
        Ok(())
    }

    fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.shared.events.subscribe()
    }
}
