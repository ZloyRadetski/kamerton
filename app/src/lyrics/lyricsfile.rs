//! Lyricsfile — формат LRCGET и LRCLIB с разметкой по словам: <https://github.com/tranxuanthang/lyricsfile>.

use super::{build_words, finalize_word_timings, join_words};
use kamerton_core::LyricLine;
use yaml_rust2::{Event, Yaml, YamlLoader, parser::Parser};

/// Настоящий текст песни в разы меньше и не вложен глубже.
const MAX_BYTES: usize = 512 * 1024;
const MAX_DEPTH: usize = 8;

/// Строки со временем и словами. Пусто, если файл непонятный.
/// `offset_ms` не применяем: в черновике формата его смысл ещё не определён.
pub(super) fn parse(text: &str) -> Vec<LyricLine> {
    if !safe(text) {
        return Vec::new();
    }
    let Ok(docs) = YamlLoader::load_from_str(text) else { return Vec::new() };
    let Some(list) = docs.first().and_then(|doc| doc["lines"].as_vec()) else { return Vec::new() };
    let mut lines: Vec<_> = list.iter().filter_map(line).collect();
    lines.sort_by_key(|l| l.at_ms);
    finalize_word_timings(&mut lines);
    lines
}

/// Тексты в базу добавляет кто угодно. Ссылками `*имя` и глубокой вложенностью можно положить
/// программу, а в тексте песни им взяться неоткуда.
fn safe(text: &str) -> bool {
    if text.len() > MAX_BYTES {
        return false;
    }
    let mut parser = Parser::new_from_str(text);
    let mut depth = 0;
    loop {
        match parser.next_token() {
            Ok((Event::SequenceStart(..) | Event::MappingStart(..), _)) if depth < MAX_DEPTH => depth += 1,
            Ok((Event::SequenceStart(..) | Event::MappingStart(..) | Event::Alias(_), _)) | Err(_) => return false,
            Ok((Event::SequenceEnd | Event::MappingEnd, _)) => depth -= 1,
            Ok((Event::StreamEnd, _)) => return true,
            Ok(_) => {}
        }
    }
}

fn line(item: &Yaml) -> Option<LyricLine> {
    let at = millis(&item["start_ms"])?;
    let chunks: Vec<_> = item["words"]
        .as_vec()
        .into_iter()
        .flatten()
        .filter_map(|word| Some((millis(&word["start_ms"])?, millis(&word["end_ms"]), word["text"].as_str()?.to_owned())))
        .collect();
    let words = build_words(&chunks);
    let text = if words.is_empty() { item["text"].as_str()?.trim().to_owned() } else { join_words(&words) };
    (!text.is_empty()).then_some(LyricLine { at_ms: Some(at), text, words })
}

fn millis(value: &Yaml) -> Option<u64> {
    value.as_i64().and_then(|v| u64::try_from(v).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_keep_their_timings_and_syllables_join() {
        let lines = parse(
            "version: '1.0'\nlines:\n- text: 'It''s karaoke'\n  start_ms: 1000\n  end_ms: 3000\n  words:\n  \
             - {text: 'It''s ', start_ms: 1000, end_ms: 1500}\n  - {text: kara, start_ms: 1500, end_ms: 2000}\n  \
             - {text: oke, start_ms: 2000, end_ms: 3000}\n- text: без слов\n  start_ms: 4000\nplain: |\n  It's karaoke\n",
        );
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0].at_ms, lines[0].text.as_str()), (Some(1000), "It's karaoke"));
        let words: Vec<_> = lines[0].words.iter().map(|w| (w.text.as_str(), w.at_ms, w.end_ms)).collect();
        assert_eq!(words, [("It's", 1000, Some(1500)), ("karaoke", 1500, Some(3000))]);
        assert!(lines[1].words.is_empty());
    }

    #[test]
    fn rejects_aliases_deep_nesting_and_garbage() {
        let line = "\n- {text: a, start_ms: 1}";
        assert_eq!(parse(&format!("lines:{line}")).len(), 1);
        assert!(parse(&format!("a: &a [x]\nb: *a\nlines:{line}")).is_empty());
        assert!(parse(&format!("a: {}{}\nlines:{line}", "[".repeat(1000), "]".repeat(1000))).is_empty());
        assert!(parse("lines: [").is_empty());
        assert!(parse("просто текст").is_empty());
    }
}
