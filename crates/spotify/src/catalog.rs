//! Каталог и библиотека. Только то, что есть в Web API уровня Personal (бывший Development Mode).

use crate::api::Api;
use kamerton_core::{
    ArtistRef, Artwork, ArtworkSize, Collection, CollectionPage, Error, HomeChip, HomeFeed, Kind, LibraryPage, LibrarySection, MediaId,
    Page, Result, SearchResults, Shelf, Track,
    gate::Group,
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Наибольшие `limit`, которые принимает Spotify.
const SEARCH_LIMIT: &str = "10";
const ARTIST_ALBUMS_LIMIT: &str = "10";
const PAGE_LIMIT: &str = "50";
/// Сколько треков плейлиста просматриваем в поисках повтора: дальше дороже, чем сам повтор.
const LOOK_THROUGH: usize = 1000;

// Все поля необязательные: пропавшее поле не должно ронять страницу.

#[derive(Default, Deserialize)]
#[serde(default)]
struct Paging {
    #[serde(deserialize_with = "null_vec")]
    items: Vec<Value>,
    next: Option<String>,
    total: Option<u32>,
}

fn null_vec<'de, D, T>(d: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

fn null_string<'de, D>(d: D) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

fn null_bool<'de, D>(d: D) -> std::result::Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(d)?.unwrap_or(false))
}

#[derive(Deserialize)]
struct Image {
    url: String,
    #[serde(default)]
    width: Option<u32>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Links {
    spotify: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Artist {
    id: Option<String>,
    #[serde(deserialize_with = "null_string")]
    name: String,
    images: Option<Vec<Image>>,
    external_urls: Option<Links>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Album {
    id: Option<String>,
    #[serde(deserialize_with = "null_string")]
    name: String,
    images: Option<Vec<Image>>,
    #[serde(deserialize_with = "null_vec")]
    artists: Vec<Artist>,
    external_urls: Option<Links>,
    total_tracks: Option<u32>,
    release_date: Option<String>,
    tracks: Option<Paging>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TrackDto {
    id: Option<String>,
    #[serde(deserialize_with = "null_string")]
    name: String,
    #[serde(deserialize_with = "null_vec")]
    artists: Vec<Artist>,
    album: Option<Album>,
    duration_ms: Option<u64>,
    external_urls: Option<Links>,
    #[serde(deserialize_with = "null_bool")]
    is_local: bool,
    is_playable: Option<bool>,
    r#type: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Owner {
    display_name: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Playlist {
    id: Option<String>,
    name: String,
    owner: Option<Owner>,
    images: Option<Vec<Image>>,
    external_urls: Option<Links>,
    items: Option<Paging>,
    /// Старое имя `items`.
    tracks: Option<Paging>,
}

fn parse<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| Error::ServiceChanged("ответ не разобрать".into()))
}

/// Пустые и непонятные элементы пропускаем.
fn each<T: for<'de> Deserialize<'de>>(items: Vec<Value>) -> impl Iterator<Item = T> {
    items.into_iter().filter_map(|v| serde_json::from_value(v).ok())
}

fn artwork(images: Option<Vec<Image>>) -> Artwork {
    // У мозаик плейлистов ширины нет, считаем их крупными.
    Artwork(images.unwrap_or_default().into_iter().map(|i| ArtworkSize { url: i.url, width: i.width.unwrap_or(640) }).collect())
}

/// Идентификаторы Spotify состоят из букв и цифр, остальное в адрес не пускаем.
fn valid(raw: &str) -> bool {
    !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn media(kind: Kind, raw: Option<String>) -> Option<MediaId> {
    raw.filter(|r| valid(r)).map(|r| MediaId::new("spotify", kind, r))
}

/// Ссылка на оригинал обязательна по правилам Spotify.
fn link(links: Option<Links>, id: &MediaId) -> Option<String> {
    let fallback = || {
        let kind = match id.kind {
            Kind::Track => "track",
            Kind::Album => "album",
            Kind::Artist => "artist",
            Kind::Playlist => "playlist",
        };
        format!("https://open.spotify.com/{kind}/{}", id.raw)
    };
    Some(links.and_then(|l| l.spotify).unwrap_or_else(fallback))
}

fn artist_refs(artists: Vec<Artist>) -> Vec<ArtistRef> {
    artists.into_iter().map(|a| ArtistRef { id: media(Kind::Artist, a.id), name: a.name }).collect()
}

/// `album` подставляется, когда треки пришли без него.
fn track(dto: TrackDto, album: Option<(&MediaId, &str, &Artwork)>) -> Option<Track> {
    if dto.is_local || dto.is_playable == Some(false) || dto.r#type.is_some_and(|t| t != "track") {
        return None;
    }
    let id = media(Kind::Track, dto.id)?;
    let (album_id, name, art) = match (dto.album, album) {
        (Some(a), _) => (media(Kind::Album, a.id), Some(a.name), artwork(a.images)),
        (None, Some((id, name, art))) => (Some(id.clone()), Some(name.to_owned()), art.clone()),
        (None, None) => Default::default(),
    };
    Some(Track {
        url: link(dto.external_urls, &id),
        id,
        title: dto.name,
        artists: artist_refs(dto.artists),
        album: name,
        album_id,
        duration_ms: dto.duration_ms,
        added_at: None,
        plays: None,
        artwork: art,
    })
}

fn album_card(a: Album) -> Option<Collection> {
    let id = media(Kind::Album, a.id)?;
    let year = a.release_date.as_deref().and_then(|d| d.get(..4)).unwrap_or_default();
    let names = a.artists.iter().map(|x| x.name.as_str()).collect::<Vec<_>>().join(", ");
    let subtitle = [names.as_str(), year].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    Some(Collection {
        url: link(a.external_urls, &id),
        id,
        title: a.name,
        subtitle,
        track_count: a.total_tracks,
        artwork: artwork(a.images),
    })
}

fn artist_card(a: Artist) -> Option<Collection> {
    let id = media(Kind::Artist, a.id)?;
    Some(Collection {
        url: link(a.external_urls, &id),
        id,
        title: a.name,
        subtitle: "Исполнитель".into(),
        track_count: None,
        artwork: artwork(a.images),
    })
}

fn playlist_card(p: Playlist) -> Option<Collection> {
    let id = media(Kind::Playlist, p.id)?;
    Some(Collection {
        url: link(p.external_urls, &id),
        id,
        title: p.name,
        subtitle: p.owner.and_then(|o| o.display_name).unwrap_or_default(),
        track_count: p.items.or(p.tracks).and_then(|i| i.total),
        artwork: artwork(p.images),
    })
}

/// Разбор даты Spotify вида `2026-03-12T10:20:30Z` в Unix-секунды.
fn parse_iso_date(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Формула Howard Hinnant: дни с 1970-01-01.
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let (hh, mm, ss) = if b.len() >= 19 && (b[10] == b'T' || b[10] == b' ') && b[13] == b':' && b[16] == b':' {
        (s.get(11..13)?.parse::<i64>().ok()?, s.get(14..16)?.parse::<i64>().ok()?, s.get(17..19)?.parse::<i64>().ok()?)
    } else {
        (0, 0, 0)
    };
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Элемент плейлиста: трек лежит в `item`, раньше — в `track`.
fn playlist_track(mut entry: Value) -> Option<Track> {
    let added_at = entry.get("added_at").and_then(Value::as_str).and_then(parse_iso_date);
    let item = match entry.get_mut("item").map(Value::take) {
        Some(v) if !v.is_null() => v,
        _ => entry.get_mut("track")?.take(),
    };
    let mut t = track(serde_json::from_value(item).ok()?, None)?;
    t.added_at = added_at;
    Some(t)
}

/// Элемент сохранённых треков или истории.
fn wrapped_track(mut entry: Value) -> Option<Track> {
    let added_at = entry.get("added_at").and_then(Value::as_str).and_then(parse_iso_date);
    let mut t = track(serde_json::from_value(entry.get_mut("track")?.take()).ok()?, None)?;
    t.added_at = added_at;
    Some(t)
}

fn check(id: &MediaId, kind: Option<Kind>) -> Result<()> {
    if id.service != "spotify" || !valid(&id.raw) || kind.is_some_and(|k| k != id.kind) {
        return Err(Error::Unavailable("это не идентификатор Spotify".into()));
    }
    Ok(())
}

fn uri(id: &MediaId) -> Result<String> {
    check(id, Some(Kind::Track))?;
    Ok(format!("spotify:track:{}", id.raw))
}

/// Метка продолжения плейлиста — просто номер следующего трека. Ссылке из ответа не верим:
/// она может вести на старый адрес `/tracks`, который Spotify отключил.
fn rest_of_playlist(p: &Paging, start: u32) -> Option<String> {
    let linked = p.next.as_deref().and_then(|n| n.split(['?', '&']).find_map(|part| part.strip_prefix("offset=")?.parse::<u32>().ok()));
    let end = start + p.items.len() as u32;
    let more = p.next.is_some() || p.total.is_some_and(|total| end < total);
    let offset = linked.unwrap_or(end);
    (more && offset > start).then(|| offset.to_string())
}

/// Смешать несколько списков по очереди, без повторов и не больше двух треков одного артиста подряд.
fn interleave_tracks(mut buckets: Vec<Vec<Track>>, exclude: &HashSet<MediaId>, limit: usize) -> Vec<Track> {
    let mut seen = exclude.clone();
    let mut out = Vec::new();
    let mut last_artist: Option<String> = None;
    let mut streak = 0usize;
    let mut cursors = vec![0usize; buckets.len()];

    while out.len() < limit {
        let mut progressed = false;
        for (b, bucket) in buckets.iter_mut().enumerate() {
            while cursors[b] < bucket.len() {
                let candidate = &bucket[cursors[b]];
                cursors[b] += 1;
                if seen.contains(&candidate.id) {
                    continue;
                }
                let primary = candidate.artists.first().map(|a| a.name.to_lowercase());
                if primary.is_some() && primary == last_artist && streak >= 2 {
                    continue;
                }
                seen.insert(candidate.id.clone());
                if primary.is_some() && primary == last_artist {
                    streak += 1;
                } else {
                    last_artist = primary;
                    streak = 1;
                }
                out.push(candidate.clone());
                progressed = true;
                break;
            }
            if out.len() >= limit {
                break;
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

/// Найти других исполнителей, участвующих в переданных треках (для открытий и похожих артистов).
fn collaborators_from(tracks: &[Track], exclude: &HashSet<String>, limit: usize) -> Vec<(String, String)> {
    let mut seen = exclude.clone();
    let mut out = Vec::new();
    for t in tracks {
        for a in &t.artists {
            let Some(id) = a.id.as_ref() else { continue };
            if !a.name.is_empty() && seen.insert(id.raw.clone()) {
                out.push((id.raw.clone(), a.name.clone()));
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

/// Метка для полки «с кем записывался»: сами карточки запрашивает `collaborators_shelf`.
pub fn collaborators(owner: Option<&MediaId>, tracks: &[Track]) -> Option<String> {
    let own = owner.map(|id| id.raw.clone()).into_iter().collect();
    let ids: Vec<String> = collaborators_from(tracks, &own, 6).into_iter().map(|(raw, _)| raw).collect();
    (!ids.is_empty()).then(|| ids.join(","))
}

/// Что нужно нижним полкам главной. Лежит в метке продолжения, чтобы не спрашивать верх заново.
#[derive(Serialize, Deserialize)]
struct HomeTail {
    /// По кому искать находки.
    names: Vec<String>,
    /// Чьи новинки показать.
    artists: Vec<String>,
    /// Эти треки уже знакомы.
    known: Vec<String>,
}

/// Наиболее частые имена исполнителей в наборе треков (для радио по плейлисту/альбому).
fn top_artist_names(tracks: &[Track], limit: usize) -> Vec<String> {
    let mut counts: HashMap<String, (usize, String)> = HashMap::new();
    for t in tracks {
        for a in &t.artists {
            if !a.name.is_empty() {
                let entry = counts.entry(a.name.to_lowercase()).or_insert_with(|| (0, a.name.clone()));
                entry.0 += 1;
            }
        }
    }
    let mut list: Vec<(usize, String)> = counts.into_values().collect();
    list.sort_by(|a, b| b.0.cmp(&a.0));
    list.into_iter().take(limit).map(|(_, name)| name).collect()
}

fn is_fatal_home(e: &Error) -> bool {
    matches!(e, Error::AuthRequired | Error::PremiumRequired | Error::RateLimited { .. } | Error::Offline)
}

impl Api {
    async fn tracks_by_artist(&self, name: &str) -> Vec<Track> {
        let name = name.trim();
        if name.is_empty() {
            return Vec::new();
        }
        let q = format!("artist:\"{}\"", name.replace('"', " "));
        let Ok(mut v) = self.get("/search", &[("q", &q), ("type", "track"), ("limit", SEARCH_LIMIT)]).await else {
            return Vec::new();
        };
        let Some(p) = v.get_mut("tracks").map(Value::take).and_then(|v| serde_json::from_value::<Paging>(v).ok()) else {
            return Vec::new();
        };
        each(p.items).filter_map(|t| track(t, None)).collect()
    }

    async fn resolve_tracks(&self, raws: &[String], limit: usize) -> Vec<Track> {
        let mut set = Group::default();
        for raw in raws.iter().filter(|r| valid(r)).take(limit).cloned() {
            let api = self.clone();
            set.spawn(async move {
                api
                    .get(&format!("/tracks/{raw}"), &[])
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value::<TrackDto>(v).ok())
                    .and_then(|dto| track(dto, None))
            });
        }
        set.all().await.into_iter().flatten().collect()
    }

    async fn resolve_artists(&self, raws: &[String], limit: usize) -> Vec<Collection> {
        let mut set = Group::default();
        for raw in raws.iter().filter(|r| valid(r)).take(limit).cloned() {
            let api = self.clone();
            set.spawn(async move {
                api
                    .get(&format!("/artists/{raw}"), &[])
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value::<Artist>(v).ok())
                    .and_then(artist_card)
            });
        }
        set.all().await.into_iter().flatten().collect()
    }

    async fn artist_releases(&self, artist_ids: Vec<String>) -> Vec<Collection> {
        if let Some(cached) = self.cached_releases() {
            return cached;
        }
        let account = self.account();
        let mut set = Group::default();
        for raw in artist_ids.into_iter().filter(|r| valid(r)).take(6) {
            let api = self.clone();
            set.spawn(async move {
                let Ok(v) = api
                    .get(&format!("/artists/{raw}/albums"), &[("include_groups", "album,single"), ("limit", "5")])
                    .await
                else {
                    return Vec::new();
                };
                let Ok(p) = parse::<Paging>(v) else {
                    return Vec::new();
                };
                each::<Album>(p.items)
                    .filter_map(|a| {
                        let date = a.release_date.clone().unwrap_or_default();
                        album_card(a).map(|c| (date, c))
                    })
                    .collect::<Vec<_>>()
            });
        }
        let batches = set.all().await;
        let mut seen = HashSet::new();
        let mut dated = Vec::new();
        for batch in batches {
            for (date, card) in batch {
                if seen.insert(card.id.clone()) {
                    dated.push((date, card));
                }
            }
        }
        dated.sort_by(|a, b| b.0.cmp(&a.0));
        let items: Vec<Collection> = dated.into_iter().take(12).map(|(_, c)| c).collect();
        if !items.is_empty() && account == self.account() {
            self.store_releases(items.clone());
        }
        items
    }

    pub async fn search(&self, query: &str) -> Result<SearchResults> {
        let query: String = query.trim().chars().take(250).collect();
        if query.is_empty() {
            return Ok(SearchResults::default());
        }
        let mut value = self.get("/search", &[("q", &query), ("type", "track,artist,album,playlist"), ("limit", SEARCH_LIMIT)]).await?;
        let mut section = |name: &str| -> Result<Vec<Value>> {
            let v = value.get_mut(name).map(Value::take).unwrap_or_default();
            Ok(if v.is_null() { Vec::new() } else { parse::<Paging>(v)?.items })
        };
        let tracks = each(section("tracks")?).filter_map(|t| track(t, None)).collect();
        let mut collections: Vec<Collection> = each(section("artists")?).filter_map(artist_card).collect();
        collections.extend(each(section("albums")?).filter_map(album_card));
        collections.extend(each(section("playlists")?).filter_map(playlist_card));
        Ok(SearchResults { tracks, collections })
    }

    pub async fn home(&self) -> Result<Vec<Shelf>> {
        Ok(self.home_feed(None, None).await?.shelves)
    }

    /// Главная с персональными рекомендациями из личного Web API:
    /// микс из частых треков и совместных исполнителей, новинки подписок, недавнее и топ.
    pub async fn home_feed(&self, chip: Option<&str>, next: Option<&str>) -> Result<HomeFeed> {
        if let Some(next) = next {
            let tail = serde_json::from_str(next).map_err(|_| Error::ServiceChanged("непонятное продолжение главной".into()))?;
            return Ok(HomeFeed { shelves: self.home_tail(tail).await, ..HomeFeed::default() });
        }
        let range = match chip {
            Some("period:medium") => "medium_term",
            Some("period:long") => "long_term",
            _ => "short_term",
        };
        let top_tracks_q = [("time_range", range), ("limit", "25")];
        let top_artists_q = [("time_range", range), ("limit", "15")];
        let (recent_raw, top_tracks_raw, top_artists_raw, mine_raw, following_raw) = tokio::join!(
            self.get("/me/player/recently-played", &[("limit", "30")]),
            self.get("/me/top/tracks", &top_tracks_q),
            self.get("/me/top/artists", &top_artists_q),
            self.get("/me/playlists", &[("limit", "20")]),
            self.get("/me/following", &[("type", "artist"), ("limit", "20")]),
        );

        let mut failed = None;
        for res in [&recent_raw, &top_tracks_raw, &top_artists_raw, &mine_raw, &following_raw] {
            if let Err(e) = res {
                if is_fatal_home(e) {
                    return Err(e.clone());
                }
                tracing::warn!(error = %e, "полка главной Spotify не загрузилась");
                failed = Some(e.clone());
            }
        }

        let recent_entries: Vec<Value> = recent_raw.and_then(parse::<Paging>).map(|p| p.items).unwrap_or_default();
        let recent_tracks: Vec<Track> = recent_entries.iter().cloned().filter_map(wrapped_track).collect();
        let recent_albums: Vec<Collection> = {
            let mut seen = HashSet::new();
            recent_entries
                .into_iter()
                .filter_map(|mut e| serde_json::from_value::<Album>(e.get_mut("track")?.get_mut("album")?.take()).ok())
                .filter_map(album_card)
                .filter(|c| seen.insert(c.id.clone()))
                .take(10)
                .collect()
        };
        let top_tracks: Vec<Track> = top_tracks_raw
            .and_then(parse::<Paging>)
            .map(|p| each(p.items).filter_map(|t| track(t, None)).collect())
            .unwrap_or_default();
        let top_artists: Vec<Collection> = top_artists_raw
            .and_then(parse::<Paging>)
            .map(|p| each(p.items).filter_map(artist_card).collect())
            .unwrap_or_default();
        let playlists: Vec<Collection> =
            mine_raw.and_then(parse::<Paging>).map(|p| each(p.items).filter_map(playlist_card).collect()).unwrap_or_default();
        let followed: Vec<Collection> = following_raw
            .and_then(|mut v| parse::<Paging>(v.get_mut("artists").map(Value::take).unwrap_or_default()))
            .map(|p| each(p.items).filter_map(artist_card).collect())
            .unwrap_or_default();

        // Подбираем семена для открытий: сначала соавторы из топа/истории, затем сами любимые исполнители.
        let top_ids: HashSet<String> = top_artists.iter().take(5).map(|a| a.id.raw.clone()).collect();
        let all_known_tracks: Vec<Track> = top_tracks.iter().chain(recent_tracks.iter()).cloned().collect();
        let mut discovery_names: Vec<String> = collaborators_from(&all_known_tracks, &top_ids, 2).into_iter().map(|(_, n)| n).collect();
        for a in &top_artists {
            if discovery_names.len() >= 3 {
                break;
            }
            if !discovery_names.iter().any(|n| n.eq_ignore_ascii_case(&a.title)) {
                discovery_names.push(a.title.clone());
            }
        }

        // Новинки: объединяем подписки и частых исполнителей (без дублей).
        let release_artists: Vec<String> = {
            let mut seen = HashSet::new();
            followed
                .iter()
                .chain(top_artists.iter())
                .map(|a| a.id.raw.clone())
                .filter(|id| seen.insert(id.clone()))
                .take(6)
                .collect()
        };

        let tail = HomeTail {
            names: discovery_names,
            artists: release_artists,
            known: all_known_tracks.into_iter().map(|t| t.id.raw).collect::<HashSet<_>>().into_iter().collect(),
        };

        let buckets: Vec<Vec<Track>> = [top_tracks, recent_tracks].into_iter().filter(|list| !list.is_empty()).collect();
        let mix = interleave_tracks(buckets, &HashSet::new(), 14);

        let mut shelves = Vec::new();
        if !recent_albums.is_empty() {
            shelves.push(Shelf::collections("@shelf-recent", recent_albums));
        }
        if !mix.is_empty() {
            shelves.push(Shelf::tracks("@shelf-mix", mix));
        }
        if !top_artists.is_empty() {
            shelves.push(Shelf::collections("@shelf-top-artists", top_artists));
        }
        if !playlists.is_empty() {
            shelves.push(Shelf::collections("@shelf-playlists", playlists));
        }
        if shelves.is_empty()
            && let Some(e) = failed
        {
            return Err(e);
        }
        let chips = if chip.is_none() {
            vec![
                HomeChip { title: String::new(), token: "period:short".into() },
                HomeChip { title: String::new(), token: "period:medium".into() },
                HomeChip { title: String::new(), token: "period:long".into() },
            ]
        } else {
            Vec::new()
        };
        let next = (!tail.names.is_empty() || !tail.artists.is_empty()).then(|| serde_json::to_string(&tail).ok()).flatten();
        Ok(HomeFeed { chips, shelves, next })
    }

    /// Нижние полки главной: на них уходит до девяти запросов, поэтому они грузятся, когда до них долистали.
    async fn home_tail(&self, tail: HomeTail) -> Vec<Shelf> {
        let finds = async {
            let mut set = Group::default();
            for name in tail.names {
                let api = self.clone();
                set.spawn(async move { api.tracks_by_artist(&name).await });
            }
            set.all().await
        };
        let (finds, releases) = tokio::join!(finds, self.artist_releases(tail.artists));
        let known: HashSet<MediaId> = tail.known.into_iter().map(|raw| MediaId::new("spotify", Kind::Track, raw)).collect();
        let finds = interleave_tracks(finds.into_iter().filter(|list| !list.is_empty()).collect(), &known, 14);
        let mut shelves = Vec::new();
        if !releases.is_empty() {
            shelves.push(Shelf::collections("@shelf-new-releases", releases));
        }
        if !finds.is_empty() {
            shelves.push(Shelf::tracks("@shelf-discovery", finds));
        }
        shelves
    }

    /// Полка с теми, с кем записывался исполнитель. `ids` — метка из `collaborators`.
    pub async fn collaborators_shelf(&self, ids: &str) -> Result<Vec<Shelf>> {
        let ids: Vec<String> = ids.split(',').map(str::to_owned).collect();
        let cards = self.resolve_artists(&ids, 6).await;
        Ok(if cards.is_empty() { Vec::new() } else { vec![Shelf::collections("@shelf-collaborators", cards)] })
    }

    pub async fn open(&self, id: &MediaId) -> Result<CollectionPage> {
        check(id, None)?;
        match id.kind {
            Kind::Album => self.album(id).await,
            Kind::Playlist => self.playlist(id).await,
            Kind::Artist => self.artist(id).await,
            Kind::Track => Err(Error::Unsupported),
        }
    }

    async fn album(&self, id: &MediaId) -> Result<CollectionPage> {
        let mut album: Album = parse(self.get(&format!("/albums/{}", id.raw), &[]).await?)?;
        let paging = album.tracks.take().unwrap_or_default();
        let name = album.name.clone();
        let info = album_card(album).ok_or_else(|| Error::ServiceChanged("альбом без идентификатора".into()))?;
        let tracks = each(paging.items).filter_map(|t| track(t, Some((id, &name, &info.artwork)))).collect();
        Ok(CollectionPage { info, tracks, next: paging.next, shelves: Vec::new(), editable: false })
    }

    async fn playlist(&self, id: &MediaId) -> Result<CollectionPage> {
        let mut playlist: Playlist = parse(self.get(&format!("/playlists/{}", id.raw), &[]).await?)?;
        let total = playlist.items.as_ref().and_then(|p| p.total).or_else(|| playlist.tracks.as_ref().and_then(|p| p.total));
        let embedded = playlist
            .items
            .take()
            .filter(|p| !p.items.is_empty())
            .or_else(|| playlist.tracks.take().filter(|p| !p.items.is_empty()));
        // Spotify раскрывает треки только своих и общих плейлистов, их и можно менять.
        let mut editable = true;
        let paging = match embedded {
            Some(p) => p,
            None => match self.get(&format!("/playlists/{}/items", id.raw), &[("limit", PAGE_LIMIT)]).await {
                Ok(v) => parse(v)?,
                // Чужие и редакционные плейлисты Spotify не раскрывает: остаётся карточка со ссылкой.
                Err(Error::Unavailable(_)) => {
                    editable = false;
                    Paging::default()
                }
                Err(e) => return Err(e),
            },
        };
        let mut info = playlist_card(playlist).ok_or_else(|| Error::ServiceChanged("плейлист без идентификатора".into()))?;
        info.track_count = total.or(paging.total);
        let next = rest_of_playlist(&paging, 0);
        let tracks = paging.items.into_iter().filter_map(playlist_track).collect();
        Ok(CollectionPage { info, tracks, next, shelves: Vec::new(), editable })
    }

    async fn artist(&self, id: &MediaId) -> Result<CollectionPage> {
        let artist: Artist = parse(self.get(&format!("/artists/{}", id.raw), &[]).await?)?;
        let name = artist.name.clone();
        let info = artist_card(artist).ok_or_else(|| Error::ServiceChanged("исполнитель без идентификатора".into()))?;
        let albums: Paging = parse(
            self.get(&format!("/artists/{}/albums", id.raw), &[("include_groups", "album,single"), ("limit", ARTIST_ALBUMS_LIMIT)]).await?,
        )?;
        let albums: Vec<Collection> = each(albums.items).filter_map(album_card).collect();
        // Популярные треки Spotify убрал, поэтому ищем по имени и при нехватке дополняем из свежего альбома.
        let mut tracks: Vec<Track> = self
            .tracks_by_artist(&name)
            .await
            .into_iter()
            .filter(|t| t.artists.iter().any(|a| a.id.as_ref() == Some(id)))
            .collect();
        if tracks.len() < 5
            && let Some(first_album) = albums.first()
            && let Ok(page) = self.album(&first_album.id).await
        {
            let mut seen: HashSet<MediaId> = tracks.iter().map(|t| t.id.clone()).collect();
            for t in page.tracks {
                if seen.insert(t.id.clone()) {
                    tracks.push(t);
                }
            }
        }
        let mut shelves = Vec::new();
        if !albums.is_empty() {
            shelves.push(Shelf::collections("@shelf-albums-singles", albums));
        }
        Ok(CollectionPage { info, tracks, next: None, shelves, editable: false })
    }

    pub async fn open_more(&self, id: &MediaId, next: &str) -> Result<Page<Track>> {
        check(id, None)?;
        match id.kind {
            Kind::Playlist => {
                let start: u32 = next.parse().map_err(|_| Error::ServiceChanged("непонятное продолжение плейлиста".into()))?;
                let path = format!("/playlists/{}/items", id.raw);
                let p: Paging = parse(self.get(&path, &[("limit", PAGE_LIMIT), ("offset", next)]).await?)?;
                let next = rest_of_playlist(&p, start);
                Ok(Page { items: p.items.into_iter().filter_map(playlist_track).collect(), next })
            }
            Kind::Album => {
                // Треки альбома приходят без названия и обложки, берём их у самого альбома.
                let mut album: Album = parse(self.get(&format!("/albums/{}", id.raw), &[]).await?)?;
                let art = artwork(album.images.take());
                let p: Paging = parse(self.get(next, &[]).await?)?;
                Ok(Page { items: each(p.items).filter_map(|t| track(t, Some((id, &album.name, &art)))).collect(), next: p.next })
            }
            _ => Err(Error::Unsupported),
        }
    }

    pub async fn library(&self, section: LibrarySection, next: Option<&str>) -> Result<LibraryPage> {
        let (path, mut query) = match section {
            LibrarySection::Playlists => ("/me/playlists", vec![]),
            LibrarySection::Albums => ("/me/albums", vec![]),
            LibrarySection::Artists => ("/me/following", vec![("type", "artist")]),
            LibrarySection::Tracks => ("/me/tracks", vec![]),
        };
        query.push(("limit", PAGE_LIMIT));
        let mut value = match next {
            Some(url) => self.get(url, &[]).await?,
            None => self.get(path, &query).await?,
        };
        if section == LibrarySection::Artists {
            value = value.get_mut("artists").map(Value::take).unwrap_or_default();
        }
        let p: Paging = parse(value)?;
        let next = p.next;
        let cards = |items| LibraryPage::Collections(Page { items, next: next.clone() });
        Ok(match section {
            LibrarySection::Playlists => cards(each(p.items).filter_map(playlist_card).collect()),
            LibrarySection::Albums => cards(
                p.items
                    .into_iter()
                    .filter_map(|mut e| serde_json::from_value(e.get_mut("album")?.take()).ok())
                    .filter_map(album_card)
                    .collect(),
            ),
            LibrarySection::Artists => cards(each(p.items).filter_map(artist_card).collect()),
            LibrarySection::Tracks => LibraryPage::Tracks(Page { items: p.items.into_iter().filter_map(wrapped_track).collect(), next }),
        })
    }

    pub async fn is_liked(&self, id: &MediaId) -> Result<bool> {
        let value = self.get("/me/library/contains", &[("uris", &uri(id)?)]).await?;
        value.get(0).and_then(Value::as_bool).ok_or_else(|| Error::ServiceChanged("непонятный ответ о лайке".into()))
    }

    pub async fn are_liked(&self, ids: &[MediaId]) -> Result<Vec<bool>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(40) {
            let uris: Vec<String> = chunk.iter().map(uri).collect::<Result<_>>()?;
            let joined = uris.join(",");
            let value = self.get("/me/library/contains", &[("uris", &joined)]).await?;
            let arr = value.as_array().ok_or_else(|| Error::ServiceChanged("непонятный ответ о лайках".into()))?;
            for i in 0..chunk.len() {
                out.push(arr.get(i).and_then(Value::as_bool).unwrap_or(false));
            }
        }
        Ok(out)
    }

    pub async fn set_liked(&self, id: &MediaId, liked: bool) -> Result<()> {
        let method = if liked { Method::PUT } else { Method::DELETE };
        self.request(method, "/me/library", &[("uris", &uri(id)?)], None).await?;
        Ok(())
    }

    /// Spotify молча добавил бы трек второй раз, поэтому сначала смотрим, нет ли его там.
    pub async fn add_to_playlist(&self, playlist: &MediaId, track: &MediaId) -> Result<bool> {
        check(playlist, Some(Kind::Playlist))?;
        check(track, Some(Kind::Track))?;
        let first = self.playlist(playlist).await?;
        let (mut tracks, mut next, mut seen) = (first.tracks, first.next, 0);
        loop {
            if tracks.iter().any(|t| t.id == *track) {
                return Ok(false);
            }
            seen += tracks.len();
            let Some(token) = next.filter(|_| seen < LOOK_THROUGH) else { break };
            let page = self.open_more(playlist, &token).await?;
            (tracks, next) = (page.items, page.next);
        }
        let body = json!({ "uris": [uri(track)?] });
        self.request(Method::POST, &format!("/playlists/{}/items", playlist.raw), &[], Some(&body)).await?;
        Ok(true)
    }

    pub async fn remove_from_playlist(&self, playlist: &MediaId, track: &MediaId) -> Result<()> {
        check(playlist, Some(Kind::Playlist))?;
        let body = json!({ "items": [{ "uri": uri(track)? }] });
        self.request(Method::DELETE, &format!("/playlists/{}/items", playlist.raw), &[], Some(&body)).await?;
        Ok(())
    }

    /// Радио и автопродолжение: сначала настоящие рекомендации Soloist (если есть),
    /// затем подбор по исполнителям/соавторам семени и личной истории.
    pub async fn radio_with_autoplay(&self, seed: &MediaId, soloist_ids: &[String]) -> Result<Vec<Track>> {
        check(seed, None)?;
        let soloist_fut = self.resolve_tracks(soloist_ids, 8);
        let seed_artists_fut = async {
            match seed.kind {
                Kind::Track => self
                    .get(&format!("/tracks/{}", seed.raw), &[])
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value::<TrackDto>(v).ok())
                    .map(|t| t.artists.into_iter().map(|a| a.name).filter(|n| !n.is_empty()).take(3).collect::<Vec<_>>())
                    .unwrap_or_default(),
                Kind::Artist => self
                    .get(&format!("/artists/{}", seed.raw), &[])
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value::<Artist>(v).ok())
                    .map(|a| vec![a.name])
                    .unwrap_or_default(),
                Kind::Album => self
                    .album(seed)
                    .await
                    .map(|p| top_artist_names(&p.tracks, 3))
                    .unwrap_or_default(),
                Kind::Playlist => self
                    .playlist(seed)
                    .await
                    .map(|p| top_artist_names(&p.tracks, 3))
                    .unwrap_or_default(),
            }
        };
        let top_fut = async {
            let Ok(v) = self.get("/me/top/tracks", &[("limit", "20")]).await else {
                return Vec::new();
            };
            let Ok(p) = parse::<Paging>(v) else {
                return Vec::new();
            };
            each(p.items).filter_map(|t| track(t, None)).collect::<Vec<_>>()
        };
        let recent_fut = async {
            let Ok(v) = self.get("/me/player/recently-played", &[("limit", "20")]).await else {
                return Vec::new();
            };
            let Ok(p) = parse::<Paging>(v) else {
                return Vec::new();
            };
            p.items.into_iter().filter_map(wrapped_track).collect::<Vec<_>>()
        };

        let (soloist_tracks, artist_names, top_tracks, recent_tracks) =
            tokio::join!(soloist_fut, seed_artists_fut, top_fut, recent_fut);

        let mut artist_buckets = Vec::new();
        if !artist_names.is_empty() {
            let mut set = Group::default();
            for name in artist_names.into_iter().take(3) {
                let api = self.clone();
                set.spawn(async move { api.tracks_by_artist(&name).await });
            }
            for list in set.all().await {
                if !list.is_empty() {
                    artist_buckets.push(list);
                }
            }
        }

        let mut buckets = Vec::new();
        if !soloist_tracks.is_empty() {
            buckets.push(soloist_tracks);
        }
        buckets.extend(artist_buckets);
        if !top_tracks.is_empty() {
            buckets.push(top_tracks);
        }
        if !recent_tracks.is_empty() {
            buckets.push(recent_tracks);
        }
        let mut exclude = HashSet::new();
        exclude.insert(seed.clone());
        Ok(interleave_tracks(buckets, &exclude, 30))
    }

    /// Похожее для трека: автопродолжение Soloist + треки исполнителей/соавторов + альбомы + плейлисты.
    pub async fn related_with_autoplay(&self, track_id: &MediaId, soloist_ids: &[String]) -> Result<Vec<Shelf>> {
        check(track_id, Some(Kind::Track))?;
        let dto: TrackDto = parse(self.get(&format!("/tracks/{}", track_id.raw), &[]).await?)?;
        let primary_id = dto.artists.first().and_then(|a| a.id.clone()).filter(|r| valid(r));
        let artist_names: Vec<String> = dto.artists.iter().map(|a| a.name.clone()).filter(|n| !n.is_empty()).take(3).collect();
        let primary_name = artist_names.first().cloned().unwrap_or_default();

        let soloist_fut = self.resolve_tracks(soloist_ids, 8);
        let search_tracks_fut = async {
            let mut set = Group::default();
            for name in artist_names {
                let api = self.clone();
                set.spawn(async move { api.tracks_by_artist(&name).await });
            }
            set.all().await.into_iter().filter(|list| !list.is_empty()).collect::<Vec<_>>()
        };
        let albums_fut = async {
            let Some(aid) = primary_id.as_deref() else {
                return Vec::new();
            };
            let Ok(v) = self
                .get(&format!("/artists/{aid}/albums"), &[("include_groups", "album,single"), ("limit", "8")])
                .await
            else {
                return Vec::new();
            };
            parse::<Paging>(v).map(|p| each(p.items).filter_map(album_card).collect()).unwrap_or_default()
        };
        let playlists_fut = async {
            if primary_name.is_empty() {
                return Vec::new();
            }
            let Ok(mut v) = self.get("/search", &[("q", &primary_name), ("type", "playlist"), ("limit", "8")]).await else {
                return Vec::new();
            };
            let Some(p) = v.get_mut("playlists").map(Value::take).and_then(|v| serde_json::from_value::<Paging>(v).ok()) else {
                return Vec::new();
            };
            each(p.items).filter_map(playlist_card).collect::<Vec<_>>()
        };

        let (soloist_tracks, artist_buckets, albums, playlists) =
            tokio::join!(soloist_fut, search_tracks_fut, albums_fut, playlists_fut);

        let mut buckets = Vec::new();
        if !soloist_tracks.is_empty() {
            buckets.push(soloist_tracks);
        }
        buckets.extend(artist_buckets);
        let mut exclude = HashSet::new();
        exclude.insert(track_id.clone());
        let similar_tracks = interleave_tracks(buckets, &exclude, 16);

        let mut shelves = Vec::new();
        if !similar_tracks.is_empty() {
            shelves.push(Shelf::tracks("@shelf-similar-tracks", similar_tracks));
        }
        if !albums.is_empty() {
            shelves.push(Shelf::collections("@shelf-albums-singles", albums));
        }
        if !playlists.is_empty() {
            shelves.push(Shelf::collections("@shelf-related-playlists", playlists));
        }
        Ok(shelves)
    }
}
