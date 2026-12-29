//! Клип или анимированная обложка играющего трека: когда искать, что показать и что делать при неудаче.

use super::{Controller, Msg, SIDE_FROM, WIDE_FROM, model::FilmModel};
use crate::video::Moving;
use kamerton_core::{MediaId, Result, Service, Track};
use std::{pin::Pin, sync::Arc};

/// Поиск анимированной обложки альбома: трек и желаемая сторона в точках экрана.
pub type MotionFinder = Arc<dyn Fn(Track, u32) -> Pin<Box<dyn Future<Output = Result<Option<Moving>>> + Send>> + Send + Sync>;

/// Обложка мельче этого остаётся неподвижной: на ней ничего не разглядеть.
const SMALLEST: f32 = 80.0;

#[derive(Default)]
pub(super) struct Film {
    /// Умеет ли устройство показывать видео.
    pub ready: bool,
    pub finder: Option<MotionFinder>,
    /// Сколько точек экрана в одной точке интерфейса.
    pub scale: f32,
    of: Option<MediaId>,
    size: u32,
    /// Сколько раз не удалось показать для этого трека.
    failures: u32,
    /// Номер последнего запроса.
    asked: u64,
    shown: Option<(u64, Arc<Moving>)>,
}

impl Film {
    pub fn reset(&mut self) {
        self.of = None;
        self.size = 0;
        self.failures = 0;
        self.asked = 0;
        self.shown = None;
    }
}

async fn find(service: Arc<dyn Service>, finder: Option<MotionFinder>, clips: bool, track: Track, size: u32) -> Result<Option<Moving>> {
    let clip = if clips { service.clip(&track, size).await } else { Ok(None) };
    match (clip, finder) {
        (Ok(Some(clip)), _) => Ok(Some(Moving::Clip(clip))),
        // Обложка квадратная: при той же ширине точек в ней больше, чем в клипе.
        (failed, Some(finder)) => match finder(track, size * 4 / 3).await {
            Ok(None) => failed.map(|_| None),
            found => found,
        },
        (failed, None) => failed.map(|_| None),
    }
}

impl Controller {
    pub fn set_video(&mut self, ready: bool, finder: Option<MotionFinder>) {
        self.film.ready = ready;
        self.film.finder = finder;
    }

    pub fn set_scale(&mut self, scale: f32) {
        self.film.scale = scale;
    }

    /// Есть ли что настраивать: видео показывает хотя бы один сервис.
    pub(super) fn has_clips(&self) -> bool {
        self.film.ready && self.session.services().any(|s| s.info().capabilities.clips)
    }

    /// Сторона большой обложки на экране; `None` — её сейчас не видно.
    fn big_cover(&self) -> Option<f32> {
        let (width, height) = self.size;
        let wide = width >= WIDE_FROM;
        let side = match (self.player_open, wide) {
            (true, true) => (height - 32.0).min(width - 404.0),
            (true, false) if self.lyrics_expanded => return None,
            (true, false) => (width - 24.0).min(height * 0.6),
            (false, _) if width >= SIDE_FROM => (height - 456.0).min(372.0),
            (false, _) => return None,
        };
        (side >= SMALLEST).then_some(side)
    }

    /// Меньшая сторона клипа, которой хватит на экране.
    fn film_size(&self) -> Option<u32> {
        let shown = self.big_cover()? * self.film.scale.max(1.0) * 9.0 / 16.0;
        Some(match shown {
            ..=400.0 => 360,
            ..=620.0 => 480,
            _ => 720,
        })
    }

    /// Поискать, если трек играет, обложку видно, а ответа ещё нет. Звук важнее: пока он грузится, ждём.
    pub(super) fn load_film(&mut self) {
        let current = self.current_track().map(|t| &t.id);
        if self.film.of.is_some() && self.film.of.as_ref() != current {
            self.film.reset();
        }
        let wanted = self.film.ready && self.capabilities().clips && (self.prefs.clips || self.prefs.motion);
        let Some(size) = self.film_size().filter(|_| wanted && self.moving()) else { return };
        let Some(track) = self.current_track().cloned() else { return };
        if self.active.as_deref() != Some(track.id.service.as_str()) || (self.film.of.is_some() && self.film.size >= size) {
            return;
        }
        // Прежнюю картинку при увеличении не бросаем: новая встанет на её место.
        self.film.of = Some(track.id.clone());
        self.film.size = size;
        let clips = self.prefs.clips && self.film.failures < 2;
        let finder = self.film.finder.clone().filter(|_| self.prefs.motion);
        let seq = self.request(|s, t| async move { Msg::Film(t, find(s, finder, clips, track, size).await) });
        self.film.asked = seq.unwrap_or_default();
    }

    pub(super) fn on_film(&mut self, seq: u64, result: Result<Option<Moving>>) {
        // Не нашли крупнее — остаётся то, что уже идёт.
        if let Ok(Some(moving)) = result
            && self.film.asked == seq
        {
            self.film.shown = Some((seq, Arc::new(moving)));
        }
    }

    /// Показать не вышло. Адрес клипа мог устареть, поэтому один раз ищем снова, потом обходимся обложкой.
    pub(super) fn film_failed(&mut self, seq: u64) {
        if self.film.shown.as_ref().is_none_or(|s| s.0 != seq) {
            return;
        }
        self.film.failures += 1;
        self.film.shown = None;
        if self.film.failures <= 2 {
            self.film.of = None;
            self.film.size = 0;
        }
    }

    pub(super) fn film_model(&self) -> Option<FilmModel> {
        self.big_cover()?;
        let track = self.film.of.clone().filter(|id| self.current_track().is_some_and(|t| t.id == *id))?;
        let (seq, moving) = self.film.shown.clone()?;
        Some(FilmModel { seq, track, moving })
    }
}
