//! Внешние источники текстов: LRCLIB, Karalyr, KuGou, NetEase.
//! Наружу уходят только название, исполнитель, альбом и длина трека.

mod karalyr;
mod kugou;
mod netease;

use crate::controller::{LyricsFinder, prefs::LyricsProvider};
use kamerton_core::{Error, LyricLine, Lyrics, Result, Track};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};

const HOST: &str = "https://lrclib.net/api";
const SOURCE: &str = "LRCLIB";
/// Насколько может отличаться длина записи, чтобы строки не разъехались с музыкой.
const DRIFT_SECS: f64 = 3.0;
/// Пометки другой версии песни: её текст может не совпасть по времени.
const VERSIONS: [&str; 10] = ["live", "remix", "cover", "acoustic", "karaoke", "instrumental", "demo", "концерт", "ремикс", "кавер"];

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    artist_name: String,
    duration: f64,
    instrumental: bool,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

pub(crate) fn client() -> Option<reqwest::Client> {
    // Повторная установка ничего не меняет.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::http()
        .user_agent(concat!("music-player/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()
        .ok()
}

pub fn finder() -> Option<LyricsFinder> {
    let client = client()?;
    Some(Arc::new(move |track, provider| {
        let client = client.clone();
        Box::pin(async move {
            match provider {
                LyricsProvider::Service => Ok(None),
                LyricsProvider::Lrclib => find(&client, &track).await,
                LyricsProvider::Karalyr => karalyr::find(&client, &track).await,
                LyricsProvider::Kugou => Ok(kugou::find(&client, &track).await),
                LyricsProvider::Netease => Ok(netease::find(&client, &track).await),
            }
        })
    }))
}

pub fn timed(lyrics: &Lyrics) -> bool {
    !lyrics.lines.is_empty() && lyrics.lines.iter().all(|l| l.at_ms.is_some())
}

/// Второй текст берём, только если первого нет или у второго есть время строк, а у первого нет.
pub(super) fn better(first: Option<Lyrics>, second: Option<Lyrics>) -> Option<Lyrics> {
    match (first, second) {
        (Some(first), Some(second)) if !timed(&first) && timed(&second) => Some(second),
        (first, second) => first.or(second),
    }
}

/// Только буквы и цифры в нижнем регистре: знаки и пробелы везде расставляют по-разному.
pub(crate) fn plain(text: &str) -> String {
    text.to_lowercase().replace('ё', "е").chars().filter(|c| c.is_alphanumeric()).collect()
}

pub(crate) fn versions(title: &str) -> Vec<&'static str> {
    // Пометка бывает только в хвосте: песня может и сама называться «Live and Let Die».
    let tail = title[clean_title(title).len()..].to_lowercase();
    VERSIONS.into_iter().filter(|v| tail.contains(v)).collect()
}

async fn find(client: &reqwest::Client, track: &Track) -> Result<Option<Lyrics>> {
    let (Some(artist), Some(length)) = (track.artists.first(), track.duration_ms) else { return Ok(None) };
    let secs = length as f64 / 1000.0;
    let rounded = secs.round().to_string();
    let mut params = vec![("artist_name", artist.name.as_str()), ("track_name", track.title.as_str()), ("duration", &rounded)];
    if let Some(album) = &track.album {
        params.push(("album_name", album));
    }
    if let Some(record) = get::<Record>(client, "get", &params).await? {
        if record.instrumental {
            return Ok(None);
        }
        if let Some(lyrics) = lyrics(&record) {
            return Ok(Some(lyrics));
        }
    }
    let params = [("artist_name", artist.name.as_str()), ("track_name", clean_title(&track.title))];
    let list: Vec<Record> = get(client, "search", &params).await?.unwrap_or_default();
    Ok(pick(&list, &artist.name, secs))
}

/// `None` — такого трека в базе нет.
async fn get<T: serde::de::DeserializeOwned>(client: &reqwest::Client, method: &str, params: &[(&str, &str)]) -> Result<Option<T>> {
    let url = reqwest::Url::parse_with_params(&format!("{HOST}/{method}"), params).map_err(|e| Error::Other(e.to_string()))?;
    let answer = client.get(url).send().await.map_err(|_| Error::Offline)?;
    match answer.status().as_u16() {
        404 => return Ok(None),
        429 => return Err(Error::RateLimited { retry_after_secs: None }),
        200 => {}
        code => return Err(Error::Other(format!("LRCLIB ответил {code}"))),
    }
    let body = answer.bytes().await.map_err(|_| Error::Offline)?;
    serde_json::from_slice(&body).map(Some).map_err(|_| Error::ServiceChanged("непонятный ответ LRCLIB".into()))
}

/// «Song - 2011 Remaster» и «Song (feat. X)» в базе обычно записаны как «Song».
pub(crate) fn clean_title(title: &str) -> &str {
    let end = [" - ", " (", " ["].iter().filter_map(|mark| title.find(mark)).min().unwrap_or(title.len());
    let short = title[..end].trim();
    if short.is_empty() { title } else { short }
}

/// Лучшая запись того же исполнителя и той же длины: сначала со временем строк, потом ближе по длине.
fn pick(list: &[Record], artist: &str, secs: f64) -> Option<Lyrics> {
    let artist = artist.to_lowercase();
    let mut fit: Vec<_> = list
        .iter()
        .filter(|r| !r.instrumental && (r.duration - secs).abs() <= DRIFT_SECS && r.artist_name.to_lowercase().contains(&artist))
        .collect();
    fit.sort_by(|a, b| {
        let rank = |r: &Record| (r.synced_lyrics.is_none(), (r.duration - secs).abs());
        rank(a).partial_cmp(&rank(b)).unwrap_or(std::cmp::Ordering::Equal)
    });
    fit.into_iter().find_map(lyrics)
}

fn lyrics(record: &Record) -> Option<Lyrics> {
    let mut lines = record.synced_lyrics.as_deref().map(synced).unwrap_or_default();
    if lines.is_empty() {
        let plain = record.plain_lyrics.as_deref().unwrap_or_default();
        lines = plain.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| LyricLine { at_ms: None, text: l.into() }).collect();
    }
    (!lines.is_empty()).then(|| Lyrics { lines, source: SOURCE.into() })
}

/// Строки вида `[01:02.34] текст`. Меток у строки бывает несколько.
fn synced(text: &str) -> Vec<LyricLine> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut rest = line.trim();
        let mut times = Vec::new();
        while let Some((mark, tail)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            let Some(at) = time(mark) else { break };
            times.push(at);
            rest = tail.trim_start();
        }
        let cleaned = strip_word_tags(rest);
        if !cleaned.is_empty() {
            lines.extend(times.into_iter().map(|at| LyricLine { at_ms: Some(at), text: cleaned.clone() }));
        }
    }
    lines.sort_by_key(|l| l.at_ms);
    lines
}

/// Убирает пословные метки расширенного LRC вида `<00:12.34>` (например, из Karalyr).
fn strip_word_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('>')
            && time(&after[..end]).is_some()
        {
            rest = &after[end + 1..];
            continue;
        }
        out.push('<');
        rest = after;
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn time(mark: &str) -> Option<u64> {
    let (minutes, seconds) = mark.split_once(':')?;
    let minutes: u64 = minutes.parse().ok()?;
    let seconds: f64 = seconds.parse().ok()?;
    (seconds.is_finite() && (0.0..60.0).contains(&seconds) && minutes < 6000).then(|| minutes * 60_000 + (seconds * 1000.0).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::{ArtistRef, Artwork, Kind, MediaId};

    fn record(artist: &str, duration: f64, synced: Option<&str>) -> Record {
        Record {
            artist_name: artist.into(),
            duration,
            plain_lyrics: Some("просто".into()),
            synced_lyrics: synced.map(Into::into),
            ..Record::default()
        }
    }

    #[test]
    fn lrc_lines() {
        let lines = synced("[ar: Кто-то]\n[00:12.50] Раз\n[00:20.00]\n[01:02.03][00:15.00] Припев [эй]\nбез метки");
        let got: Vec<_> = lines.iter().map(|l| (l.at_ms.unwrap(), l.text.as_str())).collect();
        assert_eq!(got, [(12_500, "Раз"), (15_000, "Припев [эй]"), (62_030, "Припев [эй]")]);
    }

    #[test]
    fn timed_lyrics_win() {
        let text = |source: &str, at_ms| Lyrics { lines: vec![LyricLine { at_ms, text: "а".into() }], source: source.into() };
        let source = |l: Option<Lyrics>| l.unwrap().source;
        assert_eq!(source(better(Some(text("1", None)), Some(text("2", Some(1))))), "2");
        assert_eq!(source(better(Some(text("1", None)), Some(text("2", None)))), "1");
        assert_eq!(source(better(None, Some(text("2", None)))), "2");
        assert!(better(None, None).is_none());
    }

    #[test]
    fn titles() {
        assert_eq!(clean_title("Song - 2011 Remaster"), "Song");
        assert_eq!(clean_title("Song (feat. X) [Live]"), "Song");
        assert_eq!(clean_title("(Intro)"), "(Intro)");
    }

    #[test]
    fn picks_same_artist_and_length() {
        let list = [
            record("Other", 200.0, Some("[00:01.00] чужой")),
            record("Band", 230.0, Some("[00:01.00] длинный")),
            record("Band", 200.0, None),
            record("The Band", 202.0, Some("[00:01.00] свой")),
        ];
        assert_eq!(pick(&list, "band", 200.4).unwrap().lines[0].text, "свой");
        assert_eq!(pick(&list[..3], "Band", 200.4).unwrap().lines[0].text, "просто");
        assert!(pick(&list[..2], "Band", 200.4).is_none());
    }

    #[tokio::test]
    #[ignore = "ходит в сеть"]
    async fn live() {
        let track = Track {
            id: MediaId::new("x", Kind::Track, "1"),
            title: "Bohemian Rhapsody - Remastered 2011".into(),
            artists: vec![ArtistRef { name: "Queen".into(), id: None }],
            album: Some("A Night at the Opera (2011 Remaster)".into()),
            album_id: None,
            duration_ms: Some(354_320),
            added_at: None,
            plays: None,
            artwork: Artwork::default(),
            url: None,
        };
        let lyrics = finder().unwrap()(track, LyricsProvider::Lrclib).await.unwrap().unwrap();
        assert!(lyrics.lines.len() > 20 && lyrics.lines.iter().all(|l| l.at_ms.is_some()));
    }
}
