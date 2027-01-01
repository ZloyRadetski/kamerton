//! Вкладка «Статистика»: отчёт о прослушиваниях превращается в тексты, обложки и строки страницы.

use super::{
    Controller, bare_card,
    build::ready,
    listens::{self, Bucket, Group, Period, Report},
    model::*,
};
use crate::{
    text,
    ui::{RowKind, Turn},
};
use kamerton_core::Artwork;
use std::cmp::Ordering;

/// Периоды в том порядке, в каком стоят переключатели.
const PERIODS: [Period; 3] = [Period::Week, Period::Month, Period::Quarter];
/// Сколько треков топа видно на странице. Играют все, что есть в отчёте.
const SHOWN_TRACKS: usize = 5;

impl Controller {
    pub(super) fn set_stats_period(&mut self, index: i32) {
        let Some(&period) = usize::try_from(index).ok().and_then(|i| PERIODS.get(i)) else { return };
        match index.cmp(&self.stats_period_index()) {
            Ordering::Less => self.turn(Turn::InnerLeft),
            Ordering::Greater => self.turn(Turn::InnerRight),
            Ordering::Equal => return,
        }
        self.stats_period = period;
        self.top_mut().scroll = 0.0;
        self.show_from_top();
    }

    fn stats_period_index(&self) -> i32 {
        PERIODS.iter().position(|&p| p == self.stats_period).unwrap_or_default() as i32
    }

    /// Название очереди, запущенной из топа.
    pub(super) fn stats_queue_title(&self) -> String {
        self.catalog.get(match self.stats_period {
            Period::Week => "stats-queue-week",
            Period::Month => "stats-queue-month",
            Period::Quarter => "stats-queue-quarter",
        })
    }

    /// Строки страницы и всё, что на них написано. Весь топ запоминается в `self.visible`,
    /// поэтому запуск и меню трека работают как на других страницах.
    pub(super) fn stats_page(&mut self) -> (PageModel, StatsModel) {
        self.visible.clear();
        let period = self.stats_period;
        let service = self.active.as_deref().unwrap_or_default();
        let Some(report) = self.listens.report(service, period, listens::today(), &self.prefs.blocklist) else {
            return (ready(vec![RowSpec::new(RowKind::StatsEmpty)]), StatsModel::default());
        };
        let mut stats = self.stats_model(period, &report);
        self.visible.extend(report.tracks.iter().map(|p| p.track.clone()));

        let mut rows = vec![RowSpec::new(RowKind::StatsHead)];
        if report.total.plays == 0 {
            rows.push(RowSpec::message("", &self.catalog.get("stats-nothing")));
            return (ready(rows), stats);
        }
        rows.extend([RowKind::StatsFacts, RowKind::StatsChart, RowKind::StatsTops].map(RowSpec::new));

        let top = report.artists.first().map_or(0, |a| a.plays);
        for artist in &report.artists {
            // Фотографии исполнителя в истории нет: в кружке обложка его самого слушаемого трека.
            let index =
                artist.id.map_or(-1, |id| self.cards.key_or_keep(&bare_card(id.clone(), artist.name.to_owned(), Artwork::default())));
            stats.artists.push(RankSpec {
                index,
                title: artist.name.to_owned(),
                count: artist.plays.to_string(),
                cover: self.cover(&artist.favourite.artwork),
                share: artist.plays as f32 / top as f32,
                ..RankSpec::default()
            });
        }

        if !report.albums.is_empty() {
            rows.push(RowSpec::section(&self.catalog.get("stats-albums")));
            let mut cards = Vec::with_capacity(report.albums.len());
            for album in &report.albums {
                if let Some((spec, card)) = self.album_card(album) {
                    cards.push(CardSpec { key: self.cards.key_or_keep(&card), ..spec });
                }
            }
            rows.push(RowSpec { cards, ..RowSpec::new(RowKind::CardCarousel) });
        }
        rows.push(RowSpec::new(RowKind::StatsNote));
        (ready(rows), stats)
    }

    /// Карточка альбома без номера и коллекция, которую он откроет. `None` — открыть нечего.
    fn album_card(&self, album: &Group) -> Option<(CardSpec, kamerton_core::Collection)> {
        let id = album.id?;
        let card = bare_card(id.clone(), album.name.to_owned(), album.favourite.artwork.clone());
        let spec = CardSpec {
            title: card.title.clone(),
            info: self.catalog.count("count-plays", album.plays.into()),
            cover: self.cover(&card.artwork),
            pinned: self.is_pinned(id),
            ..CardSpec::default()
        };
        Some((spec, card))
    }

    /// Всё, кроме исполнителей и альбомов: тем нужны номера карточек, а выдача номера меняет контроллер.
    fn stats_model(&self, period: Period, report: &Report) -> StatsModel {
        let minutes = (report.total.millis + 30_000) / 60_000;
        let weekly = period.bucket() > 1;
        let tracks = report
            .tracks
            .iter()
            .take(SHOWN_TRACKS)
            .enumerate()
            .map(|(index, played)| RankSpec {
                index: index as i32,
                title: played.track.title.clone(),
                info: played.track.artist_line(),
                count: played.plays.to_string(),
                unit: self.catalog.count("stats-times", played.plays.into()),
                cover: self.cover(&played.track.artwork),
                share: 0.0,
            })
            .collect();
        let fact = |n: u64, key: &str, suffix: String| FactSpec { value: n.to_string(), suffix, label: self.catalog.count(key, n) };
        let of_days = self.catalog.count("stats-of", period.days().into());
        let mut model = StatsModel {
            period: self.stats_period_index(),
            hours: (minutes / 60) as i32,
            minutes: (minutes % 60) as i32,
            range: self.catalog.fmt("stats-listened", &[("range", &text::day_range(&self.catalog, report.from, report.to))]),
            compare: self.comparison(period, report),
            can_play: !report.tracks.is_empty(),
            facts: vec![
                fact(report.total.plays.into(), "stats-fact-plays", String::new()),
                fact(report.unique_tracks as u64, "stats-fact-tracks", String::new()),
                fact(report.artist_count as u64, "stats-fact-artists", String::new()),
                fact(report.active_days.into(), "stats-fact-days", of_days),
            ],
            chart_title: self.catalog.get(if weekly { "stats-chart-weeks" } else { "stats-chart-days" }),
            streak: self.catalog.count("stats-streak", report.streak.into()),
            tracks,
            ..StatsModel::default()
        };
        self.chart(&mut model, period, &report.buckets);
        model
    }

    /// Насколько больше или меньше слушали по сравнению с таким же отрезком перед этим.
    fn comparison(&self, period: Period, report: &Report) -> String {
        let span = match period {
            Period::Week => "week",
            Period::Month => "month",
            Period::Quarter => return self.catalog.get("stats-all-history"),
        };
        let Some(previous) = report.previous.filter(|_| report.total.plays > 0) else { return String::new() };
        let change = ((report.total.millis as f64 / previous as f64 - 1.0) * 100.0).round() as i64;
        let direction = match change.cmp(&0) {
            Ordering::Less => "less",
            Ordering::Equal => "same",
            Ordering::Greater => "more",
        };
        self.catalog.fmt(&format!("stats-{direction}-{span}"), &[("percent", &change.unsigned_abs().to_string())])
    }

    /// Столбики, подписи под ними, шкала и самый громкий отрезок.
    fn chart(&self, model: &mut StatsModel, period: Period, buckets: &[Bucket]) {
        let weekly = period.bucket() > 1;
        let peak = buckets.iter().map(|b| b.tally.plays).max().unwrap_or(0);
        // Верх шкалы — круглое число, половина которого тоже целая.
        let step = if weekly { 50 } else { 10 };
        let top = peak.next_multiple_of(step).max(step);
        (model.scale_top, model.scale_half) = (top.to_string(), (top / 2).to_string());
        model.loudest = buckets.iter().position(|b| peak > 0 && b.tally.plays == peak).map_or(-1, |i| i as i32);

        model.bars = buckets
            .iter()
            .enumerate()
            .map(|(i, bucket)| {
                let date = text::day_month(&self.catalog, bucket.from);
                let (name, tick) = match period {
                    Period::Week => {
                        let weekday = text::weekday(&self.catalog, bucket.from);
                        (format!("{weekday}, {date}"), weekday.to_owned())
                    }
                    // Даты под каждым столбиком не поместятся: подписываем неделями, считая от сегодня.
                    Period::Month => {
                        let weekday = text::weekday(&self.catalog, bucket.from);
                        let tick = if (buckets.len() - 1 - i).is_multiple_of(7) { date.clone() } else { String::new() };
                        (format!("{weekday}, {date}"), tick)
                    }
                    Period::Quarter => {
                        let tick = if i.is_multiple_of(3) { date } else { String::new() };
                        (text::day_range(&self.catalog, bucket.from, bucket.to), tick)
                    }
                };
                BarSpec {
                    share: bucket.tally.plays as f32 / top as f32,
                    tick,
                    name,
                    value: self.catalog.count("count-plays", bucket.tally.plays.into()),
                }
            })
            .collect();

        if let Some(bar) = usize::try_from(model.loudest).ok().and_then(|i| model.bars.get(i)) {
            let key = if weekly { "stats-loudest-week" } else { "stats-loudest-day" };
            model.loudest_title = self.catalog.fmt(key, &[("when", &bar.name)]);
        }
    }
}
