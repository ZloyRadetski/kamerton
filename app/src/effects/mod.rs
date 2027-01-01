//! Эффекты от слов в тексте песни. Какое слово и когда — решает `kamerton_core::effects`,
//! здесь частицы двигаются по часам песни. Текст эффектов не ждёт и от них не зависит.

mod art;
mod icon;
mod motion;

pub use icon::icon;

use crate::{
    lyrics::wrap_words,
    ui::{self, AppWindow},
};
use kamerton_core::{
    LyricLine, LyricWord,
    effects::{Cue, EFFECT_MS, Matcher, units},
};
use slint::{Color, ComponentHandle as _, Model as _, ModelRc, VecModel};
use std::{borrow::Cow, cell::RefCell, rc::Rc, sync::Arc};

/// Эффект начинается, только если заметили его не позже этого: перемотка в середину не даёт вспышки.
const JOIN_MS: f32 = 600.0;
/// Шаг назад меньше этого — не перемотка. Без тика каждый кадр часы песни отстают от кадровых
/// на долю секунды, и поверь им эффекты, часы включались бы и выключались по кругу.
const JITTER_MS: f32 = 400.0;

/// Построчный текст как пословный: все слова поются в начале строки.
pub fn worded(line: &LyricLine) -> Cow<'_, LyricLine> {
    if !line.words.is_empty() {
        return Cow::Borrowed(line);
    }
    let words = units(line).into_iter().map(|u| LyricWord { at_ms: u.at_ms, end_ms: None, text: u.text, join_next: u.join_next }).collect();
    Cow::Owned(LyricLine { words, ..line.clone() })
}

/// Где на экране слово: ряд после переноса, всё левее него в этом ряду и само слово.
#[derive(Debug, Default, PartialEq)]
struct Spot {
    row: usize,
    rows: usize,
    prefix: String,
    word: String,
}

fn spot(line: &LyricLine, first: usize, count: usize, width: f32, font: f32) -> Option<Spot> {
    let (_, rows) = wrap_words(&worded(line), width, font, true);
    let mut start = 0;
    for (row, words) in rows.iter().enumerate() {
        if first >= start + words.len() {
            start += words.len();
            continue;
        }
        let at = first - start;
        let end = (at + count).min(words.len());
        let join = |words: &[(String, bool, i32, i32)]| -> String {
            words.iter().flat_map(|(text, space, ..)| [text.as_str(), if *space { " " } else { "" }]).collect()
        };
        return Some(Spot { row, rows: rows.len(), prefix: join(&words[..at]), word: join(&words[at..end]).trim_end().to_owned() });
    }
    None
}

#[derive(Default)]
struct Slot {
    cue: Option<usize>,
    /// Ширина слова и кегль: приходят из интерфейса, когда он разложил строку.
    size: Option<(f32, f32)>,
    back: Rc<VecModel<ui::FxSprite>>,
    front: Rc<VecModel<ui::FxSprite>>,
    waves_back: Rc<VecModel<ui::FxWave>>,
    waves_front: Rc<VecModel<ui::FxWave>>,
}

impl Slot {
    fn clear(&mut self) {
        self.cue = None;
        self.size = None;
        self.back.set_vec(Vec::new());
        self.front.set_vec(Vec::new());
        self.waves_back.set_vec(Vec::new());
        self.waves_front.set_vec(Vec::new());
    }
}

/// Что изменилось за тик и нужно передать в интерфейс.
#[derive(Default)]
struct Tick {
    /// Часам песни пора идти каждый кадр: эффект идёт или вот-вот начнётся.
    clock: bool,
    /// Какие места заняли или освободили.
    changed: [bool; 2],
    tint: [f32; 2],
}

pub struct Engine {
    matcher: Arc<Matcher>,
    cues: Vec<Cue>,
    slots: [Slot; 2],
    art: art::Cache,
    /// До какой миллисекунды песни уже дошли.
    now: f32,
}

impl Engine {
    pub fn new(matcher: Arc<Matcher>) -> Self {
        Self { matcher, cues: Vec::new(), slots: Default::default(), art: art::Cache::default(), now: 0.0 }
    }

    /// Новый текст или другие настройки. Возвращает, в каких строках есть эффекты.
    fn load(&mut self, lines: &[LyricLine], enabled: bool, off: &[String]) -> Vec<bool> {
        self.cues = if enabled { self.matcher.schedule(lines, |effect| !off.contains(&effect.id)) } else { Vec::new() };
        self.slots.iter_mut().for_each(Slot::clear);
        self.art.clear();
        self.now = 0.0;
        let mut marked = vec![false; lines.len()];
        for cue in &self.cues {
            marked[cue.line] = true;
        }
        marked
    }

    fn cue(&self, slot: usize) -> ui::FxCue {
        let Some((index, cue)) = self.slots[slot].cue.map(|i| (i, &self.cues[i])) else {
            return ui::FxCue { id: -1, line: -1, ..Default::default() };
        };
        let [r, g, b] = art::light(self.matcher.effects()[cue.effect].colors[0]);
        ui::FxCue {
            id: index as i32,
            line: cue.line as i32,
            first: cue.first as i32,
            count: cue.count as i32,
            color: Color::from_rgb_u8(r, g, b),
        }
    }

    /// Кадр на `now` миллисекунде песни.
    fn tick(&mut self, now: f32) -> Tick {
        let mut tick = Tick::default();
        let now = if now < self.now && self.now - now <= JITTER_MS { self.now } else { now };
        self.now = now;
        let age = |cue: &Cue| now - cue.at_ms as f32;
        for (i, slot) in self.slots.iter_mut().enumerate() {
            let Some(cue) = slot.cue else { continue };
            if !(0.0..=EFFECT_MS as f32).contains(&age(&self.cues[cue])) {
                slot.clear();
                tick.changed[i] = true;
            }
        }
        for (index, cue) in self.cues.iter().enumerate() {
            let t = age(cue);
            tick.clock |= (-JOIN_MS..=EFFECT_MS as f32).contains(&t);
            if !(0.0..=JOIN_MS).contains(&t) || self.slots.iter().any(|s| s.cue == Some(index)) {
                continue;
            }
            if let Some(i) = self.slots.iter().position(|s| s.cue.is_none()) {
                self.slots[i].cue = Some(index);
                tick.changed[i] = true;
            }
        }
        for i in 0..self.slots.len() {
            let Some(cue) = self.slots[i].cue.map(|c| &self.cues[c]) else { continue };
            let t = age(cue) / 1000.0;
            tick.tint[i] = (t / 0.2).clamp(0.0, 1.0) * ((motion::LIFE - t) / 0.6).clamp(0.0, 1.0);
            let Some((w, u)) = self.slots[i].size else { continue };
            let effect = &self.matcher.effects()[cue.effect];
            let frame = motion::frame(effect.motion, &effect.colors, t, w, u);
            let slot = &self.slots[i];
            sprites(&slot.back, &frame.back.particles, &mut self.art);
            sprites(&slot.front, &frame.front.particles, &mut self.art);
            waves(&slot.waves_back, &frame.back.waves);
            waves(&slot.waves_front, &frame.front.waves);
        }
        tick
    }
}

/// Строки переиспользуются: лишние прячутся, а не удаляются, чтобы не пересоздавать элементы каждый кадр.
fn pooled<T: Clone + Default + 'static>(model: &VecModel<T>, rows: impl ExactSizeIterator<Item = T>) {
    let used = rows.len();
    for (i, row) in rows.enumerate() {
        if i < model.row_count() {
            model.set_row_data(i, row);
        } else {
            model.push(row);
        }
    }
    for i in used..model.row_count() {
        model.set_row_data(i, T::default());
    }
}

fn sprites(model: &VecModel<ui::FxSprite>, particles: &[motion::Particle], art: &mut art::Cache) {
    let rows = particles.iter().map(|p| ui::FxSprite {
        image: art.get(p.art, p.color, p.mirror),
        x: p.x - p.w / 2.0,
        y: p.y - p.h / 2.0,
        w: p.w,
        h: p.h,
        angle: p.angle.to_degrees(),
        alpha: p.alpha,
        flip: p.flip,
    });
    pooled(model, rows);
}

fn waves(model: &VecModel<ui::FxWave>, waves: &[motion::Wave]) {
    let color = |[r, g, b]: art::Rgb, alpha: f32| Color::from_argb_u8((alpha.clamp(0.0, 1.0) * 255.0) as u8, r, g, b);
    let rows = waves.iter().map(|w| ui::FxWave {
        fill: w.fill.as_str().into(),
        crest: w.crest.as_str().into(),
        x: w.x,
        y: w.y,
        w: w.w,
        h: w.h,
        color: color(w.color, w.fill_alpha),
        clear: color(w.color, 0.0),
        crest_color: color(w.crest_color, w.crest_alpha),
        crest_width: w.crest_width,
    });
    pooled(model, rows);
}

/// Связать движок с интерфейсом. `lines` — текущий текст, общий с переносом строк.
pub fn install(ui: &AppWindow, engine: Rc<RefCell<Engine>>, lines: Rc<RefCell<Vec<LyricLine>>>) {
    let fx = ui.global::<ui::Fx>();
    // Программный рендер не умеет поворачивать и растягивать картинки: с ним эффектов нет.
    fx.set_supported(ui.window().set_rendering_notifier(|_, _| {}).is_ok());
    fx.set_a(engine.borrow().cue(0));
    fx.set_b(engine.borrow().cue(1));
    {
        let engine = engine.borrow();
        let [a, b] = &engine.slots;
        fx.set_a_back(ModelRc::from(a.back.clone()));
        fx.set_a_front(ModelRc::from(a.front.clone()));
        fx.set_a_waves_back(ModelRc::from(a.waves_back.clone()));
        fx.set_a_waves_front(ModelRc::from(a.waves_front.clone()));
        fx.set_b_back(ModelRc::from(b.back.clone()));
        fx.set_b_front(ModelRc::from(b.front.clone()));
        fx.set_b_waves_back(ModelRc::from(b.waves_back.clone()));
        fx.set_b_waves_front(ModelRc::from(b.waves_front.clone()));
    }

    let weak = ui.as_weak();
    let ticking = engine.clone();
    fx.on_tick(move |now| {
        let Some(ui) = weak.upgrade() else { return };
        let fx = ui.global::<ui::Fx>();
        if !fx.get_supported() {
            return;
        }
        let mut engine = ticking.borrow_mut();
        let tick = engine.tick(now);
        if tick.changed[0] {
            fx.set_a(engine.cue(0));
        }
        if tick.changed[1] {
            fx.set_b(engine.cue(1));
        }
        fx.set_a_tint(tick.tint[0]);
        fx.set_b_tint(tick.tint[1]);
        fx.set_clock(tick.clock);
    });

    let sizing = engine.clone();
    fx.on_size(move |slot, width, font| {
        if let Ok(mut engine) = sizing.try_borrow_mut()
            && let Some(slot) = usize::try_from(slot).ok().and_then(|i| engine.slots.get_mut(i))
        {
            slot.size = Some((width, font));
        }
    });

    fx.on_spot(move |_stamp, line, first, count, width, font| {
        let lines = lines.borrow();
        let found = usize::try_from(line)
            .ok()
            .and_then(|i| lines.get(i))
            .and_then(|line| spot(line, first.max(0) as usize, count.max(0) as usize, width, font));
        let found = found.unwrap_or_default();
        ui::FxSpot { row: found.row as i32, rows: found.rows.max(1) as i32, prefix: found.prefix.into(), word: found.word.into() }
    });
}

/// Пересчитать расписание и отдать интерфейсу. `off` — выключенные по отдельности.
pub fn reload(ui: &AppWindow, engine: &RefCell<Engine>, lines: &[LyricLine], enabled: bool, off: &[String]) {
    let marked = engine.borrow_mut().load(lines, enabled, off);
    let fx = ui.global::<ui::Fx>();
    fx.set_marked(ModelRc::new(VecModel::from(marked)));
    let engine = engine.borrow();
    fx.set_a(engine.cue(0));
    fx.set_b(engine.cue(1));
    fx.set_clock(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(text: &[(u64, &str)]) -> (Engine, Vec<bool>) {
        let lines: Vec<LyricLine> = text.iter().map(|(at, text)| LyricLine::timed(*at, *text)).collect();
        let mut engine = Engine::new(Arc::new(Matcher::builtin()));
        let marked = engine.load(&lines, true, &[]);
        (engine, marked)
    }

    #[test]
    fn starts_with_its_line_and_leaves_in_time() {
        let (mut engine, marked) = engine(&[(0, "просто слова"), (10_000, "я люблю дождь")]);
        assert_eq!(marked, [false, true]);
        assert!(!engine.tick(5_000.0).clock);
        assert!(engine.tick(9_500.0).clock, "часы должны идти заранее");
        assert!(engine.slots.iter().all(|s| s.cue.is_none()));

        let tick = engine.tick(10_100.0);
        assert_eq!(tick.changed, [true, true]);
        assert!(tick.tint[0] > 0.0);
        engine.slots[0].size = Some((90.0, 24.0));
        engine.tick(10_600.0);
        assert!(engine.slots[0].front.row_count() > 0);

        let tick = engine.tick(12_500.0);
        assert_eq!(tick.changed, [true, true]);
        assert!(!tick.clock);
        assert_eq!(engine.slots[0].front.row_count(), 0);
    }

    #[test]
    fn a_small_step_back_does_not_restart_the_clock() {
        let (mut engine, _) = engine(&[(10_000, "я люблю тебя")]);
        engine.tick(10_100.0);
        assert!(!engine.tick(12_500.0).clock);
        assert!(!engine.tick(12_300.0).clock, "иначе часы дрожат");
        assert!(engine.tick(10_000.0).clock, "а это уже перемотка");
    }

    #[test]
    fn seeking_into_the_middle_shows_nothing() {
        let (mut engine, _) = engine(&[(10_000, "я люблю тебя")]);
        engine.tick(11_000.0);
        assert!(engine.slots.iter().all(|s| s.cue.is_none()));
    }

    #[test]
    fn a_switched_off_effect_is_not_scheduled() {
        let lines = [LyricLine::timed(0, "я люблю дождь")];
        let mut engine = Engine::new(Arc::new(Matcher::builtin()));
        assert_eq!(engine.load(&lines, true, &["love".into(), "rain".into()]), [false]);
        assert_eq!(engine.load(&lines, false, &[]), [false]);
        assert_eq!(engine.load(&lines, true, &["love".into()]), [true]);
    }

    #[test]
    fn finds_the_word_in_its_row() {
        let line = LyricLine::timed(0, "я тебя очень сильно люблю");
        let wide = spot(&line, 4, 1, 2000.0, 24.0).unwrap();
        assert_eq!((wide.row, wide.rows, wide.prefix.as_str(), wide.word.as_str()), (0, 1, "я тебя очень сильно ", "люблю"));
        let narrow = spot(&line, 4, 1, 100.0, 24.0).unwrap();
        assert!(narrow.row > 0 && narrow.row == narrow.rows - 1);
        assert_eq!(spot(&line, 9, 1, 100.0, 24.0), None);
    }
}
