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

/// Время нарастания и спада громкости.
const RAMP_SECS: f32 = 0.012;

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

    fn mark_drained(&self) {
        // Порядок важен: сначала флаг конца, потом пустота очереди.
        if (self.shared.eof.load(Acquire) || self.shared.failed.load(Acquire)) && self.samples.slots() < 2 {
            self.shared.drained.store(true, Release);
        }
    }
}

pub(crate) enum Cmd {
    /// Сменить играющую дорожку: старая затихает, следующая дорожка не трогается.
    Current(Option<Deck>),
    Next(Option<Deck>),
}

/// Настройки, которые колбэк читает на ходу.
#[derive(Default)]
pub(crate) struct Controls {
    pub playing: AtomicBool,
    /// `f32` в битах: уже с кривой громкости.
    pub gain: AtomicU32,
    pub latency_us: AtomicU32,
}

pub(crate) struct Renderer {
    commands: Consumer<Cmd>,
    /// Отыгравшие дорожки: освобождать память в колбэке нельзя.
    trash: Producer<Deck>,
    pub controls: Arc<Controls>,
    current: Option<Deck>,
    next: Option<Deck>,
    incoming: Option<Option<Deck>>,
    /// Огибающая пауз и переключений, 0..1.
    envelope: f32,
    gain: f32,
    step: f32,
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
            incoming: None,
            envelope: 0.0,
            gain: 0.0,
            step: 0.002,
            channels: 2,
        };
        (renderer, cmd_in, trash_out)
    }

    pub fn configure(&mut self, rate: u32, channels: u16) {
        self.step = 1.0 / (rate as f32 * RAMP_SECS);
        self.channels = usize::from(channels.max(1));
        self.envelope = 0.0;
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
                Cmd::Current(deck) => {
                    let old = self.incoming.replace(deck).flatten();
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
        if let Some(deck) = self.incoming.take() {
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
            if deck.samples.slots() >= 2 {
                let frame = [deck.samples.pop().unwrap_or(0.0), deck.samples.pop().unwrap_or(0.0)];
                // Пишет только колбэк, поэтому без атомарного сложения.
                deck.shared.played.store(deck.shared.played.load(Relaxed) + 1, Release);
                return Some(frame);
            }
            if eof {
                if playing && self.incoming.is_none() && self.advance() {
                    continue;
                }
            } else if !failed {
                deck.shared.starving.store(true, Release);
                self.envelope = 0.0;
            }
            return None;
        }
    }

    pub fn render(&mut self, out: &mut [f32]) {
        self.apply();
        let playing = self.controls.playing.load(Acquire);
        let target = f32::from_bits(self.controls.gain.load(Relaxed));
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
            self.gain += (target - self.gain).clamp(-self.step, self.step);
            let Some([l, r]) = self.frame(playing) else {
                self.envelope = 0.0;
                continue;
            };
            self.envelope = if audible { (self.envelope + self.step).min(1.0) } else { (self.envelope - self.step).max(0.0) };
            let g = self.envelope * self.gain;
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
