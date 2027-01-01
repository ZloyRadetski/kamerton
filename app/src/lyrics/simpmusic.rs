//! Тексты из SimpMusic (`https://api-lyrics.simpmusic.org/v1`).
//! Для треков YouTube Music ищем напрямую по `videoId`, для остальных (и при промахе) — через `/v1/search`.
//! Приоритет форматов: `richSyncLyrics > syncedLyrics > plainLyric`.

use super::{DRIFT_SECS, better, build_words, clean_title, finalize_word_timings, join_words, parse_enhanced_line, plain, synced, time, versions};
use kamerton_core::{Error, LyricLine, Lyrics, Result, Track};
use serde::Deserialize;
use std::{cmp::Reverse, time::Duration};

const HOST: &str = "https://api-lyrics.simpmusic.org/v1";
const SOURCE: &str = "SimpMusic";
const USER_AGENT: &str = "SimpMusicLyrics/1.0";
const PATIENCE: Duration = Duration::from_secs(6);

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Response {
    #[serde(rename = "type")]
    kind: String,
    success: Option<bool>,
    data: Option<Vec<Record>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    song_title: Option<String>,
    artist_name: Option<String>,
    duration_seconds: Option<f64>,
    #[serde(alias = "plainLyrics")]
    plain_lyric: Option<String>,
    #[serde(alias = "syncedLyric")]
    synced_lyrics: Option<String>,
    rich_sync_lyrics: Option<String>,
    vote: Option<i64>,
}

/// Уровень синхронизации записи в порядке убывания приоритета: меньше число — выше приоритет.
const TIER_RICH: u8 = 0;
const TIER_SYNCED: u8 = 1;
const TIER_PLAIN: u8 = 2;

pub async fn find(client: &reqwest::Client, track: &Track) -> Result<Option<Lyrics>> {
    match tokio::time::timeout(PATIENCE, lookup(client, track)).await {
        Ok(res) => res,
        Err(_) => {
            tracing::warn!("SimpMusic не ответил вовремя");
            Ok(None)
        }
    }
}

async fn lookup(client: &reqwest::Client, track: &Track) -> Result<Option<Lyrics>> {
    let mut fallback = None;
    let mut tried_direct = false;

    if track.id.service == "ytmusic" && !track.id.raw.is_empty() {
        tried_direct = true;
        let mut url = reqwest::Url::parse(HOST).map_err(|e| Error::Other(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| Error::Other("некорректный адрес SimpMusic".into()))?
            .push(&track.id.raw);
        if let Some(records) = get(client, url).await?
            && let Some((tier, found)) = pick_direct(&records, track.duration_ms)
        {
            if tier < TIER_PLAIN {
                return Ok(Some(found));
            }
            fallback = Some(found);
        }
    }

    let (Some(artist), Some(_)) = (track.artists.first(), track.duration_ms) else {
        return Ok(fallback);
    };
    let query = format!("{} {}", artist.name, clean_title(&track.title));
    let url = reqwest::Url::parse_with_params(&format!("{HOST}/search"), &[("q", query.as_str()), ("limit", "10")])
        .map_err(|e| Error::Other(e.to_string()))?;
    let records = match get(client, url).await {
        Ok(Some(list)) => list,
        Ok(None) => return Ok(fallback),
        Err(_) if tried_direct => return Ok(fallback),
        Err(err) => return Err(err),
    };
    Ok(better(fallback, pick_search(&records, track)))
}

async fn get(client: &reqwest::Client, url: reqwest::Url) -> Result<Option<Vec<Record>>> {
    let answer = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .send()
        .await
        .map_err(|_| Error::Offline)?;
    match answer.status().as_u16() {
        404 => return Ok(None),
        429 => return Err(Error::RateLimited { retry_after_secs: None }),
        200 => {}
        code => return Err(Error::Other(format!("SimpMusic ответил {code}"))),
    }
    let body = answer.bytes().await.map_err(|_| Error::Offline)?;
    let parsed: Response = serde_json::from_slice(&body).map_err(|_| Error::ServiceChanged("непонятный ответ SimpMusic".into()))?;
    if parsed.success == Some(false) || parsed.kind.eq_ignore_ascii_case("error") {
        return Ok(None);
    }
    Ok(Some(parsed.data.unwrap_or_default()))
}

fn pick_direct(records: &[Record], duration_ms: Option<u64>) -> Option<(u8, Lyrics)> {
    let secs = duration_ms.map(|d| d as f64 / 1000.0);
    let mut ranked: Vec<_> = records
        .iter()
        .filter_map(|r| {
            let (tier, lyrics) = extract(r)?;
            let drift = match (secs, r.duration_seconds) {
                (Some(want), Some(got)) if got > 0.0 && got.is_finite() => (got - want).abs(),
                _ => f64::MAX,
            };
            Some((tier, Reverse(r.vote.unwrap_or(0)), drift, lyrics))
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, a.1, a.2).partial_cmp(&(b.0, b.1, b.2)).unwrap_or(std::cmp::Ordering::Equal));
    ranked.into_iter().next().map(|(tier, _, _, lyrics)| (tier, lyrics))
}

fn pick_search(records: &[Record], track: &Track) -> Option<Lyrics> {
    let (Some(artist), Some(length)) = (track.artists.first().map(|a| plain(&a.name)).filter(|a| !a.is_empty()), track.duration_ms) else {
        return None;
    };
    let secs = length as f64 / 1000.0;
    let title = plain(clean_title(&track.title));
    let want_versions = versions(&track.title);

    let mut ranked: Vec<_> = records
        .iter()
        .filter_map(|r| {
            let got = r.duration_seconds.filter(|d| d.is_finite() && *d > 0.0)?;
            let drift = (got - secs).abs();
            if drift > DRIFT_SECS {
                return None;
            }
            let cand_title = r.song_title.as_deref()?;
            if plain(clean_title(cand_title)) != title || versions(cand_title) != want_versions {
                return None;
            }
            let cand_artist = plain(r.artist_name.as_deref()?);
            if cand_artist.is_empty() || (!cand_artist.contains(&artist) && !artist.contains(&cand_artist)) {
                return None;
            }
            let (tier, lyrics) = extract(r)?;
            Some((tier, Reverse(r.vote.unwrap_or(0)), drift, lyrics))
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, a.1, a.2).partial_cmp(&(b.0, b.1, b.2)).unwrap_or(std::cmp::Ordering::Equal));
    ranked.into_iter().next().map(|(_, _, _, lyrics)| lyrics)
}

/// Извлекает текст из записи с приоритетом `richSyncLyrics > syncedLyrics > plainLyric`.
fn extract(record: &Record) -> Option<(u8, Lyrics)> {
    if let Some(raw) = record.rich_sync_lyrics.as_deref().filter(|s| !s.trim().is_empty()) {
        let lines = parse_rich_sync(raw);
        if !lines.is_empty() {
            return Some((TIER_RICH, Lyrics { lines, source: SOURCE.into() }));
        }
    }
    if let Some(raw) = record.synced_lyrics.as_deref().filter(|s| !s.trim().is_empty()) {
        let lines = parse_synced(raw);
        if !lines.is_empty() {
            return Some((TIER_SYNCED, Lyrics { lines, source: SOURCE.into() }));
        }
    }
    if let Some(raw) = record.plain_lyric.as_deref().filter(|s| !s.trim().is_empty()) {
        let lines: Vec<_> = raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| LyricLine::plain(decode_html(l)))
            .collect();
        if !lines.is_empty() {
            return Some((TIER_PLAIN, Lyrics { lines, source: SOURCE.into() }));
        }
    }
    None
}

fn parse_synced(raw: &str) -> Vec<LyricLine> {
    synced(raw)
        .into_iter()
        .map(|mut l| {
            l.text = decode_html(&l.text);
            for w in &mut l.words {
                w.text = decode_html(&w.text);
            }
            l.words.retain(|w| !w.text.is_empty());
            l
        })
        .filter(|l| !l.text.is_empty())
        .collect()
}

/// Разбирает `richSyncLyrics`: поддерживает расширенный LRC (`[mm:ss.xx]` + `<mm:ss.xx>` или строки,
/// начинающиеся с `<mm:ss.xx>`) и JSON-массив формата Musixmatch RichSync.
fn parse_rich_sync(raw: &str) -> Vec<LyricLine> {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        if let Some(lines) = parse_rich_sync_json(trimmed) {
            return lines;
        }
    }

    let mut lines = parse_synced(raw);
    if !lines.is_empty() {
        return lines;
    }

    // Если у строк нет `[mm:ss.xx]`, но они начинаются с `<mm:ss.xx> слово ...`.
    for line in raw.lines() {
        let rest = line.trim();
        let Some((mark, _)) = rest.strip_prefix('<').and_then(|r| r.split_once('>')) else { continue };
        let Some(at) = time(mark) else { continue };
        let (text, mut words) = parse_enhanced_line(rest, at);
        let text = decode_html(&text);
        for w in &mut words {
            w.text = decode_html(&w.text);
        }
        words.retain(|w| !w.text.is_empty());
        if !text.is_empty() {
            lines.push(LyricLine { at_ms: Some(at), text, words });
        }
    }
    lines.sort_by_key(|l| l.at_ms);
    finalize_word_timings(&mut lines);
    lines
}

#[derive(Deserialize)]
struct RichJsonChunk {
    #[serde(default, alias = "text")]
    c: String,
    /// Смещение в секундах от начала строки (`ts`) в формате Musixmatch RichSync.
    o: Option<f64>,
    #[serde(alias = "startTimeMs", alias = "startTime")]
    start_ms: Option<u64>,
    #[serde(alias = "endTimeMs", alias = "endTime")]
    end_ms: Option<u64>,
    ts: Option<f64>,
    te: Option<f64>,
}

#[derive(Deserialize)]
struct RichJsonLine {
    ts: Option<f64>,
    te: Option<f64>,
    #[serde(alias = "startTimeMs", alias = "startTime")]
    start_ms: Option<u64>,
    #[serde(alias = "endTimeMs", alias = "endTime")]
    end_ms: Option<u64>,
    #[serde(alias = "text", alias = "line")]
    x: Option<String>,
    #[serde(default, alias = "words", alias = "richSync")]
    l: Vec<RichJsonChunk>,
}

#[derive(Deserialize)]
struct RichJsonEnvelope {
    lines: Vec<RichJsonLine>,
}

fn parse_rich_sync_json(raw: &str) -> Option<Vec<LyricLine>> {
    let items: Vec<RichJsonLine> = serde_json::from_str(raw)
        .or_else(|_| serde_json::from_str::<RichJsonEnvelope>(raw).map(|e| e.lines))
        .ok()?;
    let mut lines = Vec::new();
    for item in items {
        let at_ms = match (item.start_ms, item.ts) {
            (Some(ms), _) => ms,
            (None, Some(secs)) if secs.is_finite() && secs >= 0.0 => (secs * 1000.0).round() as u64,
            _ => continue,
        };
        let line_end_ms = match (item.end_ms, item.te) {
            (Some(ms), _) if ms > at_ms => Some(ms),
            (None, Some(secs)) if secs.is_finite() && secs >= 0.0 => {
                let ms = (secs * 1000.0).round() as u64;
                (ms > at_ms).then_some(ms)
            }
            _ => None,
        };
        let chunks: Vec<(u64, Option<u64>, String)> = item
            .l
            .into_iter()
            .filter_map(|chunk| {
                let start = match (chunk.start_ms, chunk.o, chunk.ts) {
                    (Some(ms), _, _) => ms,
                    (None, Some(off), _) if off.is_finite() && off >= 0.0 => at_ms + (off * 1000.0).round() as u64,
                    (None, None, Some(secs)) if secs.is_finite() && secs >= 0.0 => (secs * 1000.0).round() as u64,
                    _ => return None,
                };
                let end = match (chunk.end_ms, chunk.te) {
                    (Some(ms), _) if ms > start => Some(ms),
                    (None, Some(secs)) if secs.is_finite() && secs >= 0.0 => {
                        let ms = (secs * 1000.0).round() as u64;
                        (ms > start).then_some(ms)
                    }
                    _ => None,
                };
                Some((start, end, decode_html(&chunk.c)))
            })
            .collect();
        let mut words = build_words(&chunks);
        if let (Some(last), Some(end)) = (words.last_mut(), line_end_ms)
            && last.end_ms.is_none()
            && end > last.at_ms
        {
            last.end_ms = Some(end);
        }
        let text = item
            .x
            .map(|s| decode_html(s.trim()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| join_words(&words));
        if !text.is_empty() {
            lines.push(LyricLine { at_ms: Some(at_ms), text, words });
        }
    }
    lines.sort_by_key(|l| l.at_ms);
    finalize_word_timings(&mut lines);
    (!lines.is_empty()).then_some(lines)
}

fn decode_html(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    text.replace("&amp;", "&")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::{ArtistRef, Artwork, Kind, MediaId};

    fn track(service: &str, raw_id: &str, artist: &str, title: &str, secs: u64) -> Track {
        Track {
            id: MediaId::new(service, Kind::Track, raw_id),
            title: title.into(),
            artists: vec![ArtistRef { name: artist.into(), id: None }],
            album: None,
            album_id: None,
            duration_ms: Some(secs * 1000),
            added_at: None,
            plays: None,
            artwork: Artwork::default(),
            url: None,
        }
    }

    #[test]
    fn parses_real_api_response() {
        let json = r#"{
          "type": "success",
          "data": [
            {
              "id": "6a00382b0026d452283e",
              "videoId": "98H2tQddrLY",
              "songTitle": "EmoLove",
              "artistName": "LuvFaygo!",
              "albumName": "EmoLove",
              "durationSeconds": 108,
              "plainLyric": "Эмо-лайфстайл\nИ я просто теряю контроль",
              "syncedLyrics": "[00:10.06] Эмо-лайфстайл\n[00:12.01] И я просто теряю контроль\n[01:48.00] ",
              "richSyncLyrics": "",
              "trackType": "SONG",
              "vote": 0,
              "contributor": "",
              "contributorEmail": ""
            }
          ],
          "success": true
        }"#;
        let resp: Response = serde_json::from_str(json).unwrap();
        assert_eq!(resp.success, Some(true));
        let (tier, lyrics) = pick_direct(&resp.data.unwrap(), Some(108_000)).unwrap();
        assert_eq!(tier, TIER_SYNCED);
        assert_eq!(lyrics.source, "SimpMusic");
        assert_eq!(
            lyrics.lines,
            vec![
                LyricLine::timed(10_060, "Эмо-лайфстайл"),
                LyricLine::timed(12_010, "И я просто теряю контроль"),
            ]
        );
    }

    #[test]
    fn prioritizes_rich_sync_over_synced_over_plain() {
        let all_three = Record {
            plain_lyric: Some("plain".into()),
            synced_lyrics: Some("[00:05.00] synced".into()),
            rich_sync_lyrics: Some("[00:04.500] <00:04.500> rich &amp; <00:04.800> synced".into()),
            ..Default::default()
        };
        let (tier, lyrics) = extract(&all_three).unwrap();
        assert_eq!(tier, TIER_RICH);
        assert_eq!(lyrics.lines[0].at_ms, Some(4_500));
        assert_eq!(lyrics.lines[0].text, "rich & synced");
        assert_eq!(lyrics.lines[0].words.len(), 3);
        assert_eq!(lyrics.lines[0].words[0].text, "rich");
        assert_eq!(lyrics.lines[0].words[1].text, "&");
        assert_eq!(lyrics.lines[0].words[2].text, "synced");
        assert_eq!(lyrics.lines[0].words[2].at_ms, 4_800);

        let synced_and_plain = Record {
            plain_lyric: Some("plain".into()),
            synced_lyrics: Some("[00:05.00] synced".into()),
            rich_sync_lyrics: Some("   ".into()),
            ..Default::default()
        };
        let (tier, lyrics) = extract(&synced_and_plain).unwrap();
        assert_eq!(tier, TIER_SYNCED);
        assert_eq!(lyrics.lines, vec![LyricLine::timed(5_000, "synced")]);

        let only_plain = Record { plain_lyric: Some("line 1\n\nline 2".into()), ..Default::default() };
        let (tier, lyrics) = extract(&only_plain).unwrap();
        assert_eq!(tier, TIER_PLAIN);
        assert_eq!(lyrics.lines, vec![LyricLine::plain("line 1"), LyricLine::plain("line 2")]);
    }

    #[test]
    fn picks_rich_sync_record_across_multiple_entries() {
        let records = [
            Record { synced_lyrics: Some("[00:01.00] synced".into()), vote: Some(50), ..Default::default() },
            Record {
                rich_sync_lyrics: Some("<00:01.20> word <00:01.50> level".into()),
                vote: Some(1),
                ..Default::default()
            },
            Record { plain_lyric: Some("plain".into()), vote: Some(100), ..Default::default() },
        ];
        let (tier, lyrics) = pick_direct(&records, None).unwrap();
        assert_eq!(tier, TIER_RICH);
        assert_eq!(lyrics.lines[0].at_ms, Some(1_200));
        assert_eq!(lyrics.lines[0].text, "word level");
        assert_eq!(lyrics.lines[0].words.len(), 2);
        assert_eq!(lyrics.lines[0].words[0].at_ms, 1_200);
        assert_eq!(lyrics.lines[0].words[0].end_ms, Some(1_500));
        assert_eq!(lyrics.lines[0].words[1].at_ms, 1_500);
    }

    #[test]
    fn parses_rich_sync_json_format() {
        let rec = Record {
            rich_sync_lyrics: Some(
                r#"[{"ts":10.06,"te":12.01,"l":[{"c":"Эмо","o":0.0},{"c":"-лайфстайл","o":0.3}],"x":"Эмо-лайфстайл"},{"ts":12.01,"te":14.0,"l":[{"c":"It&#39;s","o":0.0},{"c":" ","o":0.2},{"c":"ok","o":0.25}]}]"#
                    .into(),
            ),
            ..Default::default()
        };
        let (tier, lyrics) = extract(&rec).unwrap();
        assert_eq!(tier, TIER_RICH);
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].text, "Эмо-лайфстайл");
        assert_eq!(lyrics.lines[0].words.len(), 1);
        assert_eq!(lyrics.lines[0].words[0].at_ms, 10_060);
        assert_eq!(lyrics.lines[0].words[0].end_ms, Some(12_010));
        assert_eq!(lyrics.lines[1].text, "It's ok");
        assert_eq!(lyrics.lines[1].words.len(), 2);
        assert_eq!(lyrics.lines[1].words[0].text, "It's");
        assert_eq!(lyrics.lines[1].words[0].at_ms, 12_010);
        assert_eq!(lyrics.lines[1].words[0].end_ms, Some(12_210));
        assert_eq!(lyrics.lines[1].words[1].text, "ok");
        assert_eq!(lyrics.lines[1].words[1].at_ms, 12_260);
        assert_eq!(lyrics.lines[1].words[1].end_ms, Some(14_000));
    }

    #[test]
    fn search_filters_by_artist_title_version_and_duration() {
        let list = [
            Record {
                song_title: Some("EmoLove (Live)".into()),
                artist_name: Some("LuvFaygo!".into()),
                duration_seconds: Some(108.0),
                synced_lyrics: Some("[00:01.00] live".into()),
                ..Default::default()
            },
            Record {
                song_title: Some("EmoLove".into()),
                artist_name: Some("Other".into()),
                duration_seconds: Some(108.0),
                synced_lyrics: Some("[00:01.00] wrong artist".into()),
                ..Default::default()
            },
            Record {
                song_title: Some("EmoLove".into()),
                artist_name: Some("LuvFaygo!".into()),
                duration_seconds: Some(130.0),
                synced_lyrics: Some("[00:01.00] wrong duration".into()),
                ..Default::default()
            },
            Record {
                song_title: Some("EmoLove".into()),
                artist_name: Some("LuvFaygo!".into()),
                duration_seconds: Some(109.0),
                synced_lyrics: Some("[00:10.06] matched".into()),
                ..Default::default()
            },
        ];
        let found = pick_search(&list, &track("spotify", "sp1", "LuvFaygo!", "EmoLove", 108)).unwrap();
        assert_eq!(found.lines, vec![LyricLine::timed(10_060, "matched")]);
    }

    #[tokio::test]
    #[ignore = "ходит в сеть"]
    async fn live() {
        let client = super::super::client().unwrap();
        let lyrics = find(&client, &track("ytmusic", "98H2tQddrLY", "LuvFaygo!", "EmoLove", 108)).await.unwrap().unwrap();
        assert_eq!(lyrics.source, "SimpMusic");
        assert!(lyrics.lines.len() > 10 && lyrics.lines.iter().all(|l| l.at_ms.is_some()));
    }
}
