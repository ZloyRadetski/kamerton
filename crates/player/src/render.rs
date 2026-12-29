//! Половина звукового потока. `render` зовётся из колбэка устройства:
//! здесь нет блокировок и выделений памяти, всё общение идёт через атомики и очереди без блокировок.

use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::*},
};

/// Следующая дорожка ждёт своей очереди, уже играет или отменена.
pub(crate) const PENDING: u8 = 0;
pub(crate) const STARTED: u8 = 1;
pub(crate) const CANCELLED: u8 = 2;

/// Время нарастания и спада громкости, если плавность не просили: лишь бы не щёлкало.
const RAMP_SECS: f32 = 0.012;
/// Короче этого треки не накладываем: проще перейти встык.
const SHORTEST_OVERLAP_SECS: f32 = 0.05;
/// Громче этого при наложении звук мягко прижимается, чтобы сумма двух треков не хрипела.
const KNEE: f32 = 0.8;

#[derive(Default)]
pub(crate) struct DeckShared {
    pub state: AtomicU8,
    /// Декодер отдал все сэмплы.
    pub eof: AtomicBool,
    /// Декодер остановился с ошибкой: дальше сэмплов не будет.
    pub failed: AtomicBool,
    /// Всё отданное декодером уже ушло в устройство.
    pub drained: AtomicBool,
    pub starving: AtomicBool,
    /// Кадры, отправленные в устройство и принятые от декодера.
    pub played: AtomicU64,
    pub produced: AtomicU64,
    /// Наложение на следующий трек: на каком кадре дорожка кончится и сколько кадров оно длится. 0 — встык.
    pub ends_at: AtomicU64,
    pub overlap: AtomicU64,
}

/// Дорожка одного трека: стереосэмплы с частотой устройства.
pub(crate) struct Deck {
    pub samples: Consumer<f32>,
    pub shared: Arc<DeckShared>,
    /// Сколько сэмплов накопить перед стартом и после опустошения.
    pub prebuffer: usize,
}

impl Deck {
    /// `capacity` и `prebuffer` — в кадрах.
    pub fn new(capacity: usize, prebuffer: usize) -> (Deck, Producer<f32>) {
        let (producer, samples) = RingBuffer::new(capacity * 2);
        let shared = Arc::new(DeckShared { starving: AtomicBool::new(true), ..Default::default() });
        (Deck { samples, shared, prebuffer: prebuffer.min(capacity) * 2 }, producer)
    }

    fn ready(&self) -> bool {
        self.samples.slots() >= self.prebuffer.max(2) || self.shared.eof.load(Acquire) || self.shared.failed.load(Acquire)
    }

    fn pop(&mut self) -> Option<[f32; 2]> {
        if self.samples.slots() < 2 {
            return None;
        }
        let frame = [self.samples.pop().unwrap_or(0.0), self.samples.pop().unwrap_or(0.0)];
        // Пишет только колбэк, поэтому без атомарного сложения.
        self.shared.played.store(self.shared.played.load(Relaxed) + 1, Release);
        Some(frame)
    }

    /// Сколько кадров осталось до конца. Когда декодер закончил — точно, до этого — по длительности.
    fn left(&self) -> u64 {
        if self.shared.eof.load(Acquire) || self.shared.failed.load(Acquire) {
            return self.samples.slots() as u64 / 2;
        }
        self.shared.ends_at.load(Relaxed).saturating_sub(self.shared.played.load(Relaxed))
    }

    fn mark_drained(&self) {
        // Порядок важен: сначала флаг конца, потом пустота очереди.
        if (self.shared.eof.load(Acquire) || self.shared.failed.load(Acquire)) && self.samples.slots() < 2 {
            self.shared.drained.store(true, Release);
        }
    }
}

pub(crate) enum Cmd {
    /// Сменить играющую дорожку: старая затихает, следующая дорожка не трогается.
    Current(Option<Deck>, Change),
    Next(Option<Deck>),
}

/// Как быстро затихает старая дорожка.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Change {
    /// Перемотка, ошибка, конец: сразу.
    Quick,
    /// Включили другой трек: за время из настроек.
    Track,
}

/// Настройки, которые колбэк читает на ходу.
#[derive(Default)]
pub(crate) struct Controls {
    pub playing: AtomicBool,
    /// `f32` в битах: уже с кривой громкости.
    pub gain: AtomicU32,
    pub latency_us: AtomicU32,
    /// Плавность паузы и смены трека; 0 — без неё.
    pub pause_ms: AtomicU32,
    pub change_ms: AtomicU32,
}

/// Дорожка, которая затихает под уже начавшийся следующий трек.
struct Outgoing {
    deck: Deck,
    /// 0 — слышно только её, 1 — только новую.
    phase: f32,
}

pub(crate) struct Renderer {
    commands: Consumer<Cmd>,
    /// Отыгравшие дорожки: освобождать память в колбэке нельзя.
    trash: Producer<Deck>,
    pub controls: Arc<Controls>,
    current: Option<Deck>,
    next: Option<Deck>,
    outgoing: Option<Outgoing>,
    incoming: Option<(Option<Deck>, Change)>,
    /// Огибающая пауз и переключений, 0..1.
    envelope: f32,
    /// Включили после паузы: нарастаем столько же, сколько затихали.
    resuming: bool,
    gain: f32,
    rate: f32,
    channels: usize,
}

impl Renderer {
    pub fn new(controls: Arc<Controls>) -> (Renderer, Producer<Cmd>, Consumer<Deck>) {
        let (cmd_in, commands) = RingBuffer::new(16);
        let (trash, trash_out) = RingBuffer::new(64);
        let renderer = Renderer {
            commands,
            trash,
            controls,
            current: None,
            next: None,
            outgoing: None,
            incoming: None,
            envelope: 0.0,
            resuming: true,
            gain: 0.0,
            rate: 48_000.0,
            channels: 2,
        };
        (renderer, cmd_in, trash_out)
    }

    pub fn configure(&mut self, rate: u32, channels: u16) {
        self.rate = rate as f32;
        self.channels = usize::from(channels.max(1));
        self.envelope = 0.0;
    }

    /// Шаг огибающей на кадр при таком времени затухания.
    fn step(&self, ms: &AtomicU32) -> f32 {
        1.0 / (self.rate * (ms.load(Relaxed) as f32 / 1000.0).max(RAMP_SECS))
    }

    fn discard(&mut self, deck: Option<Deck>) {
        if let Some(deck) = deck {
            // Очередь мусора больше, чем может накопиться между разборами.
            if let Err(rtrb::PushError::Full(deck)) = self.trash.push(deck) {
                std::mem::forget(deck);
            }
        }
    }

    /// Принять команды. Зовётся и без устройства, чтобы дорожки не копились.
    pub fn apply(&mut self) {
        while let Ok(cmd) = self.commands.pop() {
            match cmd {
                Cmd::Current(deck, change) => {
                    let old = self.incoming.replace((deck, change)).and_then(|(deck, _)| deck);
                    self.discard(old);
                }
                Cmd::Next(deck) => {
                    let old = std::mem::replace(&mut self.next, deck);
                    self.discard(old);
                }
            }
        }
        if self.envelope == 0.0 {
            self.swap();
        }
    }

    fn swap(&mut self) {
        if let Some((deck, _)) = self.incoming.take() {
            self.end_overlap();
            let old = std::mem::replace(&mut self.current, deck);
            self.discard(old);
        }
    }

    /// Перейти на следующую дорожку прямо посреди буфера, без паузы.
    fn advance(&mut self) -> bool {
        let Some(next) = &self.next else { return false };
        if next.samples.slots() < 2 && !next.shared.eof.load(Acquire) {
            return false;
        }
        if next.shared.state.compare_exchange(PENDING, STARTED, AcqRel, Acquire).is_err() {
            return false;
        }
        next.shared.starving.store(false, Release);
        if let Some(old) = &self.current {
            old.shared.drained.store(true, Release);
        }
        let next = self.next.take();
        let old = std::mem::replace(&mut self.current, next);
        self.discard(old);
        true
    }

    fn end_overlap(&mut self) {
        if let Some(old) = self.outgoing.take() {
            old.deck.shared.drained.store(true, Release);
            self.discard(Some(old.deck));
        }
    }

    /// Пора ли начать следующий трек поверх конца текущего. Не готов — попробуем на следующем кадре,
    /// и наложение выйдет короче.
    fn overlap(&mut self) {
        let (Some(current), Some(next)) = (&self.current, &self.next) else { return };
        let length = current.shared.overlap.load(Relaxed);
        // Трек оборвался из-за ошибки: это не его конец, решать будет сессия.
        if length == 0 || self.outgoing.is_some() || current.shared.failed.load(Relaxed) {
            return;
        }
        let left = current.left();
        if left > length || (left as f32) < self.rate * SHORTEST_OVERLAP_SECS {
            return;
        }
        if current.shared.starving.load(Relaxed) || !next.ready() || next.samples.slots() < 2 {
            return;
        }
        if next.shared.state.compare_exchange(PENDING, STARTED, AcqRel, Acquire).is_err() {
            return;
        }
        next.shared.starving.store(false, Release);
        let next = self.next.take();
        self.outgoing = std::mem::replace(&mut self.current, next).map(|deck| Outgoing { deck, phase: 0.0 });
    }

    /// Подмешать затихающую дорожку. Мощность в сумме постоянна, поэтому провала посередине нет.
    fn mix(&mut self, frame: [f32; 2]) -> [f32; 2] {
        let Some(old) = &mut self.outgoing else { return frame };
        let left = old.deck.left();
        // Делим остаток на остаток: если трек кончается раньше обещанного, наложение само ускоряется.
        old.phase += (1.0 - old.phase) / left.max(1) as f32;
        let tail = old.deck.pop().unwrap_or([0.0; 2]);
        let (rise, fall) = (old.phase * std::f32::consts::FRAC_PI_2).sin_cos();
        if left <= 1 {
            self.end_overlap();
        }
        [0, 1].map(|i| soften(frame[i] * rise + tail[i] * fall))
    }

    fn frame(&mut self, playing: bool) -> Option<[f32; 2]> {
        loop {
            let deck = self.current.as_mut()?;
            if deck.shared.starving.load(Acquire) {
                if !deck.ready() {
                    return None;
                }
                deck.shared.starving.store(false, Release);
            }
            // `eof` читаем до очереди, иначе можно потерять хвост.
            let eof = deck.shared.eof.load(Acquire);
            let failed = deck.shared.failed.load(Acquire);
            if let Some(frame) = deck.pop() {
                return Some(frame);
            }
            if eof {
                if playing && self.incoming.is_none() && self.advance() {
                    continue;
                }
            } else if !failed {
                deck.shared.starving.store(true, Release);
                self.envelope = 0.0;
                self.resuming = false;
            }
            return None;
        }
    }

    pub fn render(&mut self, out: &mut [f32]) {
        self.apply();
        let playing = self.controls.playing.load(Acquire);
        let target = f32::from_bits(self.controls.gain.load(Relaxed));
        let quick = 1.0 / (self.rate * RAMP_SECS);
        let (pause, change) = (self.step(&self.controls.pause_ms), self.step(&self.controls.change_ms));
        self.resuming |= !playing;
        for frame in out.chunks_mut(self.channels) {
            frame.fill(0.0);
            if self.incoming.is_some() && self.envelope == 0.0 {
                self.swap();
            }
            let audible = playing && self.incoming.is_none();
            // На паузе после затухания ничего не читаем: позиция стоит.
            if !audible && self.envelope == 0.0 {
                continue;
            }
            self.gain += (target - self.gain).clamp(-quick, quick);
            if audible {
                self.overlap();
            }
            let Some([l, r]) = self.frame(playing) else {
                self.envelope = 0.0;
                continue;
            };
            let [l, r] = self.mix([l, r]);
            if audible {
                self.envelope = (self.envelope + if self.resuming { pause } else { quick }).min(1.0);
                self.resuming &= self.envelope < 1.0;
            } else {
                let step = match &self.incoming {
                    Some((_, Change::Quick)) => quick,
                    Some((_, Change::Track)) => change,
                    None => pause,
                };
                self.envelope = (self.envelope - step).max(0.0);
            }
            // Без изломов в начале и в конце: на долгом затухании они слышны.
            let g = self.envelope * self.envelope * (3.0 - 2.0 * self.envelope) * self.gain;
            match frame {
                [mono] => *mono = (l + r) * 0.5 * g,
                [left, right, ..] => (*left, *right) = (l * g, r * g),
                [] => {}
            }
        }
        if let Some(deck) = &self.current {
            deck.mark_drained();
        }
    }
}

/// Тихое не меняется, а пики плавно упираются в единицу.
fn soften(sample: f32) -> f32 {
    let over = sample.abs() - KNEE;
    if over <= 0.0 { sample } else { (KNEE + (1.0 - KNEE) * (over / (1.0 - KNEE)).tanh()).copysign(sample) }
}

/// Рендерер на время жизни потока устройства. Закрытый поток возвращает его владельцу.
pub(crate) struct Lease {
    renderer: Option<Renderer>,
    home: Arc<Mutex<Option<Renderer>>>,
}

impl Lease {
    pub fn take(home: &Arc<Mutex<Option<Renderer>>>) -> Option<Lease> {
        let renderer = home.lock().ok()?.take()?;
        Some(Lease { renderer: Some(renderer), home: home.clone() })
    }

    pub fn renderer(&mut self) -> &mut Renderer {
        self.renderer.as_mut().expect("рендерер на месте до drop")
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut home) = self.home.lock() {
            *home = self.renderer.take();
        }
    }
}
