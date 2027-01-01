//! Тексты из Karalyr (`https://www.karalyr.com/api`) — открытый LRCLIB-совместимый API
//! с синхронизированными текстами (в том числе word-synced LRC).

use super::{DRIFT_SECS, better, clean_title, plain, synced, word_timed};
use kamerton_core::{Error, LyricLine, Lyrics, Result, Track};
use serde::Deserialize;
use std::time::Duration;

const HOST: &str = "https://www.karalyr.com/api";
const SOURCE: &str = "Karalyr";
const CLIENT_HEADER: &str = concat!("kamerton/", env!("CARGO_PKG_VERSION"));
const PATIENCE: Duration = Duration::from_secs(6);

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    artist_name: String,
    duration: f64,
    instrumental: bool,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

pub async fn find(client: &reqwest::Client, track: &Track) -> Result<Option<Lyrics>> {
    match tokio::time::timeout(PATIENCE, lookup(client, track)).await {
        Ok(res) => res,
        Err(_) => {
            tracing::warn!("Karalyr не ответил вовремя");
            Ok(None)
        }
    }
}

async fn lookup(client: &reqwest::Client, track: &Track) -> Result<Option<Lyrics>> {
    let (Some(artist), Some(length)) = (track.artists.first(), track.duration_ms) else {
        return Ok(None);
    };
    let secs = length as f64 / 1000.0;
    let rounded = secs.round().to_string();
    let mut params = vec![("artist_name", artist.name.as_str()), ("track_name", track.title.as_str()), ("duration", &rounded)];
    if let Some(album) = &track.album {
        params.push(("album_name", album));
    }

    let mut fallback = None;
    if let Some(record) = get::<Record>(client, "get", &params).await? {
        if record.instrumental {
            return Ok(None);
        }
        if let Some(found) = lyrics(&record) {
            if word_timed(&found) {
                return Ok(Some(found));
            }
            fallback = Some(found);
        }
    }

    let params = [("artist_name", artist.name.as_str()), ("track_name", clean_title(&track.title))];
    let list: Vec<Record> = get(client, "search", &params).await?.unwrap_or_default();
    Ok(better(fallback, pick(&list, &artist.name, secs)))
}

async fn get<T: serde::de::DeserializeOwned>(client: &reqwest::Client, method: &str, params: &[(&str, &str)]) -> Result<Option<T>> {
    let url = reqwest::Url::parse_with_params(&format!("{HOST}/{method}"), params).map_err(|e| Error::Other(e.to_string()))?;
    let answer = client.get(url).header("X-Karalyr-Client", CLIENT_HEADER).send().await.map_err(|_| Error::Offline)?;
    match answer.status().as_u16() {
        404 => return Ok(None),
        429 => return Err(Error::RateLimited { retry_after_secs: None }),
        200 => {}
        code => return Err(Error::Other(format!("Karalyr ответил {code}"))),
    }
    let body = answer.bytes().await.map_err(|_| Error::Offline)?;
    serde_json::from_slice(&body).map(Some).map_err(|_| Error::ServiceChanged("непонятный ответ Karalyr".into()))
}

fn pick(list: &[Record], artist: &str, secs: f64) -> Option<Lyrics> {
    let want_artist = plain(artist);
    if want_artist.is_empty() {
        return None;
    }
    let fit: Vec<_> = list
        .iter()
        .filter(|r| {
            if r.instrumental || (r.duration - secs).abs() > DRIFT_SECS {
                return false;
            }
            let cand = plain(&r.artist_name);
            !cand.is_empty() && (cand.contains(&want_artist) || want_artist.contains(&cand))
        })
        .collect();
    let mut ranked: Vec<_> = fit
        .into_iter()
        .filter_map(|r| {
            let found = lyrics(r)?;
            let tier = if word_timed(&found) { 0u8 } else if super::timed(&found) { 1 } else { 2 };
            Some((tier, (r.duration - secs).abs(), found))
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, a.1).partial_cmp(&(b.0, b.1)).unwrap_or(std::cmp::Ordering::Equal));
    ranked.into_iter().next().map(|(_, _, found)| found)
}

fn lyrics(record: &Record) -> Option<Lyrics> {
    let mut lines = record.synced_lyrics.as_deref().map(synced).unwrap_or_default();
    if lines.is_empty() {
        let plain_text = record.plain_lyrics.as_deref().unwrap_or_default();
        lines = plain_text.lines().map(str::trim).filter(|l| !l.is_empty()).map(LyricLine::plain).collect();
    }
    (!lines.is_empty()).then(|| Lyrics { lines, source: SOURCE.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_enhanced_word_synced_lrc() {
        let rec = Record {
            artist_name: "Queen".into(),
            duration: 354.0,
            instrumental: false,
            plain_lyrics: Some("Is this the real life?".into()),
            synced_lyrics: Some("[00:01.20] <00:01.20> Is <00:01.50> this <00:01.80> the real life?".into()),
        };
        let found = lyrics(&rec).unwrap();
        assert_eq!(found.source, "Karalyr");
        assert!(word_timed(&found));
        assert_eq!(found.lines[0].at_ms, Some(1_200));
        assert_eq!(found.lines[0].text, "Is this the real life?");
        assert_eq!(found.lines[0].words.len(), 5);
        assert_eq!(found.lines[0].words[0].text, "Is");
        assert_eq!(found.lines[0].words[0].at_ms, 1_200);
        assert_eq!(found.lines[0].words[0].end_ms, Some(1_500));
        assert_eq!(found.lines[0].words[1].text, "this");
        assert_eq!(found.lines[0].words[1].at_ms, 1_500);
        assert_eq!(found.lines[0].words[1].end_ms, Some(1_800));
    }

    #[test]
    fn picks_synced_and_matching_artist() {
        let list = [
            Record { artist_name: "Other".into(), duration: 200.0, synced_lyrics: Some("[00:01.00] No".into()), ..Default::default() },
            Record { artist_name: "Band".into(), duration: 200.0, plain_lyrics: Some("Plain".into()), ..Default::default() },
            Record {
                artist_name: "The Band".into(),
                duration: 201.0,
                synced_lyrics: Some("[00:02.00] <00:02.00> Synced".into()),
                ..Default::default()
            },
        ];
        let found = pick(&list, "Band", 200.0).unwrap();
        assert!(word_timed(&found));
        assert_eq!(found.lines[0].text, "Synced");
    }
}
