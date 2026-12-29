//! Что сейчас должно играть и что играет на самом деле. Без ввода-вывода: команды для
//! Soloist копятся в `outbox`, события уходят в канал.
//!
//! Очередь принадлежит Kamerton, поэтому Soloist получает только текущий трек и ближе
//! к концу следующий. Убрать из очереди Soloist ничего нельзя: если следующий успел
//! смениться, это замечаем на переходе и не даём играть лишнему.

use crate::{
    Config,
    protocol::{Incoming, Item, Position, Snapshot, Status, command},
};
use kamerton_core::{EngineEvent, Error, MediaId, Track};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::broadcast, time::Instant};

/// Дальше этого места смена трека считается его концом.
const NEAR_END_MS: u64 = 5_000;
/// Сколько ждём перехода на следующий после остановки в конце.
const END_GRACE: Duration = Duration::from_millis(300);
const QUEUED_GRACE: Duration = Duration::from_secs(2);
const SKIP_LIMIT: Duration = Duration::from_secs(5);
const SEEK_SLACK_MS: u64 = 3_000;
const TICK_STATUS: Duration = Duration::from_millis(950);

/// Трек, который просит Kamerton.
#[derive(Clone)]
struct Wanted {
    id: MediaId,
    title: String,
    duration_ms: Option<u64>,
    uri: String,
    /// Spotify может подменить трек равнозначным с другим uri.
    alias: Option<String>,
}

impl Wanted {
    fn new(track: &Track) -> Self {
        Self {
            id: track.id.clone(),
            title: track.title.clone(),
            duration_ms: track.duration_ms,
            uri: format!("spotify:track:{}", track.id.raw),
            alias: None,
        }
    }

    fn is(&self, uri: &str) -> bool {
        self.uri == uri || self.alias.as_deref() == Some(uri)
    }

    /// Тот же трек под другим uri: совпадают название и длина.
    fn relinked(&self, item: &Item) -> bool {
        let same_length = self.duration_ms.zip(item.duration_ms).is_some_and(|(a, b)| a.abs_diff(b) <= 3_000);
        same_length && !item.name.is_empty() && item.name.to_lowercase() == self.title.to_lowercase()
    }
}

enum Phase {
    Empty,
    /// Трек выбран, но не играет: Soloist включит его по `play`.
    Cued,
    /// `flushed` — перед `play` пропускали чужую очередь, и смены трека до ответа ничего не значат.
    Loading {
        deadline: Instant,
        extended: bool,
        accepted: bool,
        flushed: bool,
        seek: Option<u64>,
    },
    Playing,
    /// Переступаем через трек, который уже не нужен.
    Skipping {
        deadline: Instant,
    },
    Finished,
}

pub struct Player {
    handover: Duration,
    load_limit: Duration,
    events: broadcast::Sender<EngineEvent>,
    pub outbox: Vec<(&'static str, String)>,
    /// Ошибка, после которой движок не работает.
    pub fatal: Option<Error>,
    /// Связи с Soloist нет: запоминаем желания, команды не копим.
    offline: bool,
    /// Команды, на которые ещё не пришёл ответ.
    pending: VecDeque<&'static str>,
    volume: Option<u8>,

    active: bool,
    status: Status,
    item: Option<Item>,
    /// Позиция `position` была верна в момент `position_at`.
    position: u64,
    position_at: Instant,
    speed: f64,
    /// Докуда дошёл текущий трек: переход мог успеть сбросить позицию.
    furthest: u64,
    /// Ручная очередь Soloist.
    queue: Vec<String>,
    /// Рекомендации автопродолжения, присланные самим Soloist для текущего трека.
    autoplay: Vec<String>,
    /// Что мы туда отдавали и что ещё не играло.
    handed: HashSet<String>,

    phase: Phase,
    current: Option<Wanted>,
    next: Option<Wanted>,
    play: bool,
    ending: Option<Instant>,
    changed: bool,
    reported: Instant,
}

impl Player {
    pub fn new(config: &Config, events: broadcast::Sender<EngineEvent>, volume: Option<u8>) -> Self {
        let now = Instant::now();
        Self {
            handover: config.handover,
            load_limit: config.load,
            events,
            outbox: Vec::new(),
            fatal: None,
            offline: false,
            pending: VecDeque::new(),
            volume,
            active: false,
            status: Status::Idle,
            item: None,
            position: 0,
            position_at: now,
            speed: 1.0,
            furthest: 0,
            queue: Vec::new(),
            autoplay: Vec::new(),
            handed: HashSet::new(),
            phase: Phase::Empty,
            current: None,
            next: None,
            play: false,
            ending: None,
            changed: false,
            reported: now,
        }
    }

    fn send(&mut self, name: &'static str, fields: Value) {
        if !self.offline {
            self.pending.push_back(name);
            self.outbox.push(command(name, fields));
        }
    }

    /// Команда отправлена, а ответа ещё нет: приходящее состояние может быть прежним.
    fn awaiting(&self, name: &str) -> bool {
        self.pending.contains(&name)
    }

    fn emit(&mut self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    // --- позиция

    fn duration(&self) -> Option<u64> {
        let current = self.current.as_ref()?;
        let reported = self.item.as_ref().filter(|i| current.is(&i.uri)).and_then(|i| i.duration_ms);
        reported.or(current.duration_ms)
    }

    fn moving(&self) -> bool {
        self.play && !self.offline && matches!(self.phase, Phase::Playing) && self.status == Status::Playing
    }

    fn position_now(&self) -> u64 {
        let moved = if self.moving() { (self.position_at.elapsed().as_millis() as f64 * self.speed) as u64 } else { 0 };
        let position = self.position + moved;
        self.duration().map_or(position, |d| position.min(d))
    }

    /// Зафиксировать позицию перед тем, как перестать её двигать.
    fn freeze(&mut self) {
        let position = self.position_now();
        self.set_position(position);
    }

    fn set_position(&mut self, ms: u64) {
        self.position = ms;
        self.position_at = Instant::now();
        self.changed = true;
    }

    fn near_end(&self) -> bool {
        self.duration().is_some_and(|d| self.furthest.max(self.position_now()) + NEAR_END_MS >= d)
    }

    fn sync(&mut self, p: Position) {
        // Часы Soloist те же, что у нас. Странную метку времени не учитываем.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let age = p.timestamp_ms.and_then(|t| now.checked_sub(t)).filter(|a| *a < 10_000).unwrap_or(0);
        self.speed = if p.speed > 0.0 { p.speed } else { 1.0 };
        self.set_position(p.position_ms + (age as f64 * p.speed) as u64);
    }

    // --- команды движка

    pub fn load(&mut self, track: &Track, position_ms: u64, play: bool) {
        // Переданный раньше следующий забывается.
        self.next = None;
        if play {
            self.start(Wanted::new(track), position_ms);
        } else {
            if self.sounding() {
                self.send("pause", json!({}));
            }
            self.current = Some(Wanted::new(track));
            self.cue(position_ms);
        }
    }

    fn sounding(&self) -> bool {
        matches!(self.status, Status::Playing | Status::Buffering) || matches!(self.phase, Phase::Loading { .. } | Phase::Skipping { .. })
    }

    fn cue(&mut self, position_ms: u64) {
        self.phase = Phase::Cued;
        self.play = false;
        self.ending = None;
        self.furthest = position_ms;
        self.set_position(position_ms);
    }

    /// Выбросить из очереди Soloist всё, что там осталось: иначе оно заиграет после трека.
    fn flush_queue(&mut self) -> bool {
        let mut left: HashSet<&String> = self.queue.iter().collect();
        left.extend(self.handed.iter());
        let count = left.len();
        if count > 0 {
            self.send("pause", json!({}));
            for _ in 0..count {
                self.send("skip_next", json!({}));
            }
        }
        self.queue.clear();
        self.autoplay.clear();
        self.handed.clear();
        count > 0
    }

    fn start(&mut self, wanted: Wanted, position_ms: u64) {
        let flushed = self.flush_queue();
        if !self.active {
            self.send("activate", json!({}));
        }
        self.send("play", json!({ "uri": wanted.uri }));
        // Повтор и перемешивание ведёт Kamerton.
        self.send("set_repeat_track", json!({ "enabled": false }));
        self.send("set_repeat_context", json!({ "enabled": false }));
        self.send("set_shuffle", json!({ "enabled": false }));
        self.current = Some(wanted);
        self.phase = Phase::Loading {
            deadline: Instant::now() + self.load_limit,
            extended: false,
            accepted: false,
            flushed,
            seek: (position_ms > 0).then_some(position_ms),
        };
        self.play = true;
        self.ending = None;
        self.furthest = position_ms;
        self.set_position(position_ms);
    }

    pub fn set_next(&mut self, track: Option<&Track>) {
        self.next = track.map(Wanted::new);
        self.hand_over();
    }

    pub fn resume(&mut self) {
        match self.phase {
            Phase::Empty => {}
            Phase::Cued | Phase::Finished => {
                if let Some(wanted) = self.current.clone() {
                    let position = if matches!(self.phase, Phase::Finished) { 0 } else { self.position };
                    self.start(wanted, position);
                }
            }
            _ => {
                self.send("play", json!({}));
                self.play = true;
                self.ending = None;
                self.position_at = Instant::now();
                self.changed = true;
            }
        }
    }

    pub fn pause(&mut self) {
        if matches!(self.phase, Phase::Empty | Phase::Cued | Phase::Finished) {
            return;
        }
        self.freeze();
        self.send("pause", json!({}));
        self.play = false;
        self.ending = None;
    }

    pub fn seek(&mut self, position_ms: u64) {
        match &mut self.phase {
            Phase::Empty => return,
            Phase::Loading { seek, .. } => *seek = Some(position_ms),
            Phase::Playing | Phase::Skipping { .. } => self.send("seek", json!({ "position_ms": position_ms })),
            Phase::Finished => self.phase = Phase::Cued,
            Phase::Cued => {}
        }
        self.ending = None;
        self.furthest = position_ms;
        self.set_position(position_ms);
    }

    pub fn set_volume(&mut self, volume: u8) {
        self.volume = Some(volume);
        self.send("set_volume", json!({ "volume": volume }));
    }

    // --- связь

    pub fn current_track_raw(&self) -> Option<&str> {
        self.current.as_ref().map(|w| w.id.raw.as_str())
    }

    pub fn autoplay_raws(&self) -> Vec<String> {
        self.autoplay
            .iter()
            .filter_map(|u| u.strip_prefix("spotify:track:").map(str::to_owned))
            .collect()
    }

    /// Связь с Soloist установлена.
    pub fn connected(&mut self) {
        self.offline = false;
        self.pending.clear();
        if let Some(volume) = self.volume {
            self.send("set_volume", json!({ "volume": volume }));
        }
    }

    pub fn disconnected(&mut self) {
        self.freeze();
        self.offline = true;
        self.pending.clear();
        self.outbox.clear();
    }

    /// Soloist перезапущен и ничего не помнит: вернуть трек на то же место.
    pub fn restarted(&mut self) {
        self.status = Status::Idle;
        self.item = None;
        self.active = false;
        self.queue.clear();
        self.autoplay.clear();
        self.handed.clear();
        self.connected();
        let Some(wanted) = self.current.clone() else {
            return;
        };
        match self.phase {
            Phase::Empty | Phase::Finished => {}
            _ if self.play => self.start(wanted, self.position),
            _ => self.cue(self.position),
        }
    }

    // --- сообщения Soloist

    pub fn incoming(&mut self, message: Incoming) {
        match message {
            Incoming::Auth { logged_in, active } => {
                if !logged_in {
                    self.fatal = Some(Error::AuthRequired);
                }
                if let Some(active) = active {
                    self.device(active);
                }
            }
            Incoming::State(state) => self.state(state),
            Incoming::Queue { manual, autoplay } => {
                self.queue = manual;
                if !autoplay.is_empty() {
                    self.autoplay = autoplay;
                }
            }
            Incoming::Accepted(name) => {
                if let Some(at) = self.pending.iter().position(|p| *p == name) {
                    self.pending.drain(..=at);
                }
                if name == "play" {
                    if let Phase::Loading { accepted, .. } = &mut self.phase {
                        *accepted = true;
                    }
                    self.try_confirm();
                }
            }
            Incoming::Error(message) => self.refused(&message),
        }
    }

    fn refused(&mut self, message: &str) {
        let name = self.pending.pop_front().unwrap_or_default();
        let lower = message.to_lowercase();
        tracing::warn!(command = name, message, "Soloist отказал");
        if lower.contains("authentication") {
            self.fatal = Some(Error::AuthRequired);
        } else if lower.contains("premium") {
            self.fatal = Some(Error::PremiumRequired);
        } else if name == "play" && matches!(self.phase, Phase::Loading { .. }) {
            self.fail(Error::Unavailable("Spotify не даёт сыграть этот трек".into()));
        }
    }

    fn fail(&mut self, error: Error) {
        if let Some(track) = self.current.as_ref().map(|w| w.id.clone()) {
            self.send("pause", json!({}));
            self.cue(0);
            self.changed = false;
            self.emit(EngineEvent::Failed { track, error });
        }
    }

    fn state(&mut self, state: Snapshot) {
        // Позиция до смены трека: в снимке она уже может быть от нового.
        self.furthest = self.furthest.max(self.position_now());
        if let Some(active) = state.active {
            self.device(active);
        }
        let item_changed = state.item.as_ref().is_some_and(|new| self.item.as_ref().is_none_or(|old| old.uri != new.uri));
        if let Some(item) = state.item {
            self.item = Some(item.clone());
            if item_changed {
                self.track_changed(item);
            }
        }
        if let Some(status) = state.status
            && status != self.status
        {
            self.freeze();
            self.status = status;
            self.status_changed(status);
        }
        if let Some(position) = state.position {
            // Позиция чужого трека нам не нужна.
            let ours = self.current.as_ref().zip(self.item.as_ref()).is_some_and(|(c, i)| c.is(&i.uri));
            // Пока перемотка без ответа, далёкая от цели позиция — ещё прежняя.
            let stale = self.awaiting("seek") && position.position_ms.abs_diff(self.position_now()) > SEEK_SLACK_MS;
            if ours && !stale && matches!(self.phase, Phase::Playing) {
                self.sync(position);
            }
        }
    }

    fn device(&mut self, active: bool) {
        let lost = self.active && !active;
        self.active = active;
        // Играть начали на другом устройстве.
        if lost && matches!(self.phase, Phase::Playing | Phase::Skipping { .. }) {
            self.freeze();
            self.cue(self.position);
        }
    }

    fn status_changed(&mut self, status: Status) {
        self.changed = true;
        let audible = matches!(status, Status::Playing | Status::Buffering);
        match self.phase {
            // Кнопки в приложении Spotify тоже управляют плеером.
            Phase::Playing if audible && !self.awaiting("pause") => {
                self.play = true;
                self.ending = None;
            }
            Phase::Playing if !audible && self.play && !self.awaiting("play") && !self.near_end() => self.play = false,
            Phase::Cued if audible && !self.awaiting("play") && !self.awaiting("pause") => {
                let ours = self.current.as_ref().zip(self.item.as_ref()).is_some_and(|(c, i)| c.is(&i.uri));
                if ours {
                    self.phase = Phase::Playing;
                    self.play = true;
                } else {
                    self.send("pause", json!({}));
                }
            }
            Phase::Finished if audible => self.send("pause", json!({})),
            _ => {}
        }
    }

    fn track_changed(&mut self, item: Item) {
        self.queue.retain(|uri| *uri != item.uri);
        let Some(current) = self.current.clone() else {
            return;
        };
        match self.phase {
            Phase::Loading { accepted, .. } => {
                // До ответа на `play` это могут быть пропущенные треки из очереди.
                if !current.is(&item.uri) && accepted && current.relinked(&item) {
                    self.current.as_mut().expect("проверен выше").alias = Some(item.uri);
                }
                self.try_confirm();
            }
            Phase::Playing | Phase::Skipping { .. } if !current.is(&item.uri) => self.moved_on(current, item),
            Phase::Finished => self.send("pause", json!({})),
            _ => {}
        }
    }

    /// Soloist сам ушёл с текущего трека.
    fn moved_on(&mut self, from: Wanted, item: Item) {
        let handed = self.handed.remove(&item.uri);
        if let Some(mut next) = self.next.clone() {
            let exact = next.is(&item.uri);
            if exact || (self.handed.contains(&next.uri) && next.relinked(&item)) {
                self.handed.remove(&next.uri);
                if !exact {
                    next.alias = Some(item.uri);
                }
                let to = next.id.clone();
                self.current = Some(next);
                self.next = None;
                self.phase = Phase::Playing;
                self.ending = None;
                self.furthest = 0;
                self.set_position(0);
                self.emit(EngineEvent::Advanced { from: from.id, to });
                return;
            }
            // Заиграл отменённый следующий, а нужный стоит в очереди за ним.
            if handed && self.handed.contains(&next.uri) {
                self.send("skip_next", json!({}));
                self.phase = Phase::Skipping { deadline: Instant::now() + SKIP_LIMIT };
                return;
            }
        }
        if handed || matches!(self.phase, Phase::Skipping { .. }) || self.near_end() {
            self.end(from.id);
        } else {
            // Что-то включили со стороны: молчим и ждём `play`.
            self.send("pause", json!({}));
            let position = self.furthest;
            self.cue(position);
        }
    }

    fn end(&mut self, track: MediaId) {
        self.send("pause", json!({}));
        self.phase = Phase::Finished;
        self.play = false;
        self.ending = None;
        self.changed = false;
        self.emit(EngineEvent::Ended { track });
    }

    fn try_confirm(&mut self) {
        let Phase::Loading { accepted, flushed, seek, .. } = self.phase else {
            return;
        };
        let Some((current, item)) = self.current.as_ref().zip(self.item.as_ref()) else {
            return;
        };
        if !current.is(&item.uri) || (flushed && !accepted) {
            return;
        }
        self.phase = Phase::Playing;
        self.changed = true;
        self.position_at = Instant::now();
        if let Some(ms) = seek {
            self.send("seek", json!({ "position_ms": ms }));
        }
        if !self.play {
            self.send("pause", json!({}));
        }
    }

    // --- время

    fn hand_over(&mut self) {
        if !matches!(self.phase, Phase::Playing) || !self.play {
            return;
        }
        let Some((current, next)) = self.current.as_ref().zip(self.next.as_ref()) else {
            return;
        };
        // Повтор того же трека Kamerton начнёт сам после `Ended`.
        if current.is(&next.uri) || self.handed.contains(&next.uri) {
            return;
        }
        let close = self.duration().is_none_or(|d| self.position_now() + self.handover.as_millis() as u64 >= d);
        if close {
            let uri = next.uri.clone();
            self.send("add_to_queue", json!({ "uri": uri }));
            self.handed.insert(uri);
        }
    }

    /// Зовётся несколько раз в секунду.
    pub fn tick(&mut self) {
        if self.offline {
            return;
        }
        let now = Instant::now();
        self.furthest = self.furthest.max(self.position_now());
        match self.phase {
            Phase::Loading { deadline, extended, .. } if now >= deadline => {
                let ours = self.current.as_ref().zip(self.item.as_ref()).is_some_and(|(c, i)| c.is(&i.uri));
                if ours {
                    // Ответа на `play` не было, но трек наш.
                    if let Phase::Loading { accepted, .. } = &mut self.phase {
                        *accepted = true;
                    }
                    self.try_confirm();
                } else if self.status == Status::Buffering && !extended {
                    if let Phase::Loading { deadline, extended, .. } = &mut self.phase {
                        (*deadline, *extended) = (now + self.load_limit, true);
                    }
                } else {
                    self.fail(Error::Unavailable("Spotify не начал этот трек".into()));
                }
            }
            Phase::Skipping { deadline } if now >= deadline => {
                if let Some(id) = self.current.as_ref().map(|w| w.id.clone()) {
                    self.end(id);
                }
            }
            Phase::Playing => {
                self.hand_over();
                self.watch_end(now);
            }
            _ => {}
        }
    }

    /// Конец трека без перехода на другой.
    fn watch_end(&mut self, now: Instant) {
        if !self.play {
            return;
        }
        let stopped = matches!(self.status, Status::Paused | Status::Idle) && self.near_end();
        // Страховка на случай, если о конце не сообщили вовсе.
        let overdue = self.moving()
            && self
                .duration()
                .is_some_and(|d| self.position + (self.position_at.elapsed().as_millis() as f64 * self.speed) as u64 > d + NEAR_END_MS);
        if !stopped && !overdue {
            self.ending = None;
            return;
        }
        let since = *self.ending.get_or_insert(now);
        let grace = if self.handed.is_empty() { END_GRACE } else { QUEUED_GRACE };
        if (overdue || now - since >= grace)
            && let Some(id) = self.current.as_ref().map(|w| w.id.clone())
        {
            self.end(id);
        }
    }

    /// Сообщить состояние, если оно сменилось или прошла секунда игры.
    pub fn report(&mut self) {
        if matches!(self.phase, Phase::Empty | Phase::Finished) || self.offline {
            return;
        }
        if !self.changed && !(self.play && self.reported.elapsed() >= TICK_STATUS) {
            return;
        }
        let Some(track) = self.current.as_ref().map(|w| w.id.clone()) else {
            return;
        };
        let loading = matches!(self.phase, Phase::Loading { .. } | Phase::Skipping { .. });
        self.changed = false;
        self.reported = Instant::now();
        let event = EngineEvent::Status {
            track,
            playing: self.play,
            buffering: self.play && (loading || self.status == Status::Buffering),
            position_ms: self.position_now(),
            duration_ms: self.duration(),
        };
        self.emit(event);
    }
}
