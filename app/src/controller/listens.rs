//! Что и сколько раз слушали. Хранится только на этом компьютере.

mod report;
pub use report::{Bucket, Group, Period, Report};

use chrono::{DateTime, Local, TimeZone};
use kamerton_core::{Blocklist, MediaId, Track};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    time::{Duration, Instant},
};

/// Прослушивания старше трёх месяцев забываем.
const KEEP_DAYS: u32 = 92;
/// С какого числа прослушиваний трек считается любимым.
pub const MIN_PLAYS: u32 = 3;
/// Столько звучания хватает и для очень длинного трека.
const ENOUGH: Duration = Duration::from_secs(4 * 60);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Heard {
    /// Метаданные нужны только для треков с недавними прослушиваниями (окно 92 дней).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    track: Option<Track>,
    /// День от 1970 года → сколько раз.
    days: BTreeMap<u32, u32>,
    /// Сколько раз трек прослушали за всё время (не сбрасывается после 92 дней).
    #[serde(default)]
    total: u32,
}

impl Heard {
    fn all_time(&self) -> u32 {
        self.total.max(self.days.values().sum())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Listens(HashMap<MediaId, Heard>);

/// Номер сегодняшнего дня от 1970 года по местному времени: так день считает сам слушатель.
pub fn today() -> u32 {
    day_of(&Local::now())
}

fn day_of<Tz: TimeZone>(moment: &DateTime<Tz>) -> u32 {
    moment.date_naive().to_epoch_days().max(0) as u32
}

impl Listens {
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join("listens.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) {
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(dir)?;
            let temp = dir.join("listens.json.new");
            std::fs::write(&temp, serde_json::to_vec(self)?)?;
            std::fs::rename(temp, dir.join("listens.json"))
        };
        if let Err(error) = write() {
            tracing::warn!("прослушивания не сохранены: {error}");
        }
    }

    pub fn add(&mut self, track: &Track, day: u32) {
        let heard = self.0.entry(track.id.clone()).or_insert_with(|| Heard { track: Some(track.clone()), days: BTreeMap::new(), total: 0 });
        if heard.track.is_none() {
            heard.track = Some(track.clone());
        }
        heard.total = heard.all_time() + 1;
        *heard.days.entry(day).or_default() += 1;
        self.prune(day);
    }

    pub fn count(&self, id: &MediaId) -> u32 {
        self.0.get(id).map_or(0, Heard::all_time)
    }

    pub fn checksum(&self) -> u64 {
        self.0.values().map(|h| h.all_time() as u64).sum()
    }

    pub fn prune(&mut self, day: u32) {
        let from = day.saturating_sub(KEEP_DAYS);
        self.0.retain(|_, heard| {
            heard.total = heard.all_time();
            heard.days.retain(|d, _| *d >= from);
            if heard.days.is_empty() {
                // Общий счётчик оставляем, а тяжёлую структуру Track с обложками освобождаем.
                heard.track = None;
            }
            !heard.days.is_empty() || heard.total > 0
        });
    }

    pub fn forget(&mut self, service: &str) {
        self.0.retain(|id, _| id.service != service);
    }

    /// Самые прослушиваемые треки сервиса: сначала те, что звучали чаще, из равных — свежие.
    pub fn top(&self, service: &str, count: usize, blocked: &Blocklist) -> Vec<Track> {
        let mut found: Vec<(u32, u32, &Track)> = self
            .0
            .values()
            .filter_map(|h| {
                let track = h.track.as_ref()?;
                (track.id.service == service && !blocked.is_track_blocked(track)).then_some((
                    h.days.values().sum(),
                    h.days.keys().next_back().copied().unwrap_or(0),
                    track,
                ))
            })
            .filter(|(plays, ..)| *plays >= MIN_PLAYS)
            .collect();
        found.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)).then_with(|| a.2.title.cmp(&b.2.title)));
        found.into_iter().take(count).map(|(.., t)| t.clone()).collect()
    }
}

/// Сколько на самом деле звучал текущий трек: перемотка сюда не попадает.
#[derive(Default)]
pub struct Meter {
    uid: Option<u64>,
    heard: Duration,
    counted: bool,
    since: Option<Instant>,
}

impl Meter {
    /// Вызывать на каждое новое состояние. `true` — трек пора засчитать.
    ///
    /// `sounding` говорит о времени до следующего вызова, а засчитывается прошедшее.
    pub fn tick(&mut self, now: Instant, uid: Option<u64>, sounding: bool, duration_ms: Option<u64>) -> bool {
        // Длина прежнего трека уже неизвестна, поэтому он засчитан раньше или не засчитан вовсе.
        if uid != self.uid {
            *self = Self { uid, since: sounding.then_some(now), ..Self::default() };
            return false;
        }
        if let Some(since) = self.since.take() {
            self.heard += now.saturating_duration_since(since);
        }
        self.since = sounding.then_some(now);
        let duration = duration_ms.filter(|&d| d > 0).map(Duration::from_millis);
        let due = !self.counted && uid.is_some() && self.heard > duration.map_or(ENOUGH, |d| (d / 2).min(ENOUGH));
        self.counted |= due;
        // Повтор одного трека: следующий круг считается заново.
        if let Some(duration) = duration.filter(|d| self.heard >= *d) {
            self.heard -= duration;
            self.counted = false;
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::Kind;

    fn track(raw: &str) -> Track {
        Track {
            id: MediaId::new("ytmusic", Kind::Track, raw),
            title: raw.into(),
            artists: Vec::new(),
            album: None,
            album_id: None,
            duration_ms: Some(200_000),
            added_at: None,
            plays: None,
            artwork: Default::default(),
            url: None,
        }
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn day_follows_the_local_clock() {
        let moscow = chrono::FixedOffset::east_opt(3 * 3600).unwrap();
        let at = |day, hour| day_of(&moscow.with_ymd_and_hms(2027, 1, day, hour, 30, 0).unwrap());
        // Половина первого ночи: по Гринвичу ещё вчера, а у слушателя уже новый день.
        assert_eq!(at(1, 0), 20_819);
        assert_eq!(at(1, 23), 20_819);
        assert_eq!(at(2, 0), 20_820);
    }

    #[test]
    fn half_of_the_track_counts_once() {
        let (mut m, t) = (Meter::default(), Instant::now());
        assert!(!m.tick(t, Some(1), true, Some(200_000)));
        assert!(!m.tick(t + secs(99), Some(1), true, Some(200_000)));
        assert!(m.tick(t + secs(101), Some(1), true, Some(200_000)));
        assert!(!m.tick(t + secs(150), Some(1), true, Some(200_000)));
        // Второй круг при повторе.
        assert!(!m.tick(t + secs(201), Some(1), true, Some(200_000)));
        assert!(m.tick(t + secs(302), Some(1), true, Some(200_000)));
    }

    #[test]
    fn pauses_and_skips_do_not_count() {
        let (mut m, t) = (Meter::default(), Instant::now());
        m.tick(t, Some(1), true, Some(200_000));
        assert!(!m.tick(t + secs(50), Some(1), false, Some(200_000)));
        assert!(!m.tick(t + secs(500), Some(1), true, Some(200_000)));
        assert!(!m.tick(t + secs(540), Some(1), true, Some(200_000)));
        assert!(!m.tick(t + secs(541), Some(2), true, Some(200_000)));
        assert!(!m.tick(t + secs(600), Some(2), true, Some(200_000)));
    }

    #[test]
    fn long_track_counts_after_four_minutes() {
        let (mut m, t) = (Meter::default(), Instant::now());
        m.tick(t, Some(1), true, Some(3_600_000));
        assert!(!m.tick(t + secs(239), Some(1), true, Some(3_600_000)));
        assert!(m.tick(t + secs(241), Some(1), true, Some(3_600_000)));
    }

    #[test]
    fn top_needs_three_plays_and_forgets_old_ones() {
        let mut l = Listens::default();
        for _ in 0..5 {
            l.add(&track("old"), 100);
        }
        for _ in 0..3 {
            l.add(&track("a"), 150);
        }
        for _ in 0..4 {
            l.add(&track("b"), 150);
        }
        l.add(&track("rare"), 150);
        let names = |l: &Listens, n| l.top("ytmusic", n, &Blocklist::default()).into_iter().map(|t| t.title).collect::<Vec<_>>();
        assert_eq!(names(&l, 50), ["old", "b", "a"]);
        assert_eq!(names(&l, 1), ["old"]);
        assert_eq!(l.count(&track("old").id), 5);
        l.prune(200);
        assert_eq!(names(&l, 50), ["b", "a"]);
        // Общий счётчик сохраняется и после 92-дневной очистки окна автозагрузки.
        assert_eq!(l.count(&track("old").id), 5);
        let copy: Listens = serde_json::from_slice(&serde_json::to_vec(&l).unwrap()).unwrap();
        assert_eq!(names(&copy, 50), ["b", "a"]);
        assert_eq!(copy.count(&track("old").id), 5);
        l.forget("ytmusic");
        assert!(names(&l, 50).is_empty());
        assert_eq!(l.count(&track("old").id), 0);
    }
}
