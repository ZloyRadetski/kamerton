//! Внешние источники текстов: LRCLIB, SimpMusic, Karalyr, KuGou, NetEase.
//! Наружу уходят только название, исполнитель, альбом, длина трека (и YouTube videoId для SimpMusic).

mod karalyr;
mod kugou;
mod lyricsfile;
mod netease;
mod simpmusic;

use crate::controller::{LyricsFinder, prefs::LyricsProvider};
use kamerton_core::{Error, LyricLine, LyricWord, Lyrics, Result, Track};
use serde::Deserialize;
use std::sync::Arc;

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
    has_word_sync: bool,
    /// Метки слов LRCLIB отдаёт только здесь: в `synced_lyrics` остаются строки.
    lyricsfile: Option<String>,
}

pub(crate) fn client() -> Option<reqwest::Client> {
    crate::shared_http()
}

pub fn finder() -> Option<LyricsFinder> {
    let client = client()?;
    Some(Arc::new(move |track, provider| {
        let client = client.clone();
        Box::pin(async move {
            match provider {
                LyricsProvider::Service => Ok(None),
                LyricsProvider::Lrclib => find(&client, &track).await,
                LyricsProvider::Simpmusic => simpmusic::find(&client, &track).await,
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

pub fn word_timed(lyrics: &Lyrics) -> bool {
    timed(lyrics) && lyrics.lines.iter().any(|l| !l.words.is_empty())
}

/// Второй текст берём, только если он выше по классу синхронизации: пословный > построчный > обычный.
pub(super) fn better(first: Option<Lyrics>, second: Option<Lyrics>) -> Option<Lyrics> {
    let rank = |l: &Lyrics| if word_timed(l) { 2 } else if timed(l) { 1 } else { 0 };
    match (first, second) {
        (Some(first), Some(second)) if rank(&second) > rank(&first) => Some(second),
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
    let mut exact = None;
    if let Some(record) = get::<Record>(client, "get", &params).await? {
        if record.instrumental {
            return Ok(None);
        }
        exact = lyrics(&record);
        if exact.as_ref().is_some_and(word_timed) {
            return Ok(exact);
        }
    }
    // По словам может быть размечена другая запись того же трека.
    let params = [("artist_name", artist.name.as_str()), ("track_name", clean_title(&track.title))];
    let list: Vec<Record> = match get(client, "search", &params).await {
        Ok(list) => list.unwrap_or_default(),
        Err(error) if exact.is_none() => return Err(error),
        Err(_) => Vec::new(),
    };
    Ok(better(exact, pick(&list, &artist.name, secs)))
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

/// Лучшая запись того же исполнителя и той же длины: сначала со временем слов, потом строк, потом ближе по длине.
fn pick(list: &[Record], artist: &str, secs: f64) -> Option<Lyrics> {
    let artist = artist.to_lowercase();
    let mut fit: Vec<_> = list
        .iter()
        .filter(|r| !r.instrumental && (r.duration - secs).abs() <= DRIFT_SECS && r.artist_name.to_lowercase().contains(&artist))
        .collect();
    fit.sort_by(|a, b| {
        let rank = |r: &Record| (!r.has_word_sync, r.synced_lyrics.is_none(), (r.duration - secs).abs());
        rank(a).partial_cmp(&rank(b)).unwrap_or(std::cmp::Ordering::Equal)
    });
    fit.into_iter().find_map(lyrics)
}

fn lyrics(record: &Record) -> Option<Lyrics> {
    let worded = record.lyricsfile.as_deref().map(lyricsfile::parse).unwrap_or_default();
    if worded.iter().any(|l| !l.words.is_empty()) {
        return Some(Lyrics { lines: worded, source: SOURCE.into() });
    }
    let mut lines = record.synced_lyrics.as_deref().map(synced).unwrap_or_default();
    if lines.is_empty() {
        let plain = record.plain_lyrics.as_deref().unwrap_or_default();
        lines = plain.lines().map(str::trim).filter(|l| !l.is_empty()).map(LyricLine::plain).collect();
    }
    (!lines.is_empty()).then(|| Lyrics { lines, source: SOURCE.into() })
}

/// Строки вида `[01:02.34] текст` и расширенный LRC с пословными метками `<01:02.34>`.
/// Меток у строки бывает несколько.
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
        if times.is_empty() {
            continue;
        }
        let first_at = times[0];
        let (cleaned, base_words) = parse_enhanced_line(rest, first_at);
        for at in times {
            let words = if base_words.is_empty() {
                Vec::new()
            } else if at == first_at {
                base_words.clone()
            } else {
                let delta = at as i64 - first_at as i64;
                base_words
                    .iter()
                    .map(|w| LyricWord {
                        at_ms: w.at_ms.saturating_add_signed(delta),
                        end_ms: w.end_ms.map(|e| e.saturating_add_signed(delta)),
                        text: w.text.clone(),
                        join_next: w.join_next,
                    })
                    .collect()
            };
            lines.push(LyricLine { at_ms: Some(at), text: cleaned.clone(), words });
        }
    }
    // Пустые строки отмечают начало проигрыша, но без слов это не текст.
    if lines.iter().all(|l| l.text.is_empty()) {
        return Vec::new();
    }
    lines.sort_by_key(|l| l.at_ms);
    finalize_word_timings(&mut lines);
    lines
}

/// Проигрыш короче этого точками не показываем.
const PAUSE_MS: u64 = 6_000;

/// Оставляет в тексте со временем по одной пустой строке на каждый долгий проигрыш:
/// на её месте плеер показывает точки. Повторный вызов ничего не меняет.
pub fn mark_pauses(lyrics: &mut Lyrics) {
    if lyrics.lines.iter().any(|l| l.at_ms.is_none()) {
        return;
    }
    let mut lines = Vec::with_capacity(lyrics.lines.len() + 4);
    // С какой миллисекунды не поют; `None` — конец строки неизвестен.
    let mut quiet = Some(0);
    for line in std::mem::take(&mut lyrics.lines) {
        let at = line.at_ms.unwrap_or_default();
        if matches!(line.text.trim(), "" | "♪") {
            quiet.get_or_insert(at);
            continue;
        }
        if let Some(from) = quiet.filter(|&from| at.saturating_sub(from) >= PAUSE_MS) {
            lines.push(LyricLine::timed(from, ""));
        }
        quiet = line.words.last().map(|w| w.end_ms.unwrap_or(w.at_ms + 500));
        lines.push(line);
    }
    lyrics.lines = lines;
}

/// Разбирает тело строки расширенного LRC с пословными метками `<00:12.34>`.
/// Если пословных меток нет, возвращает очищенный текст и пустой список слов.
pub(super) fn parse_enhanced_line(rest: &str, line_at_ms: u64) -> (String, Vec<LyricWord>) {
    let mut chunks: Vec<(u64, Option<u64>, String)> = Vec::new();
    let mut found_tag = false;
    let mut cur_time: Option<u64> = None;
    let mut buf = String::new();
    let mut cursor = rest;

    while let Some(start) = cursor.find('<') {
        buf.push_str(&cursor[..start]);
        let after = &cursor[start + 1..];
        if let Some(end) = after.find('>')
            && let Some(tag_ms) = time(&after[..end])
        {
            if !found_tag {
                if !buf.trim().is_empty() {
                    chunks.push((line_at_ms, Some(tag_ms), std::mem::take(&mut buf)));
                } else {
                    buf.clear();
                }
                found_tag = true;
            } else if let Some(prev_time) = cur_time {
                chunks.push((prev_time, Some(tag_ms), std::mem::take(&mut buf)));
            }
            cur_time = Some(tag_ms);
            cursor = &after[end + 1..];
            continue;
        }
        buf.push('<');
        cursor = after;
    }
    buf.push_str(cursor);

    if !found_tag {
        let cleaned = buf.split_whitespace().collect::<Vec<_>>().join(" ");
        return (cleaned, Vec::new());
    }
    if let Some(prev_time) = cur_time {
        chunks.push((prev_time, None, buf));
    }
    let words = build_words(&chunks);
    let cleaned = join_words(&words);
    (cleaned, words)
}

pub(super) fn build_words(chunks: &[(u64, Option<u64>, String)]) -> Vec<LyricWord> {
    let mut words: Vec<LyricWord> = Vec::new();
    let mut pending_space = true;

    for (idx, (at_ms, explicit_end, raw)) in chunks.iter().enumerate() {
        let at_ms = *at_ms;
        let next_at = chunks.get(idx + 1).map(|c| c.0).filter(|&n| n > at_ms);
        let chunk_end = explicit_end.filter(|&e| e > at_ms).or(next_at);

        let has_leading_space = raw.chars().next().is_some_and(char::is_whitespace);
        let has_trailing_space = raw.chars().last().is_some_and(char::is_whitespace);
        let trimmed = raw.trim();

        if trimmed.is_empty() {
            if let Some(prev) = words.last_mut()
                && prev.end_ms.is_none()
                && at_ms > prev.at_ms
            {
                prev.end_ms = Some(at_ms);
            }
            if !raw.is_empty() {
                pending_space = true;
            }
            continue;
        }

        let pieces: Vec<&str> = trimmed.split_whitespace().collect();
        if pieces.len() == 1 {
            let piece = pieces[0];
            let attached = !has_leading_space && !pending_space;
            let piece_cjk = has_cjk(piece);
            if attached
                && let Some(prev) = words.last_mut()
                && !has_cjk(&prev.text)
                && !piece_cjk
            {
                prev.text.push_str(piece);
                prev.end_ms = chunk_end;
            } else {
                if attached && let Some(prev) = words.last_mut() {
                    prev.join_next = true;
                }
                words.push(LyricWord { at_ms, end_ms: chunk_end, text: piece.into(), join_next: false });
            }
        } else {
            // Несколько слов под одной меткой: делим длительность пропорционально числу символов.
            let total_chars: usize = pieces.iter().map(|p| p.chars().count().max(1)).sum();
            let total_dur = chunk_end.map_or((total_chars as u64 * 85).clamp(240, 2400), |e| e.saturating_sub(at_ms));
            let mut offset_chars = 0usize;
            for (p_idx, piece) in pieces.iter().enumerate() {
                let len = piece.chars().count().max(1);
                let start = at_ms + total_dur * offset_chars as u64 / total_chars as u64;
                offset_chars += len;
                let end = if p_idx + 1 == pieces.len() {
                    chunk_end.unwrap_or(at_ms + total_dur)
                } else {
                    at_ms + total_dur * offset_chars as u64 / total_chars as u64
                };
                words.push(LyricWord { at_ms: start, end_ms: Some(end.max(start + 60)), text: (*piece).into(), join_next: false });
            }
        }
        pending_space = has_trailing_space;
    }
    words
}

pub(super) fn join_words(words: &[LyricWord]) -> String {
    let mut out = String::new();
    for (i, w) in words.iter().enumerate() {
        out.push_str(&w.text);
        if i + 1 < words.len() && !w.join_next {
            out.push(' ');
        }
    }
    out
}

pub(super) fn finalize_word_timings(lines: &mut [LyricLine]) {
    let next_starts: Vec<Option<u64>> = (0..lines.len()).map(|i| lines.get(i + 1).and_then(|l| l.at_ms)).collect();
    for (line, next_line_at) in lines.iter_mut().zip(next_starts) {
        if line.words.is_empty() {
            continue;
        }
        let len = line.words.len();
        if let Some(first_at) = line.words.first().map(|w| w.at_ms)
            && line.at_ms.is_none_or(|at| first_at < at)
        {
            line.at_ms = Some(first_at);
        }
        for j in 0..len {
            let at = line.words[j].at_ms;
            let next_word_at = line.words.get(j + 1).map(|w| w.at_ms).filter(|&n| n > at);
            let mut end = match line.words[j].end_ms.filter(|&e| e > at) {
                Some(e) => e,
                None => {
                    if let Some(nw) = next_word_at {
                        nw
                    } else {
                        let natural = at + (line.words[j].text.chars().count() as u64 * 90).clamp(350, 1200);
                        match next_line_at.filter(|&nl| nl > at) {
                            Some(nl) if nl - at <= 3000 => nl,
                            Some(nl) => natural.min(nl),
                            None => natural,
                        }
                    }
                }
            };
            if let Some(nw) = next_word_at {
                end = end.min(nw);
            }
            if let Some(nl) = next_line_at.filter(|&nl| nl > at) {
                end = end.min(nl);
            }
            let min_end = next_line_at.filter(|&nl| nl > at).map_or(at + 80, |nl| nl.min(at + 80));
            line.words[j].end_ms = Some(end.max(min_end));
        }
    }
}

/// Разбивает пословную строку на визуальные ряды под заданную ширину и кегль шрифта Onest Bold.
/// Возвращает текст с явными `\n` на тех же границах переноса и ряды слов `(слово, пробел_после, at_ms, end_ms)`.
pub fn wrap_words(
    line: &LyricLine,
    max_width_px: f32,
    font_size_px: f32,
    want_rows: bool,
) -> (String, Vec<Vec<(String, bool, i32, i32)>>) {
    if line.words.is_empty() || max_width_px <= 0.0 || font_size_px <= 0.0 {
        return (line.text.clone(), Vec::new());
    }
    let usable = max_width_px.max(font_size_px * 3.0);
    let space_w = estimate_word_width(" ", font_size_px);

    let mut rows_idx: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut cur_w = 0.0f32;

    for (idx, word) in line.words.iter().enumerate() {
        let w = estimate_word_width(&word.text, font_size_px);
        let gap = if let Some(&prev) = cur.last()
            && !line.words[prev].join_next
        {
            space_w
        } else {
            0.0
        };
        if !cur.is_empty() && cur_w + gap + w > usable {
            rows_idx.push(std::mem::take(&mut cur));
            cur.push(idx);
            cur_w = w;
        } else {
            cur.push(idx);
            cur_w += gap + w;
        }
    }
    if !cur.is_empty() {
        rows_idx.push(cur);
    }

    let mut wrapped_text = String::with_capacity(line.text.len() + rows_idx.len());
    let mut rows = if want_rows { Vec::with_capacity(rows_idx.len()) } else { Vec::new() };
    for (r_idx, row) in rows_idx.iter().enumerate() {
        if r_idx > 0 {
            wrapped_text.push('\n');
        }
        let mut out_row = if want_rows { Vec::with_capacity(row.len()) } else { Vec::new() };
        for (pos, &w_idx) in row.iter().enumerate() {
            let word = &line.words[w_idx];
            let add_space = pos + 1 < row.len() && !word.join_next;
            wrapped_text.push_str(&word.text);
            if add_space {
                wrapped_text.push(' ');
            }
            if want_rows {
                let at = word.at_ms.min(i32::MAX as u64) as i32;
                let end = word.end_ms.unwrap_or(word.at_ms + 300).max(word.at_ms + 80).min(i32::MAX as u64) as i32;
                out_row.push((word.text.clone(), add_space, at, end));
            }
        }
        if want_rows {
            rows.push(out_row);
        }
    }
    (wrapped_text, rows)
}

/// Оценка ширины слова в Onest Bold (weight 700, letter-spacing -0.01em) с небольшим запасом,
/// чтобы ряд никогда не выходил за правый край контейнера.
fn estimate_word_width(text: &str, font_size_px: f32) -> f32 {
    let units: f32 = text.chars().map(char_advance_units).sum();
    units * (font_size_px / 1000.0) * 1.10
}

fn char_advance_units(c: char) -> f32 {
    match c {
        ' ' => 270.0,
        'i' | 'l' | 'I' | 'і' | 'ї' | '\'' | '.' | ',' | '!' | ':' | ';' | '|' => 270.0,
        'j' | '(' | ')' => 310.0,
        '"' | '1' | 'f' | 'r' | 't' => 375.0,
        '-' | 'г' | 'т' => 465.0,
        's' | 'z' | 'k' | 'v' | 'x' | '?' | 'з' | 'к' | 'х' | 'ч' | 'ь' | 'я' | 'в' | 'у' | 'э' | 'а' | 'c' | 'a' | 'с' => 545.0,
        'e' | 'o' | 'n' | 'u' | 'b' | 'd' | 'g' | 'h' | 'p' | 'q' | 'y' | '0'..='9' | 'б' | 'д' | 'е' | 'ё' | 'и' | 'й' | 'л' | 'н'
        | 'о' | 'п' | 'р' | 'ц' | 'ъ' | 'E' | 'F' | 'L' | 'T' | 'Г' | 'Т' => 605.0,
        'm' | 'w' | 'M' | 'ж' | 'ш' | 'щ' | 'ю' | 'Ж' | 'М' | 'Ф' => 845.0,
        'W' | 'Ш' | 'Щ' | 'Ю' => 985.0,
        'A'..='Z' | 'А'..='Я' | 'Ё' | 'ы' | 'м' | 'ф' => 720.0,
        c if (c as u32) >= 0x2E80 => 1020.0,
        _ => 620.0,
    }
}

fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0x3040..=0x30FF // Hiragana & Katakana
            | 0x3400..=0x4DBF // CJK Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF
        )
    })
}

pub(super) fn time(mark: &str) -> Option<u64> {
    let (minutes, seconds) = mark.split_once(':')?;
    let minutes: u64 = minutes.parse().ok()?;
    let seconds: f64 = seconds.parse().ok()?;
    (seconds.is_finite() && (0.0..60.0).contains(&seconds) && minutes < 6000).then(|| minutes * 60_000 + (seconds * 1000.0).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_long_pauses_once() {
        let mut lyrics = Lyrics { lines: synced("[00:08.00]a\n[00:10.00]\n[00:12.00]b\n[00:14.00]\n[00:30.00]c\n[00:50.00]"), source: "t".into() };
        mark_pauses(&mut lyrics);
        let got: Vec<(u64, &str)> = lyrics.lines.iter().map(|l| (l.at_ms.unwrap(), l.text.as_str())).collect();
        // Вступление и долгий проигрыш отмечены, короткая пауза и хвост — нет.
        assert_eq!(got, [(0, ""), (8_000, "a"), (12_000, "b"), (14_000, ""), (30_000, "c")]);
        let once = lyrics.lines.clone();
        mark_pauses(&mut lyrics);
        assert_eq!(lyrics.lines, once);
        assert!(synced("[00:01.00]\n[00:09.00]").is_empty());
    }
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
        assert_eq!(got, [(12_500, "Раз"), (15_000, "Припев [эй]"), (20_000, ""), (62_030, "Припев [эй]")]);
    }

    #[test]
    fn timed_lyrics_win() {
        let text = |source: &str, at_ms| Lyrics {
            lines: vec![LyricLine { at_ms, text: "а".into(), words: Vec::new() }],
            source: source.into(),
        };
        let word_text = |source: &str| Lyrics {
            lines: vec![LyricLine {
                at_ms: Some(1),
                text: "а".into(),
                words: vec![LyricWord { at_ms: 1, end_ms: Some(500), text: "а".into(), join_next: false }],
            }],
            source: source.into(),
        };
        let source = |l: Option<Lyrics>| l.unwrap().source;
        assert_eq!(source(better(Some(text("1", None)), Some(text("2", Some(1))))), "2");
        assert_eq!(source(better(Some(text("1", Some(1))), Some(word_text("3")))), "3");
        assert_eq!(source(better(Some(word_text("3")), Some(text("2", Some(1))))), "3");
        assert_eq!(source(better(Some(text("1", None)), Some(text("2", None)))), "1");
        assert_eq!(source(better(None, Some(text("2", None)))), "2");
        assert!(better(None, None).is_none());
    }

    #[test]
    fn enhanced_lrc_keeps_word_timings_and_merges_syllables() {
        let lines = synced("[00:10.06] <00:10.06>Hel<00:10.30>lo <00:10.60>world <00:11.20>\n[00:12.00] <00:12.00>你<00:12.30>好");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Hello world");
        assert_eq!(
            lines[0].words,
            vec![
                LyricWord { at_ms: 10_060, end_ms: Some(10_600), text: "Hello".into(), join_next: false },
                LyricWord { at_ms: 10_600, end_ms: Some(11_200), text: "world".into(), join_next: false },
            ]
        );
        assert_eq!(lines[1].text, "你好");
        assert_eq!(
            lines[1].words,
            vec![
                LyricWord { at_ms: 12_000, end_ms: Some(12_300), text: "你".into(), join_next: true },
                LyricWord { at_ms: 12_300, end_ms: Some(12_650), text: "好".into(), join_next: false },
            ]
        );
    }

    #[test]
    fn wraps_words_consistently_with_text() {
        let lines = synced("[00:10.00] <00:10.00> Да <00:10.20> я <00:10.40> ношу <00:10.70> на <00:10.90> себе <00:11.20> чёлку <00:11.60> эмо <00:11.90> готы <00:12.30> два <00:12.60> ноль <00:13.00>");
        let (text, rows) = wrap_words(&lines[0], 260.0, 21.0, true);
        assert!(rows.len() >= 2, "должно перенестись: {text:?}");
        let rebuilt: String = rows
            .iter()
            .map(|r| {
                r.iter()
                    .map(|(t, space, _, _)| if *space { format!("{t} ") } else { t.clone() })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(text, rebuilt);
        // Без want_rows текст должен совпадать 1 в 1.
        let (text_only, empty_rows) = wrap_words(&lines[0], 260.0, 21.0, false);
        assert_eq!(text_only, text);
        assert!(empty_rows.is_empty());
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

    #[test]
    fn word_timings_from_lyricsfile_win() {
        let mut worded = record("Band", 202.0, Some("[00:01.00] слова"));
        worded.has_word_sync = true;
        worded.lyricsfile = Some("lines:\n- text: слова\n  start_ms: 1000\n  words:\n  - {text: слова, start_ms: 1000}".into());
        let list = [record("Band", 200.0, Some("[00:01.00] только строки")), worded];
        assert!(word_timed(&pick(&list, "Band", 200.0).unwrap()));
        // Файл без меток слов не подменяет обычный разбор.
        let mut lines_only = record("Band", 200.0, Some("[00:01.00] строка"));
        lines_only.lyricsfile = Some("lines:\n- text: другая\n  start_ms: 1000".into());
        assert_eq!(lyrics(&lines_only).unwrap().lines[0].text, "строка");
    }

    #[tokio::test]
    #[ignore = "ходит в сеть"]
    async fn live_word_sync() {
        let track = Track {
            id: MediaId::new("x", Kind::Track, "2"),
            title: "EmoLove".into(),
            artists: vec![ArtistRef { name: "LuvFaygo!".into(), id: None }],
            album: Some("EmoLove".into()),
            album_id: None,
            duration_ms: Some(109_000),
            added_at: None,
            plays: None,
            artwork: Artwork::default(),
            url: None,
        };
        let lyrics = finder().unwrap()(track, LyricsProvider::Lrclib).await.unwrap().unwrap();
        println!("строк {}, первая: {:?}", lyrics.lines.len(), lyrics.lines.first());
        assert!(word_timed(&lyrics));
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
