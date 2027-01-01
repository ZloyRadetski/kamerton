use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Track,
    Album,
    Artist,
    Playlist,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Track => "track",
            Kind::Album => "album",
            Kind::Artist => "artist",
            Kind::Playlist => "playlist",
        }
    }
}

/// Идентификатор вместе с сервисом: `ytmusic:track:abc`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MediaId {
    pub service: String,
    pub kind: Kind,
    /// Идентификатор внутри сервиса, без префикса.
    pub raw: String,
}

impl MediaId {
    pub fn new(service: impl Into<String>, kind: Kind, raw: impl Into<String>) -> Self {
        Self { service: service.into(), kind, raw: raw.into() }
    }
}

impl fmt::Display for MediaId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.service, self.kind.as_str(), self.raw)
    }
}

impl FromStr for MediaId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let mut parts = s.splitn(3, ':');
        let (Some(service), Some(kind), Some(raw)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(format!("плохой идентификатор: {s}"));
        };
        let kind = match kind {
            "track" => Kind::Track,
            "album" => Kind::Album,
            "artist" => Kind::Artist,
            "playlist" => Kind::Playlist,
            _ => return Err(format!("плохой идентификатор: {s}")),
        };
        if service.is_empty() || raw.is_empty() {
            return Err(format!("плохой идентификатор: {s}"));
        }
        Ok(Self::new(service, kind, raw))
    }
}

impl TryFrom<String> for MediaId {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        s.parse()
    }
}

impl From<MediaId> for String {
    fn from(id: MediaId) -> String {
        id.to_string()
    }
}

/// Обложка в нескольких размерах. Берём самую маленькую из подходящих.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artwork(pub Vec<ArtworkSize>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtworkSize {
    pub url: String,
    pub width: u32,
}

impl Artwork {
    /// Самая маленькая обложка не уже `width`, иначе самая большая из имеющихся.
    pub fn best(&self, width: u32) -> Option<&str> {
        self.0
            .iter()
            .filter(|a| a.width >= width)
            .min_by_key(|a| a.width)
            .or_else(|| self.0.iter().max_by_key(|a| a.width))
            .map(|a| a.url.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistRef {
    pub name: String,
    pub id: Option<MediaId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    pub id: MediaId,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    pub album: Option<String>,
    /// Страница альбома. В старых сохранённых очередях её нет.
    #[serde(default)]
    pub album_id: Option<MediaId>,
    pub duration_ms: Option<u64>,
    /// Когда трек добавлен в плейлист или любимые (Unix-время в секундах).
    #[serde(default)]
    pub added_at: Option<i64>,
    /// Количество прослушиваний в сервисе, если он его отдаёт (например, «56 млн»).
    #[serde(default)]
    pub plays: Option<String>,
    pub artwork: Artwork,
    /// Ссылка на оригинал в сервисе.
    pub url: Option<String>,
}

impl Track {
    pub fn artist_line(&self) -> String {
        self.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")
    }
}

/// Карточка альбома, исполнителя или плейлиста. Вид берём из `id.kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    pub id: MediaId,
    pub title: String,
    pub subtitle: String,
    pub track_count: Option<u32>,
    pub artwork: Artwork,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shelf {
    pub title: String,
    pub items: Vec<Collection>,
    pub tracks: Vec<Track>,
}

impl Shelf {
    pub fn collections(title: impl Into<String>, items: Vec<Collection>) -> Self {
        Self { title: title.into(), items, tracks: Vec::new() }
    }

    pub fn tracks(title: impl Into<String>, tracks: Vec<Track>) -> Self {
        Self { title: title.into(), items: Vec::new(), tracks }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.tracks.is_empty()
    }
}

/// Фильтр на главной (настроение, обзор, период).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeChip {
    pub title: String,
    pub token: String,
}

/// Главная с рекомендациями: фильтры, полки и токен следующей порции.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeFeed {
    pub chips: Vec<HomeChip>,
    pub shelves: Vec<Shelf>,
    pub next: Option<String>,
}

/// Страница альбома, плейлиста или исполнителя.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionPage {
    pub info: Collection,
    pub tracks: Vec<Track>,
    /// Метка следующей порции треков, если она есть.
    pub next: Option<String>,
    pub shelves: Vec<Shelf>,
    /// Свой плейлист: из него можно убирать треки.
    #[serde(default)]
    pub editable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub tracks: Vec<Track>,
    pub collections: Vec<Collection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricWord {
    /// Начало слова в миллисекундах от начала трека.
    pub at_ms: u64,
    /// Конец слова в миллисекундах.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<u64>,
    pub text: String,
    /// Склеивать со следующим словом без пробела (например, для иероглифов).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub join_next: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricLine {
    /// `None`, если у текста нет времени.
    pub at_ms: Option<u64>,
    pub text: String,
    /// Пословные тайминги (если источник отдал расширенный LRC или RichSync).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<LyricWord>,
}

impl LyricLine {
    pub fn plain(text: impl Into<String>) -> Self {
        Self { at_ms: None, text: text.into(), words: Vec::new() }
    }

    pub fn timed(at_ms: u64, text: impl Into<String>) -> Self {
        Self { at_ms: Some(at_ms), text: text.into(), words: Vec::new() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    /// Откуда текст, показываем рядом с ним.
    pub source: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_round_trip() {
        let id: MediaId = "ytmusic:track:a:b".parse().unwrap();
        assert_eq!(id.raw, "a:b");
        assert_eq!(id.to_string(), "ytmusic:track:a:b");
        assert!("track:x".parse::<MediaId>().is_err());
        assert!("x:song:1".parse::<MediaId>().is_err());
    }

    #[test]
    fn artwork_size() {
        let a = Artwork([60, 300, 640].map(|w| ArtworkSize { url: w.to_string(), width: w }).to_vec());
        assert_eq!(a.best(100), Some("300"));
        assert_eq!(a.best(9000), Some("640"));
        assert_eq!(Artwork::default().best(1), None);
    }
}
