//! Тексты из KuGou (`https://lyrics.kugou.com`).
//! Наружу уходят только название, исполнитель и длина трека.

use super::{DRIFT_SECS, clean_title, plain, synced, versions};
use kamerton_core::{LyricLine, Lyrics, Track};
use serde::{Deserialize, de::DeserializeOwned};
use std::time::Duration;

const HOST: &str = "https://lyrics.kugou.com";
const SOURCE: &str = "KuGou";
const PATIENCE: Duration = Duration::from_secs(6);
/// Сколько подходящих кандидатов пробуем скачать.
const TRIES: usize = 3;
/// Начала служебных строк в LRC KuGou.
const CREDITS: [&str; 16] = [
    "作词",
    "作曲",
    "编曲",
    "制作人",
    "监制",
    "混音",
    "录音",
    "母带",
    "和声",
    "吉他",
    "出品",
    "发行",
    "lyrics by",
    "composed by",
    "written by",
    "produced by",
];
const NO_WORDS: &str = "纯音乐";

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SearchResponse {
    candidates: Vec<Candidate>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Candidate {
    id: String,
    accesskey: String,
    song: String,
    singer: String,
    duration: u64,
    score: u32,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct DownloadResponse {
    content: Option<String>,
}

pub async fn find(client: &reqwest::Client, track: &Track) -> Option<Lyrics> {
    let answer = tokio::time::timeout(PATIENCE, search(client, track)).await;
    answer.inspect_err(|_| tracing::warn!("KuGou не ответил вовремя")).ok()?
}

async fn search(client: &reqwest::Client, track: &Track) -> Option<Lyrics> {
    let artist = track.artists.first()?;
    let keyword = format!("{} - {}", artist.name, clean_title(&track.title));
    let duration = track.duration_ms.map(|d| d.to_string());
    let mut params = vec![("ver", "1"), ("man", "yes"), ("client", "pc"), ("keyword", keyword.as_str())];
    if let Some(dur) = duration.as_deref() {
        params.push(("duration", dur));
    }
    let found: SearchResponse = get(client, "search", &params).await?;
    let mut fallback = None;
    for candidate in fitting(&found.candidates, track).into_iter().take(TRIES) {
        let Some(dl) = get::<DownloadResponse>(
            client,
            "download",
            &[
                ("ver", "1"),
                ("client", "pc"),
                ("id", candidate.id.as_str()),
                ("accesskey", candidate.accesskey.as_str()),
                ("fmt", "lrc"),
                ("charset", "utf8"),
            ],
        )
        .await
        else {
            continue;
        };
        let Some(encoded) = dl.content.filter(|s| !s.is_empty()) else { continue };
        let Some(raw) = decode_base64(&encoded).and_then(|bytes| String::from_utf8(bytes).ok()) else { continue };
        let text = raw.trim_start_matches('\u{feff}');
        let lines = lines(text);
        if lines.is_empty() {
            continue;
        }
        let timed = lines[0].at_ms.is_some();
        let lyrics = Lyrics { lines, source: SOURCE.into() };
        if timed {
            return Some(lyrics);
        }
        fallback.get_or_insert(lyrics);
    }
    fallback
}

async fn get<T: DeserializeOwned>(client: &reqwest::Client, method: &str, params: &[(&str, &str)]) -> Option<T> {
    let url = reqwest::Url::parse_with_params(&format!("{HOST}/{method}"), params).ok()?;
    let answer = client.get(url).send().await.and_then(reqwest::Response::error_for_status);
    let body = answer.map_err(|e| tracing::warn!("KuGou недоступен: {}", e.without_url())).ok()?.bytes().await.ok()?;
    serde_json::from_slice(&body).map_err(|e| tracing::warn!("непонятный ответ KuGou: {e}")).ok()
}

fn fitting<'a>(candidates: &'a [Candidate], track: &Track) -> Vec<&'a Candidate> {
    let Some(artist) = track.artists.first().map(|a| plain(&a.name)).filter(|a| !a.is_empty()) else {
        return Vec::new();
    };
    let title = plain(clean_title(&track.title));
    let want_versions = versions(&track.title);
    let length = track.duration_ms;

    let mut fit: Vec<_> = candidates
        .iter()
        .filter(|c| !c.id.is_empty() && !c.accesskey.is_empty())
        .filter(|c| match length {
            Some(len) if c.duration > 0 => c.duration.abs_diff(len) as f64 <= DRIFT_SECS * 1000.0,
            _ => true,
        })
        .filter(|c| plain(clean_title(&c.song)) == title && versions(&c.song) == want_versions)
        .filter(|c| {
            let singer = plain(&c.singer);
            !singer.is_empty() && (singer.contains(&artist) || artist.contains(&singer))
        })
        .collect();
    fit.sort_by_key(|c| (length.map_or(0, |len| c.duration.abs_diff(len)), std::cmp::Reverse(c.score)));
    fit
}

fn lines(text: &str) -> Vec<LyricLine> {
    let mut lines = synced(text);
    if lines.is_empty() {
        lines = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(LyricLine::plain).collect();
    }
    lines.retain(|l| !service_line(&l.text));
    // Одни отметки проигрышей — это не текст.
    if lines.iter().all(|l| l.text.is_empty()) {
        lines.clear();
    }
    if lines.iter().any(|l| l.text.contains(NO_WORDS)) {
        lines.clear();
    }
    lines
}

fn service_line(text: &str) -> bool {
    let lower = text.to_lowercase();
    text.starts_with('[') || (text.contains([':', '：']) && CREDITS.iter().any(|c| lower.starts_with(c)))
}

/// Минимальный декодер стандартного Base64 (без внешних зависимостей).
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for byte in input.bytes() {
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::{ArtistRef, Artwork, Kind, MediaId};

    fn track(artist: &str, title: &str, secs: u64) -> Track {
        Track {
            id: MediaId::new("ytmusic", Kind::Track, "1"),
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

    fn cand(id: &str, singer: &str, song: &str, secs: u64, score: u32) -> Candidate {
        Candidate { id: id.into(), accesskey: "KEY".into(), song: song.into(), singer: singer.into(), duration: secs * 1000, score }
    }

    #[test]
    fn decodes_base64_and_filters_credits() {
        // "[00:00.09]Lyrics by：Freddie\r\n[00:12.50]Is this the real life?"
        let b64 = "WzAwOjAwLjA5XUx5cmljcyBiee+8mkZyZWRkaWUNCgpbMDA6MTIuNTBdSXMgdGhpcyB0aGUgcmVhbCBsaWZlPw==";
        let decoded = String::from_utf8(decode_base64(b64).unwrap()).unwrap();
        let got = lines(&decoded);
        assert_eq!(got, vec![LyricLine::timed(12_500, "Is this the real life?")]);
    }

    #[test]
    fn fits_matching_candidates_by_duration_and_score() {
        let list = [
            cand("1", "Other", "Bohemian Rhapsody", 354, 100),
            cand("2", "Queen", "Bohemian Rhapsody (Live)", 354, 100),
            cand("3", "Queen", "Bohemian Rhapsody", 356, 80),
            cand("4", "Queen", "Bohemian Rhapsody (波西米亚狂想曲)", 354, 60),
            cand("5", "Queen", "Bohemian Rhapsody", 354, 95),
        ];
        let ids: Vec<_> = fitting(&list, &track("Queen", "Bohemian Rhapsody - Remastered 2011", 354))
            .into_iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, ["5", "4", "3"]);
    }
}
