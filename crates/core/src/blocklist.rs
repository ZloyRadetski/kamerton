//! Чёрный список треков и исполнителей + правила фильтрации радио и автопродолжения.

use crate::{Kind, MediaId, Shelf, Track};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedEntry {
    pub id: MediaId,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Blocklist {
    pub tracks: Vec<BlockedEntry>,
    pub artists: Vec<BlockedEntry>,
    /// Блокировать исполнителя и когда он участвует на чужом треке.
    pub block_featured: bool,
}

impl Default for Blocklist {
    fn default() -> Self {
        Self { tracks: Vec::new(), artists: Vec::new(), block_featured: true }
    }
}

impl Blocklist {
    pub fn is_track_id_blocked(&self, id: &MediaId) -> bool {
        self.tracks.iter().any(|e| &e.id == id)
    }

    pub fn is_artist_blocked(&self, id: &MediaId) -> bool {
        self.artists.iter().any(|e| &e.id == id)
    }

    pub fn is_track_blocked(&self, track: &Track) -> bool {
        if self.is_track_id_blocked(&track.id) {
            return true;
        }
        if self.block_featured {
            track.artists.iter().any(|a| a.id.as_ref().is_some_and(|id| self.is_artist_blocked(id)))
        } else {
            track.artists.first().and_then(|a| a.id.as_ref()).is_some_and(|id| self.is_artist_blocked(id))
        }
    }

    pub fn block_track(&mut self, track: &Track) -> bool {
        if self.is_track_id_blocked(&track.id) {
            return false;
        }
        let name = if track.artists.is_empty() {
            track.title.clone()
        } else {
            format!("{} — {}", track.title, track.artist_line())
        };
        self.tracks.insert(0, BlockedEntry { id: track.id.clone(), name });
        true
    }

    pub fn unblock_track(&mut self, id: &MediaId) -> bool {
        let before = self.tracks.len();
        self.tracks.retain(|e| &e.id != id);
        self.tracks.len() != before
    }

    pub fn block_artist(&mut self, id: MediaId, name: String) -> bool {
        if self.is_artist_blocked(&id) {
            return false;
        }
        self.artists.insert(0, BlockedEntry { id, name });
        true
    }

    pub fn unblock_artist(&mut self, id: &MediaId) -> bool {
        let before = self.artists.len();
        self.artists.retain(|e| &e.id != id);
        self.artists.len() != before
    }

    pub fn tracks_for<'a>(&'a self, service: &'a str) -> impl Iterator<Item = &'a BlockedEntry> {
        self.tracks.iter().filter(move |e| e.id.service == service)
    }

    pub fn artists_for<'a>(&'a self, service: &'a str) -> impl Iterator<Item = &'a BlockedEntry> {
        self.artists.iter().filter(move |e| e.id.service == service)
    }
}

/// Отфильтровать кандидатов для радио / автопродолжения:
/// - убрать заблокированные треки и исполнителей;
/// - убрать повторы из `recent` (последние 50 треков) и дубликаты внутри самой пачки;
/// - не ставить больше двух треков подряд одного основного исполнителя.
pub fn filter_autoplay(candidates: Vec<Track>, blocklist: &Blocklist, recent: &[MediaId]) -> Vec<Track> {
    let mut seen: HashSet<MediaId> = recent.iter().cloned().collect();
    let mut out: Vec<Track> = Vec::with_capacity(candidates.len());
    let mut last_artist: Option<String> = None;
    let mut streak = 0usize;

    for track in candidates {
        if blocklist.is_track_blocked(&track) || !seen.insert(track.id.clone()) {
            continue;
        }
        let primary = track.artists.first().map(|a| a.name.to_lowercase());
        if primary.is_some() && primary == last_artist {
            if streak >= 2 {
                continue;
            }
            streak += 1;
        } else {
            last_artist = primary;
            streak = 1;
        }
        out.push(track);
    }
    out
}

/// Убрать заблокированные треки и исполнителей с полок главной и «Похожего».
pub fn filter_shelves(shelves: Vec<Shelf>, blocklist: &Blocklist) -> Vec<Shelf> {
    shelves
        .into_iter()
        .filter_map(|mut shelf| {
            shelf.tracks.retain(|t| !blocklist.is_track_blocked(t));
            shelf.items.retain(|c| !(c.id.kind == Kind::Artist && blocklist.is_artist_blocked(&c.id)));
            (!shelf.is_empty()).then_some(shelf)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ArtistRef, Kind, queue::tests::track};

    fn make(n: usize, artists: &[(&str, &str)]) -> Track {
        Track {
            artists: artists
                .iter()
                .map(|(id, name)| ArtistRef { name: (*name).into(), id: Some(MediaId::new("s", Kind::Artist, *id)) })
                .collect(),
            ..track("s", n)
        }
    }

    #[test]
    fn blocks_tracks_and_featured_artists() {
        let mut bl = Blocklist::default();
        let t1 = make(1, &[("a1", "Alpha")]);
        let t2 = make(2, &[("a2", "Beta"), ("a1", "Alpha")]);
        assert!(bl.block_track(&t1));
        assert!(bl.is_track_blocked(&t1));
        assert!(!bl.is_track_blocked(&t2));

        assert!(bl.unblock_track(&t1.id));
        assert!(!bl.is_track_blocked(&t1));

        assert!(bl.block_artist(MediaId::new("s", Kind::Artist, "a1"), "Alpha".into()));
        assert!(bl.is_track_blocked(&t1));
        assert!(bl.is_track_blocked(&t2), "участник чужого трека тоже заблокирован");

        bl.block_featured = false;
        assert!(bl.is_track_blocked(&t1));
        assert!(!bl.is_track_blocked(&t2), "при выключенном флаге фит не блокируется");
    }

    #[test]
    fn autoplay_skips_blocked_recent_and_three_in_a_row() {
        let mut bl = Blocklist::default();
        bl.block_artist(MediaId::new("s", Kind::Artist, "bad"), "Bad".into());

        let t1 = make(1, &[("a1", "One")]);
        let t2 = make(2, &[("a1", "One")]);
        let t3 = make(3, &[("a1", "One")]); // третий подряд — пропускаем
        let t4 = make(4, &[("bad", "Bad")]); // заблокирован
        let t5 = make(5, &[("a2", "Two")]);
        let t6 = make(6, &[("a2", "Two")]); // в recent

        let recent = vec![t6.id.clone()];
        let out = filter_autoplay(vec![t1.clone(), t2.clone(), t3, t4, t5.clone(), t6], &bl, &recent);
        let ids: Vec<_> = out.iter().map(|t| t.id.raw.as_str()).collect();
        assert_eq!(ids, ["1", "2", "5"]);
    }

    #[test]
    fn shelves_drop_blocked_tracks_and_artists() {
        let mut bl = Blocklist::default();
        let bad_artist = MediaId::new("s", Kind::Artist, "bad");
        bl.block_artist(bad_artist.clone(), "Bad".into());
        let good_artist = MediaId::new("s", Kind::Artist, "ok");

        let card = |id: MediaId, title: &str| crate::Collection {
            id,
            title: title.into(),
            subtitle: String::new(),
            track_count: None,
            artwork: crate::Artwork::default(),
            url: None,
        };
        let shelves = vec![
            Shelf::tracks("Mix", vec![make(1, &[("bad", "Bad")]), make(2, &[("ok", "Ok")])]),
            Shelf::collections("Artists", vec![card(bad_artist, "Bad"), card(good_artist, "Ok")]),
            Shelf::tracks("AllBlocked", vec![make(3, &[("bad", "Bad")])]),
        ];
        let filtered = filter_shelves(shelves, &bl);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].tracks.len(), 1);
        assert_eq!(filtered[0].tracks[0].id.raw, "2");
        assert_eq!(filtered[1].items.len(), 1);
        assert_eq!(filtered[1].items[0].id.raw, "ok");
    }
}
