//! Порядок и поиск внутри списка треков и коллекций. Меняется только вид: сам плейлист в сервисе не трогаем.

use crate::{Collection, Track};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    /// Как в сервисе.
    #[default]
    Listed,
    Title,
    Artist,
    Album,
    Added,
    Duration,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sort {
    pub key: SortKey,
    pub reversed: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionSortKey {
    /// Как в сервисе (обычно недавно добавленные).
    #[default]
    Listed,
    Title,
    Subtitle,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionSort {
    pub key: CollectionSortKey,
    pub reversed: bool,
}

/// Без регистра и разницы между Е и Ё. Один проход без лишних аллокаций.
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == 'ё' || c == 'Ё' {
            out.push('е');
        } else if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else {
            for lc in c.to_lowercase() {
                out.push(if lc == 'ё' { 'е' } else { lc });
            }
        }
    }
    out
}

fn sort_by_opt<T: Ord>(order: &mut [usize], keys: &[Option<T>], descending: bool) {
    order.sort_by(|&a, &b| match (&keys[a], &keys[b]) {
        (Some(a), Some(b)) if descending => b.cmp(a),
        (Some(a), Some(b)) => a.cmp(b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });
}

impl Sort {
    /// Номера треков в нужном порядке. Равные остаются в порядке списка, пустые значения всегда в конце.
    pub fn order(self, tracks: &[Track]) -> Vec<usize> {
        let mut order: Vec<usize> = (0..tracks.len()).collect();
        let text = |f: fn(&Track) -> String| tracks.iter().map(|t| Some(fold(&f(t))).filter(|s| !s.is_empty())).collect::<Vec<_>>();
        match self.key {
            SortKey::Listed if self.reversed => order.reverse(),
            SortKey::Listed => {}
            SortKey::Title => sort_by_opt(&mut order, &text(|t| t.title.clone()), self.reversed),
            SortKey::Artist => sort_by_opt(&mut order, &text(Track::artist_line), self.reversed),
            SortKey::Album => sort_by_opt(&mut order, &text(|t| t.album.clone().unwrap_or_default()), self.reversed),
            // По умолчанию новые сверху; повторный выбор — старые сверху.
            SortKey::Added => sort_by_opt(&mut order, &tracks.iter().map(|t| t.added_at).collect::<Vec<_>>(), !self.reversed),
            SortKey::Duration => sort_by_opt(&mut order, &tracks.iter().map(|t| t.duration_ms).collect::<Vec<_>>(), self.reversed),
        }
        order
    }
}

impl CollectionSort {
    pub fn order(self, items: &[Collection]) -> Vec<usize> {
        let mut order: Vec<usize> = (0..items.len()).collect();
        let text = |f: fn(&Collection) -> &str| items.iter().map(|c| Some(fold(f(c))).filter(|s| !s.is_empty())).collect::<Vec<_>>();
        match self.key {
            CollectionSortKey::Listed if self.reversed => order.reverse(),
            CollectionSortKey::Listed => {}
            CollectionSortKey::Title => sort_by_opt(&mut order, &text(|c| &c.title), self.reversed),
            CollectionSortKey::Subtitle => sort_by_opt(&mut order, &text(|c| &c.subtitle), self.reversed),
        }
        order
    }
}

/// Каждое слово запроса есть в названии, исполнителе или альбоме. `query` уже после `fold`.
pub fn matches(track: &Track, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let title = fold(&track.title);
    let album = track.album.as_deref().map(fold);
    let mut artists: Option<Vec<String>> = None;
    query.split_whitespace().all(|word| {
        if title.contains(word) || album.as_deref().is_some_and(|a| a.contains(word)) {
            return true;
        }
        let list = artists.get_or_insert_with(|| track.artists.iter().map(|a| fold(&a.name)).collect());
        list.iter().any(|a| a.contains(word))
    })
}

/// Каждое слово запроса есть в названии или подписи карточки. `query` уже после `fold`.
pub fn matches_collection(item: &Collection, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let title = fold(&item.title);
    let subtitle = fold(&item.subtitle);
    query.split_whitespace().all(|word| title.contains(word) || subtitle.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ArtistRef, Artwork, Kind, MediaId, queue::tests::track};

    fn list(items: &[(&str, &str, Option<&str>, Option<i64>, Option<u64>)]) -> Vec<Track> {
        let make = |(i, &(title, artist, album, added_at, duration_ms)): (usize, &(&str, &str, Option<&str>, Option<i64>, Option<u64>))| Track {
            title: title.into(),
            artists: vec![ArtistRef { name: artist.into(), id: None }],
            album: album.map(str::to_owned),
            added_at,
            duration_ms,
            ..track("a", i)
        };
        items.iter().enumerate().map(make).collect()
    }

    #[test]
    fn sorts_and_keeps_equal_in_place() {
        let tracks = list(&[
            ("ёж", "Б", Some("Зима"), Some(100), Some(3)),
            ("Ель", "а", None, None, None),
            ("ель", "", Some("Апрель"), Some(300), Some(1)),
            ("Дом", "В", Some("весна"), Some(200), Some(2)),
        ]);
        let order = |key, reversed| Sort { key, reversed }.order(&tracks);
        assert_eq!(order(SortKey::Listed, false), [0, 1, 2, 3]);
        assert_eq!(order(SortKey::Listed, true), [3, 2, 1, 0]);
        assert_eq!(order(SortKey::Title, false), [3, 0, 1, 2]);
        assert_eq!(order(SortKey::Title, true), [1, 2, 0, 3]);
        assert_eq!(order(SortKey::Artist, false), [1, 0, 3, 2]);
        assert_eq!(order(SortKey::Album, false), [2, 3, 0, 1]);
        assert_eq!(order(SortKey::Album, true), [0, 3, 2, 1]);
        // Новые сверху, пустая дата всегда в конце.
        assert_eq!(order(SortKey::Added, false), [2, 3, 0, 1]);
        assert_eq!(order(SortKey::Added, true), [0, 3, 2, 1]);
        assert_eq!(order(SortKey::Duration, false), [2, 3, 0, 1]);
        assert_eq!(order(SortKey::Duration, true), [0, 3, 2, 1]);
    }

    #[test]
    fn sorts_five_thousand_tracks() {
        let tracks: Vec<Track> = (0..5000)
            .map(|i| Track {
                title: format!("Трек {:04}", (i * 7919) % 5000),
                added_at: (i % 10 != 0).then_some(1_700_000_000 + i as i64),
                ..track("a", i)
            })
            .collect();
        let by_title = Sort { key: SortKey::Title, reversed: false }.order(&tracks);
        assert_eq!(by_title.len(), 5000);
        let by_added = Sort { key: SortKey::Added, reversed: false }.order(&tracks);
        assert_eq!(tracks[by_added[0]].added_at, Some(1_700_004_999));
        assert_eq!(tracks[*by_added.last().unwrap()].added_at, None);
    }

    #[test]
    fn sorts_and_finds_collections() {
        let card = |i: usize, title: &str, subtitle: &str| Collection {
            id: MediaId::new("a", Kind::Album, i.to_string()),
            title: title.into(),
            subtitle: subtitle.into(),
            track_count: None,
            artwork: Artwork::default(),
            url: None,
        };
        let items = vec![card(0, "Ёлка", "Б"), card(1, "Астра", ""), card(2, "Ель", "А")];
        assert_eq!(CollectionSort { key: CollectionSortKey::Title, reversed: false }.order(&items), [1, 0, 2]);
        assert_eq!(CollectionSort { key: CollectionSortKey::Subtitle, reversed: false }.order(&items), [2, 0, 1]);
        assert!(matches_collection(&items[0], &fold("елка")));
        assert!(!matches_collection(&items[1], &fold("елка")));
    }

    #[test]
    fn finds_by_any_words() {
        let tracks = list(&[("Чёрный кот", "Группа", Some("Ночь"), None, None)]);
        assert!(matches(&tracks[0], &fold("ЧЕРНЫЙ груп")));
        assert!(matches(&tracks[0], &fold("ночь")));
        assert!(matches(&tracks[0], ""));
        assert!(!matches(&tracks[0], "черный пёс"));
    }
}
