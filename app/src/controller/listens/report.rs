//! Отчёт о прослушиваниях за период. Только расчёт: без текстов и интерфейса.

use super::{KEEP_DAYS, Listens};
use kamerton_core::{Blocklist, MediaId, Track};
use std::{
    collections::{HashMap, HashSet},
    ops::AddAssign,
};

/// Сколько треков попадает в топ.
const TOP_TRACKS: usize = 50;
/// Сколько исполнителей и альбомов показываем.
const TOP_GROUPS: usize = 5;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Period {
    Week,
    #[default]
    Month,
    Quarter,
}

impl Period {
    /// Дней в периоде, считая сегодняшний.
    pub const fn days(self) -> u32 {
        match self {
            Self::Week => 7,
            Self::Month => 30,
            Self::Quarter => 91,
        }
    }

    /// Дней в одном столбике графика.
    pub const fn bucket(self) -> u32 {
        match self {
            Self::Week | Self::Month => 1,
            Self::Quarter => 7,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    pub plays: u32,
    /// Оценка: прослушивания, умноженные на длину трека.
    pub millis: u64,
}

impl AddAssign for Tally {
    fn add_assign(&mut self, other: Self) {
        self.plays += other.plays;
        self.millis += other.millis;
    }
}

/// Столбик графика: дни с `from` по `to` включительно.
#[derive(Debug)]
pub struct Bucket {
    pub from: u32,
    pub to: u32,
    pub tally: Tally,
}

#[derive(Debug, Clone, Copy)]
pub struct Played<'a> {
    pub track: &'a Track,
    pub plays: u32,
    last: u32,
}

/// Исполнитель или альбом.
#[derive(Debug)]
pub struct Group<'a> {
    pub id: Option<&'a MediaId>,
    pub name: &'a str,
    pub plays: u32,
    /// Самый слушаемый трек группы: у него берут обложку.
    pub favourite: &'a Track,
    last: u32,
}

#[derive(Debug)]
pub struct Report<'a> {
    pub from: u32,
    pub to: u32,
    pub total: Tally,
    /// Время за такой же отрезок перед этим. `None` — сравнивать не с чем.
    pub previous: Option<u64>,
    pub unique_tracks: usize,
    pub artist_count: usize,
    pub active_days: u32,
    /// Самые длинные дни с музыкой подряд.
    pub streak: u32,
    /// От старых к новым.
    pub buckets: Vec<Bucket>,
    /// Любимое: без чёрного списка, от самого слушаемого.
    pub tracks: Vec<Played<'a>>,
    pub artists: Vec<Group<'a>>,
    pub albums: Vec<Group<'a>>,
}

impl Listens {
    /// Отчёт по сервису за период, который кончается сегодня. `None` — по этому сервису ничего не слушали.
    pub fn report(&self, service: &str, period: Period, today: u32, blocked: &Blocklist) -> Option<Report<'_>> {
        let days = period.days();
        let from = today.saturating_sub(days - 1);
        let before = from.saturating_sub(days);
        // Два отрезка должны помещаться в то, что мы храним.
        let comparable = 2 * days <= KEEP_DAYS;

        let mut daily = vec![Tally::default(); days as usize];
        let (mut earlier, mut first) = (0, None::<u32>);
        let mut played = Vec::new();
        let known = self.0.values().filter_map(|h| Some((h.track.as_ref()?, &h.days))).filter(|(t, _)| t.id.service == service);
        for (track, history) in known {
            let length = track.duration_ms.unwrap_or(0);
            let mut sum = Played { track, plays: 0, last: 0 };
            // Записи старше срока хранения могли ещё не удалиться, а из будущего — появиться после перевода часов.
            for (&day, &plays) in history.range(today.saturating_sub(KEEP_DAYS)..=today) {
                first = Some(first.map_or(day, |first| first.min(day)));
                let tally = Tally { plays, millis: u64::from(plays) * length };
                if day >= from {
                    daily[(day - from) as usize] += tally;
                    sum.plays += plays;
                    sum.last = day;
                } else if day >= before {
                    earlier += tally.millis;
                }
            }
            if sum.plays > 0 {
                played.push(sum);
            }
        }
        let first = first?;

        // Порядок полный, иначе равные треки менялись бы местами от раза к разу.
        played.sort_unstable_by(|a, b| {
            (b.plays, b.last)
                .cmp(&(a.plays, a.last))
                .then_with(|| (&a.track.title, &a.track.id.raw).cmp(&(&b.track.title, &b.track.id.raw)))
        });
        let unique_tracks = played.len();
        let artist_count =
            played.iter().flat_map(|p| &p.track.artists).map(|a| identity(a.id.as_ref(), &a.name)).collect::<HashSet<_>>().len();
        played.retain(|p| !blocked.is_track_blocked(p.track));

        let artists = groups(&played, |track| {
            track
                .artists
                .iter()
                .filter(|a| !a.id.as_ref().is_some_and(|id| blocked.is_artist_blocked(id)))
                .map(|a| (a.id.as_ref(), a.name.as_str()))
        });
        // Альбом без ссылки не открыть, поэтому такие не показываем.
        let albums = groups(&played, |track| track.album_id.as_ref().map(Some).zip(track.album.as_deref()).into_iter());
        played.truncate(TOP_TRACKS);

        let mut total = Tally::default();
        daily.iter().for_each(|&day| total += day);
        let buckets = daily
            .chunks(period.bucket() as usize)
            .zip((from..).step_by(period.bucket() as usize))
            .map(|(chunk, from)| {
                let mut tally = Tally::default();
                chunk.iter().for_each(|&day| tally += day);
                Bucket { from, to: from + chunk.len() as u32 - 1, tally }
            })
            .collect();

        Some(Report {
            from,
            to: today,
            total,
            previous: (comparable && first <= before && earlier > 0).then_some(earlier),
            unique_tracks,
            artist_count,
            active_days: daily.iter().filter(|day| day.plays > 0).count() as u32,
            streak: daily.split(|day| day.plays == 0).map(<[Tally]>::len).max().unwrap_or(0) as u32,
            buckets,
            tracks: played,
            artists,
            albums,
        })
    }
}

/// Одного и того же узнаём по ссылке, а без неё по имени.
fn identity<'a>(id: Option<&'a MediaId>, name: &'a str) -> (Option<&'a MediaId>, &'a str) {
    (id, if id.is_some() { "" } else { name })
}

/// Складывает прослушивания по исполнителям или альбомам. Треки должны идти от самых слушаемых:
/// первый встреченный становится обложкой группы.
fn groups<'a, I>(played: &[Played<'a>], members: impl Fn(&'a Track) -> I) -> Vec<Group<'a>>
where
    I: Iterator<Item = (Option<&'a MediaId>, &'a str)>,
{
    let mut found = HashMap::new();
    for item in played {
        let mut counted = Vec::new();
        for (id, name) in members(item.track) {
            let key = identity(id, name);
            if counted.contains(&key) {
                continue;
            }
            counted.push(key);
            let group = found.entry(key).or_insert(Group { id, name, plays: 0, favourite: item.track, last: 0 });
            group.plays += item.plays;
            group.last = group.last.max(item.last);
        }
    }
    let mut groups: Vec<_> = found.into_values().collect();
    groups.sort_unstable_by(|a, b| {
        (b.plays, b.last).cmp(&(a.plays, a.last)).then_with(|| (a.name, &a.favourite.id.raw).cmp(&(b.name, &b.favourite.id.raw)))
    });
    groups.truncate(TOP_GROUPS);
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::{ArtistRef, BlockedEntry, Kind};

    const TODAY: u32 = 20_000;

    fn track(raw: &str) -> Track {
        Track {
            id: MediaId::new("ytmusic", Kind::Track, raw),
            title: raw.into(),
            artists: Vec::new(),
            album: None,
            album_id: None,
            duration_ms: Some(60_000),
            added_at: None,
            plays: None,
            artwork: Default::default(),
            url: None,
        }
    }

    fn artist(name: &str, id: Option<&str>) -> ArtistRef {
        ArtistRef { name: name.into(), id: id.map(|raw| MediaId::new("ytmusic", Kind::Artist, raw)) }
    }

    /// `(трек, сколько дней назад)`, по записи на прослушивание.
    fn listens(plays: &[(&Track, u32)]) -> Listens {
        let mut sorted = plays.to_vec();
        sorted.sort_by_key(|&(_, ago)| std::cmp::Reverse(ago));
        let mut listens = Listens::default();
        for (track, ago) in sorted {
            listens.add(track, TODAY - ago);
        }
        listens
    }

    fn report(listens: &Listens, period: Period) -> Report<'_> {
        listens.report("ytmusic", period, TODAY, &Blocklist::default()).unwrap()
    }

    fn titles<'a>(report: &Report<'a>) -> Vec<&'a str> {
        report.tracks.iter().map(|p| p.track.title.as_str()).collect()
    }

    fn names<'a>(groups: &[Group<'a>]) -> Vec<(&'a str, u32)> {
        groups.iter().map(|g| (g.name, g.plays)).collect()
    }

    #[test]
    fn no_history_of_the_service_means_no_report() {
        let blocked = Blocklist::default();
        assert!(Listens::default().report("ytmusic", Period::Month, TODAY, &blocked).is_none());
        let a = track("a");
        assert!(listens(&[(&a, 0)]).report("spotify", Period::Month, TODAY, &blocked).is_none());
    }

    #[test]
    fn period_ends_today_and_has_exact_borders() {
        let (a, b) = (track("a"), track("b"));
        let listens = listens(&[(&a, 0), (&a, 6), (&b, 7)]);
        let week = report(&listens, Period::Week);
        assert_eq!((week.from, week.to), (TODAY - 6, TODAY));
        assert_eq!(week.total, Tally { plays: 2, millis: 120_000 });
        assert_eq!(week.unique_tracks, 1);
        assert_eq!(report(&listens, Period::Month).total.plays, 3);
    }

    #[test]
    fn comparison_needs_the_whole_previous_period_in_history() {
        let a = track("a");
        // История началась посреди прошлой недели: сравнение было бы нечестным.
        assert_eq!(report(&listens(&[(&a, 0), (&a, 10)]), Period::Week).previous, None);
        assert_eq!(report(&listens(&[(&a, 0), (&a, 10), (&a, 13)]), Period::Week).previous, Some(120_000));
        // История длинная, но в прошлую неделю ничего не слушали.
        assert_eq!(report(&listens(&[(&a, 0), (&a, 30)]), Period::Week).previous, None);
        // Два квартала в трёхмесячную историю не помещаются.
        assert_eq!(report(&listens(&[(&a, 0), (&a, 91), (&a, 92)]), Period::Quarter).previous, None);
    }

    #[test]
    fn chart_has_a_bar_per_day_or_per_week() {
        let a = track("a");
        let listens = listens(&[(&a, 0), (&a, 0), (&a, 6), (&a, 90)]);
        let week = report(&listens, Period::Week);
        assert_eq!(week.buckets.iter().map(|b| b.tally.plays).collect::<Vec<_>>(), [1, 0, 0, 0, 0, 0, 2]);
        assert_eq!(report(&listens, Period::Month).buckets.len(), 30);
        let quarter = report(&listens, Period::Quarter);
        assert_eq!(quarter.buckets.len(), 13);
        assert_eq!((quarter.buckets[0].from, quarter.buckets[0].to, quarter.buckets[0].tally.plays), (TODAY - 90, TODAY - 84, 1));
        assert_eq!((quarter.buckets[12].from, quarter.buckets[12].to, quarter.buckets[12].tally.plays), (TODAY - 6, TODAY, 3));
    }

    #[test]
    fn active_days_and_the_longest_streak() {
        let a = track("a");
        let listens = listens(&[(&a, 0), (&a, 3), (&a, 4), (&a, 4), (&a, 5), (&a, 20)]);
        let month = report(&listens, Period::Month);
        assert_eq!((month.active_days, month.streak), (5, 3));
    }

    #[test]
    fn old_and_future_days_are_ignored() {
        let a = track("a");
        let mut listens = listens(&[(&a, 0)]);
        listens.add(&a, TODAY + 1);
        assert_eq!(listens.report("ytmusic", Period::Quarter, TODAY, &Blocklist::default()).unwrap().total.plays, 1);
        // Всё, что старше срока хранения, забыто, даже если ещё лежит в файле.
        assert!(listens.report("ytmusic", Period::Quarter, TODAY + 200, &Blocklist::default()).is_none());
    }

    #[test]
    fn artists_and_albums_add_up_their_tracks() {
        let album = MediaId::new("ytmusic", Kind::Album, "al");
        let mut a = track("a");
        (a.artists, a.album, a.album_id) =
            (vec![artist("Анна", Some("1")), artist("Борис", None)], Some("Полдень".into()), Some(album.clone()));
        let mut b = track("b");
        (b.artists, b.album, b.album_id) = (vec![artist("Анна", Some("1"))], Some("Полдень".into()), Some(album.clone()));
        // Тот же по имени, но без ссылки на альбом.
        let mut c = track("c");
        (c.artists, c.album) = (vec![artist("Борис", None)], Some("Без ссылки".into()));
        let listens = listens(&[(&a, 0), (&a, 0), (&a, 1), (&b, 0), (&c, 0), (&c, 1)]);
        let month = report(&listens, Period::Month);
        assert_eq!(names(&month.artists), [("Борис", 5), ("Анна", 4)]);
        assert_eq!(month.artist_count, 2);
        assert_eq!(names(&month.albums), [("Полдень", 4)]);
        assert_eq!(month.albums[0].id, Some(&album));
        assert_eq!(month.albums[0].favourite.title, "a");
    }

    #[test]
    fn equal_plays_are_ordered_by_freshness_then_title() {
        let (a, b, c) = (track("a"), track("b"), track("c"));
        let listens = listens(&[(&c, 0), (&b, 1), (&a, 1)]);
        assert_eq!(titles(&report(&listens, Period::Month)), ["c", "a", "b"]);
    }

    #[test]
    fn blocked_music_counts_but_is_not_a_favourite() {
        let (mut a, mut b) = (track("a"), track("b"));
        a.artists = vec![artist("Анна", Some("1"))];
        b.artists = vec![artist("Борис", Some("2"))];
        let listens = listens(&[(&a, 0), (&a, 0), (&b, 0)]);
        let blocked = Blocklist {
            artists: vec![BlockedEntry { id: MediaId::new("ytmusic", Kind::Artist, "1"), name: "Анна".into() }],
            ..Blocklist::default()
        };
        let month = listens.report("ytmusic", Period::Month, TODAY, &blocked).unwrap();
        assert_eq!((month.total.plays, month.unique_tracks, month.artist_count), (3, 2, 2));
        assert_eq!(titles(&month), ["b"]);
        assert_eq!(names(&month.artists), [("Борис", 1)]);
    }

    #[test]
    fn top_is_limited() {
        let tracks: Vec<_> = (0..60)
            .map(|i| {
                let mut t = track(&format!("{i:02}"));
                t.artists = vec![artist(&t.title, None)];
                t
            })
            .collect();
        let listens = listens(&tracks.iter().map(|t| (t, 0)).collect::<Vec<_>>());
        let month = report(&listens, Period::Month);
        assert_eq!((month.tracks.len(), month.artists.len()), (TOP_TRACKS, TOP_GROUPS));
        assert_eq!((month.unique_tracks, month.artist_count), (60, 60));
    }
}
