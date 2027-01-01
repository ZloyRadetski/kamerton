//! `Engine` поверх Soloist: запуск, связь, перезапуск после падения и остановка.

use crate::{
    Config,
    platform::Process,
    player::Player,
    protocol::{Incoming, parse},
    soloist::{self, Soloist},
    store,
};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use kamerton_core::{Engine, EngineEvent, Error, Result, Track};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::{broadcast, mpsc, watch},
    time::{Instant, MissedTickBehavior, interval, sleep, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Сколько даём процессу выйти по-хорошему.
const GRACE: Duration = Duration::from_secs(3);
/// Второй сбой за это время уже не чиним.
const RECOVER_PERIOD: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_millis(100);

enum Msg {
    Load { track: Box<Track>, position_ms: u64, play: bool },
    Next(Option<Box<Track>>),
    Play,
    Pause,
    Seek(u64),
    Volume(f32),
    Release,
}

fn volume_pct(volume: f32) -> u8 {
    (volume.clamp(0.0, 1.0) * 100.0).round() as u8
}

type Ready = watch::Receiver<Option<Result<()>>>;

/// Работающий движок. `ready` закрывается, когда задача полностью убралась за собой.
#[derive(Clone)]
struct Actor {
    tx: mpsc::UnboundedSender<Msg>,
    ready: Ready,
}

pub struct SoloistEngine {
    soloist: Arc<Soloist>,
    config: Config,
    events: broadcast::Sender<EngineEvent>,
    actor: Mutex<Option<Actor>>,
    volume: Arc<Mutex<Option<f32>>>,
    /// Последние рекомендации автопродолжения от Soloist: `(raw текущего трека, список raw)`.
    autoplay: Arc<Mutex<Option<(String, Vec<String>)>>>,
}

impl SoloistEngine {
    pub(crate) fn new(soloist: Arc<Soloist>, config: Config) -> Self {
        Self {
            soloist,
            config,
            events: broadcast::channel(64).0,
            actor: Default::default(),
            volume: Default::default(),
            autoplay: Default::default(),
        }
    }

    /// Треки автопродолжения, которые сам Soloist подобрал для `seed_raw`.
    pub(crate) fn autoplay_for(&self, seed_raw: &str) -> Vec<String> {
        self.autoplay
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(seed, _)| seed == seed_raw)
            .map(|(_, ids)| ids.iter().filter(|id| id.as_str() != seed_raw).cloned().collect())
            .unwrap_or_default()
    }

    fn send(&self, msg: Msg) -> Result<()> {
        let actor = self.actor.lock().unwrap().clone();
        actor.and_then(|a| a.tx.send(msg).ok()).ok_or_else(|| Error::Other("плеер Spotify не запущен".into()))
    }
}

#[async_trait]
impl Engine for SoloistEngine {
    async fn activate(&self) -> Result<()> {
        let mut ready = {
            let mut slot = self.actor.lock().unwrap();
            match slot.as_ref().filter(|a| !a.tx.is_closed()) {
                Some(actor) => actor.ready.clone(),
                None => {
                    let (tx, rx) = mpsc::unbounded_channel();
                    let (done, ready) = watch::channel(None);
                    let initial_pct = self.volume.lock().unwrap().map(volume_pct);
                    let player = Player::new(&self.config, self.events.clone(), initial_pct);
                    #[cfg(target_os = "linux")]
                    let (pulse_tx, pulse_rx) = mpsc::unbounded_channel();
                    let worker = Worker {
                        soloist: self.soloist.clone(),
                        startup: self.config.startup,
                        events: self.events.clone(),
                        autoplay: self.autoplay.clone(),
                        volume: self.volume.clone(),
                        process: None,
                        socket: None,
                        player,
                        recovered: None,
                        #[cfg(target_os = "linux")]
                        pulse: None,
                        #[cfg(target_os = "linux")]
                        pulse_tx,
                        #[cfg(target_os = "linux")]
                        pulse_rx,
                    };
                    tokio::spawn(worker.run(rx, done));
                    *slot = Some(Actor { tx, ready: ready.clone() });
                    ready
                }
            }
        };
        match ready.wait_for(Option::is_some).await {
            Ok(result) => result.clone().unwrap_or(Ok(())),
            Err(_) => Err(Error::Other("запуск плеера отменён".into())),
        }
    }

    async fn release(&self) -> Result<()> {
        let Some(mut actor) = self.actor.lock().unwrap().clone() else {
            return Ok(());
        };
        let _ = actor.tx.send(Msg::Release);
        // Ошибка здесь и есть конец задачи: процесс остановлен и его дождались.
        while actor.ready.changed().await.is_ok() {}
        let mut slot = self.actor.lock().unwrap();
        if slot.as_ref().is_some_and(|a| a.tx.same_channel(&actor.tx)) {
            *slot = None;
        }
        *self.autoplay.lock().unwrap() = None;
        Ok(())
    }

    async fn load(&self, track: &Track, position_ms: u64, play: bool) -> Result<()> {
        self.send(Msg::Load { track: Box::new(track.clone()), position_ms, play })
    }
    async fn set_next(&self, track: Option<&Track>) -> Result<()> {
        self.send(Msg::Next(track.cloned().map(Box::new)))
    }
    async fn play(&self) -> Result<()> {
        self.send(Msg::Play)
    }
    async fn pause(&self) -> Result<()> {
        self.send(Msg::Pause)
    }
    async fn seek(&self, position_ms: u64) -> Result<()> {
        self.send(Msg::Seek(position_ms))
    }
    async fn set_volume(&self, volume: f32) -> Result<()> {
        if !volume.is_finite() {
            return Err(Error::InvalidInput("неверная громкость".into()));
        }
        let clamped = volume.clamp(0.0, 1.0);
        *self.volume.lock().unwrap() = Some(clamped);
        // Без запущенного плеера громкость просто запоминается.
        let _ = self.send(Msg::Volume(clamped));
        Ok(())
    }

    fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }
}

fn apply(player: &mut Player, msg: Msg) {
    match msg {
        Msg::Load { track, position_ms, play } => player.load(&track, position_ms, play),
        Msg::Next(track) => player.set_next(track.as_deref()),
        Msg::Play => player.resume(),
        Msg::Pause => player.pause(),
        Msg::Seek(ms) => player.seek(ms),
        Msg::Volume(v) => player.set_volume(volume_pct(v)),
        Msg::Release => {}
    }
}

async fn connect(port: u16) -> Option<Socket> {
    let url = format!("ws://127.0.0.1:{port}");
    timeout(Duration::from_secs(2), tokio_tungstenite::connect_async(url)).await.ok()?.ok().map(|(socket, _)| socket)
}

/// Дождаться, пока Soloist подтвердит вход. Возвращает всё, что он успел прислать.
async fn greet(socket: &mut Socket) -> Result<Vec<Incoming>> {
    let mut seen = Vec::new();
    while let Some(Ok(frame)) = socket.next().await {
        let Message::Text(text) = frame else { continue };
        let Some(message) = parse(&text) else {
            continue;
        };
        // Пока сессия восстанавливается, «не вошёл» — ещё не отказ.
        if matches!(message, Incoming::Auth { logged_in: false, .. }) {
            continue;
        }
        let logged_in = matches!(message, Incoming::Auth { logged_in: true, .. });
        seen.push(message);
        if logged_in {
            return Ok(seen);
        }
    }
    Err(Error::Other("Soloist закрыл соединение".into()))
}

/// Запустить Soloist и соединиться с ним. Процесс остаётся в `process`, даже если нас отменят.
async fn launch(soloist: &Soloist, startup: Duration, process: &mut Option<Process>) -> Result<(Socket, Vec<Incoming>)> {
    let path = soloist.store.get(store::SOLOIST_PATH).await?.ok_or(Error::AuthRequired)?;
    if !soloist.store.has(store::PAIRED).await? {
        return Err(Error::AuthRequired);
    }
    let running = process.insert(soloist.serve(&path).await?);
    let deadline = Instant::now() + startup;
    let mut socket = loop {
        if let Some(status) = running.child.try_wait().map_err(|e| Error::Other(format!("Soloist: {e}")))? {
            return Err(soloist::exit_error(status).unwrap_or_else(|| Error::Other("Soloist сразу вышел".into())));
        }
        if let Some(port) = soloist.ws_port().await
            && let Some(socket) = connect(port).await
        {
            break socket;
        }
        if Instant::now() >= deadline {
            return Err(Error::Other("Soloist не запустился".into()));
        }
        sleep(Duration::from_millis(50)).await;
    };
    // Вышел по пути — причина в коде выхода.
    let seen = tokio::select! {
        status = running.wait() => Err(status.ok().and_then(soloist::exit_error).unwrap_or_else(|| Error::Other("Soloist вышел".into()))),
        seen = timeout(deadline.saturating_duration_since(Instant::now()), greet(&mut socket)) => match seen {
            Ok(seen) => seen,
            // Сохранённая сессия не восстановилась: нужно подключить заново.
            Err(_) => Err(Error::AuthRequired),
        },
    };
    Ok((socket, seen?))
}

struct Worker {
    soloist: Arc<Soloist>,
    startup: Duration,
    events: broadcast::Sender<EngineEvent>,
    autoplay: Arc<Mutex<Option<(String, Vec<String>)>>>,
    volume: Arc<Mutex<Option<f32>>>,
    process: Option<Process>,
    socket: Option<Socket>,
    player: Player,
    /// Когда чинили в прошлый раз.
    recovered: Option<Instant>,
    #[cfg(target_os = "linux")]
    pulse: Option<crate::pulse::PidVolumeSync>,
    #[cfg(target_os = "linux")]
    pulse_tx: mpsc::UnboundedSender<crate::pulse::PulseEvent>,
    #[cfg(target_os = "linux")]
    pulse_rx: mpsc::UnboundedReceiver<crate::pulse::PulseEvent>,
}

enum Happened {
    Command(Option<Msg>),
    Frame(Option<Message>),
    #[cfg(target_os = "linux")]
    Pulse(crate::pulse::PulseEvent),
    Exit,
    Tick,
}

/// Дождаться команды отпустить движок. Остальные команды применяются по дороге.
async fn released(rx: &mut mpsc::UnboundedReceiver<Msg>, player: &mut Player) {
    loop {
        match rx.recv().await {
            None | Some(Msg::Release) => return,
            Some(msg) => apply(player, msg),
        }
    }
}

impl Worker {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Msg>, done: watch::Sender<Option<Result<()>>>) {
        let started = tokio::select! {
            started = launch(&self.soloist, self.startup, &mut self.process) => Some(started),
            () = released(&mut rx, &mut self.player) => None,
        };
        match started {
            Some(Ok((socket, seen))) => {
                for key in [store::EXPIRED, store::REPAIR] {
                    let _ = self.soloist.store.delete(key).await;
                }
                self.socket = Some(socket);
                self.player.connected();
                self.attach_pulse();
                for message in seen {
                    self.player.incoming(message);
                }
                self.sync_autoplay();
                done.send_replace(Some(Ok(())));
                let failure = self.serve(&mut rx).await;
                rx.close();
                self.stop().await;
                if let Some(error) = failure {
                    self.report_failure(&error).await;
                    let _ = self.events.send(EngineEvent::EngineFailed(error));
                }
            }
            Some(Err(error)) => {
                rx.close();
                self.stop().await;
                self.report_failure(&error).await;
                done.send_replace(Some(Err(error)));
            }
            None => {
                rx.close();
                self.stop().await;
            }
        }
    }

    fn sync_autoplay(&self) {
        let Some(current) = self.player.current_track_raw() else {
            return;
        };
        let ids = self.player.autoplay_raws();
        if !ids.is_empty() {
            *self.autoplay.lock().unwrap() = Some((current.to_owned(), ids));
        }
    }

    /// Запомнить причину, чтобы вход предложил нужный шаг.
    async fn report_failure(&self, error: &Error) {
        self.soloist.note(error).await;
        if *error == Error::AuthRequired && self.soloist.store.has(store::PAIRED).await.unwrap_or(false) {
            let _ = self.soloist.store.set(store::REPAIR, "1").await;
        }
    }

    #[cfg(target_os = "linux")]
    fn attach_pulse(&mut self) {
        self.pulse = None;
        let Some(pid) = self.process.as_ref().and_then(|p| p.child.id()) else {
            return;
        };
        let initial = self.volume.lock().unwrap().unwrap_or(1.0);
        let tx = self.pulse_tx.clone();
        self.pulse = crate::pulse::PidVolumeSync::connect(
            pid,
            initial,
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        );
    }

    #[cfg(not(target_os = "linux"))]
    fn attach_pulse(&mut self) {}

    fn apply_command(&mut self, msg: Msg) {
        match msg {
            Msg::Volume(v) => {
                #[cfg(target_os = "linux")]
                if self.pulse.as_ref().is_some_and(|p| p.set_volume(v)) {
                    // Громкостью управляет PulseAudio/PipeWire — сам Soloist держим на 100%, без двойного ослабления.
                    return;
                }
                self.player.set_volume(volume_pct(v));
            }
            other => apply(&mut self.player, other),
        }
    }

    async fn stop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            self.pulse = None;
        }
        if let Some(mut socket) = self.socket.take() {
            let goodbye = async {
                for name in ["pause", "deactivate"] {
                    let (_, text) = crate::protocol::command(name, Default::default());
                    let _ = socket.send(Message::text(text)).await;
                }
                let _ = socket.close(None).await;
            };
            let _ = timeout(Duration::from_millis(500), goodbye).await;
        }
        if let Some(process) = self.process.take() {
            process.stop(GRACE).await;
        }
    }

    /// Отдать накопленные команды. `false` — связи больше нет.
    async fn flush(&mut self) -> bool {
        let Some(socket) = self.socket.as_mut() else {
            return false;
        };
        let send = async {
            for (_, text) in self.player.outbox.drain(..) {
                socket.feed(Message::text(text)).await?;
            }
            socket.flush().await
        };
        matches!(timeout(Duration::from_secs(2), send).await, Ok(Ok(())))
    }

    /// Работа до `release` (`None`) или до неустранимой ошибки.
    async fn serve(&mut self, rx: &mut mpsc::UnboundedReceiver<Msg>) -> Option<Error> {
        let mut tick = interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            if let Some(error) = self.player.fatal.take() {
                return Some(error);
            }
            self.player.report();
            let happened = if !self.flush().await {
                Happened::Frame(None)
            } else {
                let (Some(socket), Some(process)) = (self.socket.as_mut(), self.process.as_mut()) else {
                    return Some(Error::Other("Soloist потерян".into()));
                };
                #[cfg(target_os = "linux")]
                let happened = {
                    let pulse_rx = &mut self.pulse_rx;
                    tokio::select! {
                        msg = rx.recv() => Happened::Command(msg),
                        Some(ev) = pulse_rx.recv() => Happened::Pulse(ev),
                        frame = socket.next() => Happened::Frame(frame.and_then(|f| f.ok()).filter(|f| !f.is_close())),
                        _ = process.wait() => Happened::Exit,
                        _ = tick.tick() => Happened::Tick,
                    }
                };
                #[cfg(not(target_os = "linux"))]
                let happened = tokio::select! {
                    msg = rx.recv() => Happened::Command(msg),
                    frame = socket.next() => Happened::Frame(frame.and_then(|f| f.ok()).filter(|f| !f.is_close())),
                    _ = process.wait() => Happened::Exit,
                    _ = tick.tick() => Happened::Tick,
                };
                happened
            };
            match happened {
                Happened::Command(None | Some(Msg::Release)) => return None,
                Happened::Command(Some(msg)) => self.apply_command(msg),
                #[cfg(target_os = "linux")]
                Happened::Pulse(ev) => match ev {
                    crate::pulse::PulseEvent::Attached => {
                        // Системный поток Soloist уже выставлен в нужную громкость — снимаем программное ослабление.
                        self.player.set_volume(100);
                    }
                    crate::pulse::PulseEvent::Detached => {
                        if let Some(v) = *self.volume.lock().unwrap() {
                            self.player.set_volume(volume_pct(v));
                        }
                    }
                    crate::pulse::PulseEvent::VolumeChanged(v) => {
                        *self.volume.lock().unwrap() = Some(v);
                        let _ = self.events.send(EngineEvent::VolumeChanged(v));
                    }
                },
                Happened::Frame(Some(Message::Text(text))) => {
                    if let Some(message) = parse(&text) {
                        self.player.incoming(message);
                        self.sync_autoplay();
                    }
                }
                Happened::Frame(Some(_)) => {}
                Happened::Tick => self.player.tick(),
                Happened::Frame(None) | Happened::Exit => match self.recover(rx).await {
                    Ok(true) => {}
                    Ok(false) => return None,
                    Err(error) => return Some(error),
                },
            }
        }
    }

    /// Одна попытка: переподключиться к живому процессу или запустить новый.
    /// `Ok(false)` — пока чинили, попросили отпустить движок.
    async fn recover(&mut self, rx: &mut mpsc::UnboundedReceiver<Msg>) -> Result<bool> {
        self.socket = None;
        self.player.disconnected();
        let exit = match self.process.as_mut() {
            Some(process) => timeout(Duration::from_millis(500), process.wait()).await.ok(),
            None => None,
        };
        if let Some(status) = &exit {
            self.process = None;
            if let Some(e @ Error::PlayerOutdated(_)) = status.as_ref().ok().copied().and_then(soloist::exit_error) {
                return Err(e);
            }
        }
        if self.recovered.replace(Instant::now()).is_some_and(|at| at.elapsed() < RECOVER_PERIOD) {
            return Err(Error::Other("Soloist снова перестал работать".into()));
        }
        tracing::warn!(crashed = exit.is_some(), "связь с Soloist потеряна, восстанавливаем");
        if exit.is_none() {
            // Процесс жив: достаточно соединиться заново.
            let port = self.soloist.ws_port().await.ok_or_else(|| Error::Other("Soloist не отвечает".into()))?;
            let mut socket = connect(port).await.ok_or_else(|| Error::Other("Soloist не отвечает".into()))?;
            let seen = timeout(self.startup, greet(&mut socket)).await.map_err(|_| Error::Other("Soloist не отвечает".into()))??;
            self.socket = Some(socket);
            self.player.connected();
            for message in seen {
                self.player.incoming(message);
            }
            return Ok(true);
        }
        let started = tokio::select! {
            started = launch(&self.soloist, self.startup, &mut self.process) => started,
            () = released(rx, &mut self.player) => return Ok(false),
        };
        let (socket, seen) = started?;
        self.socket = Some(socket);
        if let Some(v) = *self.volume.lock().unwrap() {
            self.player.set_volume(volume_pct(v));
        }
        self.player.restarted();
        self.attach_pulse();
        for message in seen {
            self.player.incoming(message);
        }
        Ok(true)
    }
}
