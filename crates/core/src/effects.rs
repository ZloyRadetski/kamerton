//! Эффекты от слов в тексте песни: описания, поиск слов и расписание срабатываний.
//! Рисует эффекты приложение, здесь только то, что и когда сработает.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use rust_stemmers::{Algorithm, Stemmer};
use serde::Deserialize;

use crate::model::LyricLine;

/// Сколько живёт эффект.
pub const EFFECT_MS: u64 = 2400;
/// Один и тот же эффект не чаще.
const REPEAT_MS: u64 = 2000;
/// Сколько эффектов видно одновременно.
const AT_ONCE: usize = 2;

/// В порядке, в котором их показывают настройки.
const BUILTIN: [(Group, &str, &str); 26] = [
    (Group::Feelings, "love", include_str!("../effects/love.toml")),
    (Group::Feelings, "heart", include_str!("../effects/heart.toml")),
    (Group::Feelings, "kiss", include_str!("../effects/kiss.toml")),
    (Group::Feelings, "tears", include_str!("../effects/tears.toml")),
    (Group::Feelings, "broken", include_str!("../effects/broken.toml")),
    (Group::Feelings, "eyes", include_str!("../effects/eyes.toml")),
    (Group::Feelings, "dream", include_str!("../effects/dream.toml")),
    (Group::Feelings, "angel", include_str!("../effects/angel.toml")),
    (Group::Nature, "fire", include_str!("../effects/fire.toml")),
    (Group::Nature, "sea", include_str!("../effects/sea.toml")),
    (Group::Nature, "flowers", include_str!("../effects/flowers.toml")),
    (Group::Nature, "sun", include_str!("../effects/sun.toml")),
    (Group::Nature, "star", include_str!("../effects/star.toml")),
    (Group::Nature, "night", include_str!("../effects/night.toml")),
    (Group::Nature, "sky", include_str!("../effects/sky.toml")),
    (Group::Nature, "rain", include_str!("../effects/rain.toml")),
    (Group::Nature, "storm", include_str!("../effects/storm.toml")),
    (Group::Nature, "snow", include_str!("../effects/snow.toml")),
    (Group::Nature, "wind", include_str!("../effects/wind.toml")),
    (Group::Nature, "smoke", include_str!("../effects/smoke.toml")),
    (Group::Life, "music", include_str!("../effects/music.toml")),
    (Group::Life, "party", include_str!("../effects/party.toml")),
    (Group::Life, "money", include_str!("../effects/money.toml")),
    (Group::Life, "fly", include_str!("../effects/fly.toml")),
    (Group::Life, "time", include_str!("../effects/time.toml")),
    (Group::Life, "crown", include_str!("../effects/crown.toml")),
];

/// Раздел в настройках.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Group {
    Feelings,
    Nature,
    Life,
    /// Свои эффекты пользователя.
    #[default]
    Own,
}

impl Group {
    pub const ALL: [Self; 4] = [Self::Feelings, Self::Nature, Self::Life, Self::Own];
}

/// Как движутся частицы.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Motion {
    #[default]
    Burst,
    Beat,
    Flames,
    Night,
    Sparkle,
    Rain,
    Snow,
    Drip,
    Rays,
    Flutter,
    Flyby,
    Bubbles,
    Wave,
    Notes,
    Stamps,
    Lashes,
    Blooms,
    Gusts,
    Lightning,
    Clouds,
    Wings,
    Shatter,
    Clock,
    Confetti,
    Wisps,
    Crown,
}

type Words = BTreeMap<String, Vec<String>>;

#[derive(Deserialize)]
struct File {
    name: Name,
    motion: Motion,
    colors: Vec<String>,
    #[serde(default)]
    words: Words,
    #[serde(default)]
    forms: Words,
    #[serde(default)]
    skip: Words,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Name {
    One(String),
    ByLanguage(BTreeMap<String, String>),
}

#[derive(Debug, Clone)]
pub struct Effect {
    /// Имя файла без расширения.
    pub id: String,
    name: BTreeMap<String, String>,
    pub motion: Motion,
    pub colors: Vec<[u8; 3]>,
    pub group: Group,
    words: Words,
}

impl Effect {
    /// Название на языке интерфейса, а если такого нет — на английском или любом.
    pub fn name(&self, language: &str) -> &str {
        self.name.get(language).or_else(|| self.name.get("en")).or_else(|| self.name.values().next()).map_or(&self.id, String::as_str)
    }

    /// Несколько слов для примера: на языке интерфейса и английское.
    pub fn sample_words(&self, language: &str) -> String {
        let list = |language: &str| self.words.get(language).into_iter().flatten();
        let mut words: Vec<&String> =
            if language == "en" { list("en").take(3).collect() } else { list(language).take(2).chain(list("en").take(1)).collect() };
        if words.is_empty() {
            words = self.words.values().flatten().take(3).collect();
        }
        words.iter().map(|w| w.as_str()).collect::<Vec<_>>().join(", ")
    }
}

/// Найденное в строке слово: эффект и байты слова.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub effect: usize,
    pub range: Range<usize>,
}

/// Кусок строки, который поётся целиком: слово или слог.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub text: String,
    /// Следующий кусок пишется слитно.
    pub join_next: bool,
    pub at_ms: u64,
}

/// Одно срабатывание: где в тексте и когда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    pub effect: usize,
    pub line: usize,
    /// Первый кусок слова в [`units`] и сколько кусков оно занимает.
    pub first: usize,
    pub count: usize,
    pub at_ms: u64,
}

/// Строка по кускам: пословная — как пришла, построчная — по пробелам и вся в один момент.
pub fn units(line: &LyricLine) -> Vec<Unit> {
    if line.words.is_empty() {
        let at_ms = line.at_ms.unwrap_or_default();
        line.text.split_whitespace().map(|w| Unit { text: w.to_owned(), join_next: false, at_ms }).collect()
    } else {
        line.words.iter().map(|w| Unit { text: w.text.clone(), join_next: w.join_next, at_ms: w.at_ms }).collect()
    }
}

/// Все известные эффекты и слова, на которые они отзываются.
#[derive(Default)]
pub struct Matcher {
    effects: Vec<Effect>,
    exact: HashMap<String, usize>,
    skip: Vec<HashSet<String>>,
    /// Основы слов из пользовательских файлов, по языкам.
    stems: Vec<(Algorithm, HashMap<String, usize>)>,
    /// Иероглифы пишутся без пробелов: их ищем куском строки.
    substrings: Vec<(String, usize)>,
}

impl Matcher {
    /// Только встроенные эффекты.
    pub fn builtin() -> Self {
        Self::load(None).0
    }

    /// Встроенные эффекты и свои из папки `dir`; свой файл с тем же именем заменяет встроенный.
    /// Второе значение — что не удалось прочитать.
    pub fn load(dir: Option<&Path>) -> (Self, Vec<String>) {
        let mut errors = Vec::new();
        let mut own: BTreeMap<String, String> = BTreeMap::new();
        for entry in dir.and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "toml") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            match std::fs::read_to_string(&path) {
                Ok(text) => drop(own.insert(id.to_owned(), text)),
                Err(e) => errors.push(format!("{}: {e}", path.display())),
            }
        }

        let mut matcher = Self::default();
        for (group, id, text) in BUILTIN {
            // Испорченная замена не отнимает встроенный эффект.
            if let Some(replacement) = own.remove(id) {
                match matcher.add(group, id, &replacement, true) {
                    Ok(()) => continue,
                    Err(e) => errors.push(format!("{id}.toml: {e}")),
                }
            }
            if let Err(e) = matcher.add(group, id, text, false) {
                errors.push(format!("{id}: {e}"));
            }
        }
        // Свои идут после встроенных и потому перехватывают у них общие слова.
        for (id, text) in own {
            if let Err(e) = matcher.add(Group::Own, &id, &text, true) {
                errors.push(format!("{id}.toml: {e}"));
            }
        }
        (matcher, errors)
    }

    /// `own` — файл пользователя: к его словам подбираются формы по основе.
    fn add(&mut self, group: Group, id: &str, text: &str, own: bool) -> Result<(), String> {
        let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
        let colors = file.colors.iter().map(|c| parse_color(c)).collect::<Option<Vec<_>>>();
        let colors = colors.filter(|c| !c.is_empty()).ok_or("colors: нужны цвета вида #ff3355")?;
        let name = match file.name {
            Name::One(name) => BTreeMap::from([("en".to_owned(), name)]),
            Name::ByLanguage(names) => names,
        };
        let index = self.effects.len();
        self.effects.push(Effect { id: id.to_owned(), name, motion: file.motion, colors, group, words: file.words.clone() });
        self.skip.push(file.skip.values().flatten().map(|w| normalize(w)).collect());

        for (language, words) in file.words.iter().chain(&file.forms) {
            for word in words.iter().map(|w| normalize(w)).filter(|w| !w.is_empty()) {
                if word.chars().any(is_unspaced) {
                    self.substrings.push((word, index));
                    continue;
                }
                if own && let Some(algorithm) = algorithm(language) {
                    let stem = Stemmer::create(algorithm).stem(&word).into_owned();
                    let at = self.stems.iter().position(|(a, _)| language_of(*a) == language_of(algorithm));
                    let at = at.unwrap_or_else(|| {
                        self.stems.push((algorithm, HashMap::new()));
                        self.stems.len() - 1
                    });
                    self.stems[at].1.insert(stem, index);
                }
                self.exact.insert(word, index);
            }
        }
        Ok(())
    }

    pub fn effects(&self) -> &[Effect] {
        &self.effects
    }

    /// Слова строки, на которые есть эффект.
    pub fn find(&self, text: &str) -> Vec<Found> {
        let mut found = Vec::new();
        let mut start = None;
        let ends = text.char_indices().chain([(text.len(), ' ')]);
        for (at, c) in ends {
            if is_word_char(c) {
                start.get_or_insert(at);
                continue;
            }
            let Some(from) = start.take() else { continue };
            if let Some(effect) = self.lookup(&text[from..at]) {
                found.push(Found { effect, range: from..at });
            }
        }
        found
    }

    fn lookup(&self, token: &str) -> Option<usize> {
        let word = normalize(token);
        if word.is_empty() {
            return None;
        }
        let allowed = |&effect: &usize| !self.skip[effect].contains(&word);
        self.exact
            .get(&word)
            .copied()
            .filter(allowed)
            .or_else(|| {
                self.stems
                    .iter()
                    .find_map(|(algorithm, stems)| stems.get(Stemmer::create(*algorithm).stem(&word).as_ref()).copied().filter(allowed))
            })
            .or_else(|| self.substrings.iter().find_map(|(part, effect)| word.contains(part).then_some(*effect).filter(allowed)))
    }

    /// Когда и какие эффекты сработают. У текста без времени эффектов нет.
    pub fn schedule(&self, lines: &[LyricLine], enabled: impl Fn(&Effect) -> bool) -> Vec<Cue> {
        let mut cues: Vec<Cue> = Vec::new();
        for (line, item) in lines.iter().enumerate() {
            if item.at_ms.is_none() {
                continue;
            }
            let units = units(item);
            let mut text = String::new();
            let mut spans = Vec::with_capacity(units.len());
            for unit in &units {
                let from = text.len();
                text.push_str(&unit.text);
                spans.push(from..text.len());
                if !unit.join_next {
                    text.push(' ');
                }
            }
            for found in self.find(&text) {
                let first = spans.iter().position(|s| s.end > found.range.start);
                let last = spans.iter().rposition(|s| s.start < found.range.end);
                let (Some(first), Some(last)) = (first, last) else { continue };
                let at_ms = units[first].at_ms;
                if !enabled(&self.effects[found.effect]) {
                    continue;
                }
                let recent = |c: &&Cue, window| at_ms.abs_diff(c.at_ms) < window;
                if cues.iter().rev().any(|c| c.effect == found.effect && recent(&c, REPEAT_MS))
                    || cues.iter().rev().filter(|c| recent(c, EFFECT_MS)).count() >= AT_ONCE
                {
                    continue;
                }
                cues.push(Cue { effect: found.effect, line, first, count: last + 1 - first, at_ms });
            }
        }
        cues
    }
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '’' | 'ʼ' | '`')
}

fn is_word_char(c: char) -> bool {
    c.is_alphabetic() || is_apostrophe(c) || matches!(c, '\u{300}'..='\u{36f}')
}

/// Письмо без пробелов между словами: иероглифы и кана.
fn is_unspaced(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
}

/// Строчные буквы без знаков, «ё» как «е», растянутое «looove» — как «love».
pub fn normalize(word: &str) -> String {
    // «й» бывает записана двумя знаками.
    let word = word.to_lowercase().replace("и\u{306}", "й");
    let letters: Vec<char> = word.chars().filter(|c| c.is_alphabetic()).map(|c| if c == 'ё' { 'е' } else { c }).collect();
    let mut out = String::with_capacity(word.len());
    for run in letters.chunk_by(|a, b| a == b) {
        let keep = if run.len() >= 3 { 1 } else { run.len() };
        out.extend(&run[..keep]);
    }
    out
}

fn parse_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.strip_prefix('#').filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let byte = |i| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

fn algorithm(language: &str) -> Option<Algorithm> {
    Some(match language {
        "ru" => Algorithm::Russian,
        "en" => Algorithm::English,
        "es" => Algorithm::Spanish,
        "de" => Algorithm::German,
        "fr" => Algorithm::French,
        "it" => Algorithm::Italian,
        "pt" => Algorithm::Portuguese,
        "nl" => Algorithm::Dutch,
        "sv" => Algorithm::Swedish,
        "no" => Algorithm::Norwegian,
        "da" => Algorithm::Danish,
        "fi" => Algorithm::Finnish,
        "hu" => Algorithm::Hungarian,
        "ro" => Algorithm::Romanian,
        "tr" => Algorithm::Turkish,
        "ar" => Algorithm::Arabic,
        "el" => Algorithm::Greek,
        _ => return None,
    })
}

/// `Algorithm` нельзя сравнить напрямую.
fn language_of(algorithm: Algorithm) -> std::mem::Discriminant<Algorithm> {
    std::mem::discriminant(&algorithm)
}

#[cfg(test)]
#[path = "effects_tests.rs"]
mod tests;
