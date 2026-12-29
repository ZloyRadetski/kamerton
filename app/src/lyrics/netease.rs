//! Тексты из NetEase Cloud Music, когда в LRCLIB их нет. API неофициальный, поэтому любой сбой — просто «не нашлось».
//! Наружу уходят только название и исполнитель, без аккаунта и cookies.

use super::{DRIFT_SECS, clean_title, synced};
use kamerton_core::{LyricLine, Lyrics, Track};
use serde::{Deserialize, de::DeserializeOwned};
use std::time::Duration;

const HOST: &str = "https://music.163.com/api";
const SOURCE: &str = "NetEase";
/// На поиск и сам текст вместе.
const PATIENCE: Duration = Duration::from_secs(4);
/// У скольких подходящих записей смотреть текст.
const TRIES: usize = 3;
/// Пометки другой версии песни: её текст может не совпасть по времени.
const VERSIONS: [&str; 10] = ["live", "remix", "cover", "acoustic", "karaoke", "instrumental", "demo", "концерт", "ремикс", "кавер"];
/// Начала служебных строк: слова, музыка, аранжировка, продюсер и прочие авторы.
const CREDITS: [&str; 12] = ["作词", "作曲", "编曲", "制作人", "监制", "混音", "录音", "母带", "和声", "吉他", "出品", "发行"];
/// «Чистая музыка, наслаждайтесь» — так отмечают песни без слов.
const NO_WORDS: &str = "纯音乐";

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Found {
    result: Songs,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Songs {
    songs: Vec<Song>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Song {
    id: u64,
    name: String,
    duration: u64,
    artists: Vec<Named>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Named {
    name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Words {
    lrc: Option<Lrc>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Lrc {
    lyric: Option<String>,
}

pub async fn find(client: &reqwest::Client, track: &Track) -> Option<Lyrics> {
    let answer = tokio::time::timeout(PATIENCE, search(client, track)).await;
    answer.inspect_err(|_| tracing::warn!("NetEase не ответил вовремя")).ok()?
}

async fn search(client: &reqwest::Client, track: &Track) -> Option<Lyrics> {
    let artist = track.artists.first()?;
    let query = format!("{} {}", artist.name, clean_title(&track.title));
    let found: Found = get(client, "search/get", &[("s", &query), ("type", "1"), ("limit", "20")]).await?;
    let mut plain = None;
    for song in fitting(&found.result.songs, track).into_iter().take(TRIES) {
        let id = song.id.to_string();
        let Some(words) = get::<Words>(client, "song/lyric", &[("id", &id), ("lv", "-1")]).await else { continue };
        let lines = lines(&words.lrc.and_then(|l| l.lyric).unwrap_or_default());
        if lines.is_empty() {
            continue;
        }
        let timed = lines[0].at_ms.is_some();
        let lyrics = Lyrics { lines, source: SOURCE.into() };
        if timed {
            return Some(lyrics);
        }
        plain.get_or_insert(lyrics);
    }
    plain
}

async fn get<T: DeserializeOwned>(client: &reqwest::Client, method: &str, params: &[(&str, &str)]) -> Option<T> {
    let url = reqwest::Url::parse_with_params(&format!("{HOST}/{method}"), params).ok()?;
    let answer = client.get(url).send().await.and_then(reqwest::Response::error_for_status);
    // Адрес с названием песни в журнал не пишем.
    let body = answer.map_err(|e| tracing::warn!("NetEase недоступен: {}", e.without_url())).ok()?.bytes().await.ok()?;
    serde_json::from_slice(&body).map_err(|e| tracing::warn!("непонятный ответ NetEase: {e}")).ok()
}

/// Записи той же песни того же исполнителя, ближайшие по длине первыми.
fn fitting<'a>(songs: &'a [Song], track: &Track) -> Vec<&'a Song> {
    let (Some(artist), Some(length)) = (track.artists.first().map(|a| plain(&a.name)), track.duration_ms) else { return Vec::new() };
    let title = plain(clean_title(&track.title));
    let drift = |s: &Song| s.duration.abs_diff(length);
    let mut fit: Vec<_> = songs
        .iter()
        .filter(|s| drift(s) as f64 <= DRIFT_SECS * 1000.0)
        .filter(|s| plain(clean_title(&s.name)) == title && versions(&s.name) == versions(&track.title))
        .filter(|s| s.artists.iter().any(|a| plain(&a.name) == artist))
        .collect();
    fit.sort_by_key(|s| drift(s));
    fit
}

/// Только буквы и цифры в нижнем регистре: знаки и пробелы везде расставляют по-разному.
fn plain(text: &str) -> String {
    text.to_lowercase().replace('ё', "е").chars().filter(|c| c.is_alphanumeric()).collect()
}

fn versions(title: &str) -> Vec<&'static str> {
    // Пометка бывает только в хвосте: песня может и сама называться «Live and Let Die».
    let tail = title[clean_title(title).len()..].to_lowercase();
    VERSIONS.into_iter().filter(|v| tail.contains(v)).collect()
}

fn lines(text: &str) -> Vec<LyricLine> {
    let mut lines = synced(text);
    if lines.is_empty() {
        lines = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| LyricLine { at_ms: None, text: l.into() }).collect();
    }
    lines.retain(|l| !service_line(&l.text));
    if lines.iter().any(|l| l.text.contains(NO_WORDS)) {
        lines.clear();
    }
    lines
}

fn service_line(text: &str) -> bool {
    text.starts_with("{\"") || text.starts_with('[') || (text.contains([':', '：']) && CREDITS.iter().any(|c| text.starts_with(c)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::{ArtistRef, Artwork, Kind, MediaId};

    fn track(artist: &str, title: &str, secs: u64) -> Track {
        Track {
            id: MediaId::new("x", Kind::Track, "1"),
            title: title.into(),
            artists: vec![ArtistRef { name: artist.into(), id: None }],
            album: None,
            album_id: None,
            duration_ms: Some(secs * 1000),
            added_at: None,
            artwork: Artwork::default(),
            url: None,
        }
    }

    fn song(id: u64, artist: &str, name: &str, secs: u64) -> Song {
        Song { id, name: name.into(), duration: secs * 1000, artists: vec![Named { name: artist.into() }] }
    }

    #[test]
    fn only_the_same_recording_fits() {
        let songs = [
            song(1, "Кино", "Группа крови (Live)", 284),
            song(2, "Другие", "Группа крови", 284),
            song(3, "Кино", "Группа крови", 300),
            song(4, "Кино", "Звезда", 284),
            song(5, "КИНО", "Группа крови", 286),
            song(6, "Кино", "Группа крови - Remastered", 284),
        ];
        let ids = |title: &str| fitting(&songs, &track("Кино", title, 284)).iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(ids("Группа крови"), [6, 5]);
        assert_eq!(ids("Группа крови - Live"), [1]);
    }

    #[test]
    fn credits_and_wordless_songs_are_dropped() {
        let text = "{\"t\":0,\"c\":[{\"tx\":\"作词: \"}]}\n[00:00.000] 作词 : Кино\n[00:15.307]\n[00:46.807]Тёплое место";
        assert_eq!(lines(text), [LyricLine { at_ms: Some(46_807), text: "Тёплое место".into() }]);
        assert!(lines("[00:00.000] 作曲 : X\n[00:05.00]纯音乐，请欣赏").is_empty());
        assert_eq!(lines("Раз\n\nДва").len(), 2);
    }

    #[test]
    fn answers() {
        let found: Found = serde_json::from_str(r#"{"result":{"songs":[{"id":7,"name":"A","duration":1,"artists":[{"name":"B"}]}]}}"#).unwrap();
        assert_eq!(found.result.songs[0].id, 7);
        assert!(serde_json::from_str::<Found>(r#"{"result":{},"code":200}"#).unwrap().result.songs.is_empty());
        assert!(serde_json::from_str::<Words>(r#"{"nolyric":true,"code":200}"#).unwrap().lrc.is_none());
    }

    #[tokio::test]
    #[ignore = "ходит в сеть"]
    async fn live() {
        let client = super::super::client().unwrap();
        let lyrics = find(&client, &track("Кино", "Группа крови", 284)).await.unwrap();
        assert!(lyrics.lines.len() > 10 && lyrics.lines.iter().all(|l| l.at_ms.is_some()));
    }
}
