//! Локализация на файлах Fluent (`locales/ru.ftl`, `locales/en.ftl`).
//! Поддерживает подстановки `{ $var }` и выбор по числу `{ $n -> [one] ... *[other] ... }`.

use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

const RU_FTL: &str = include_str!("../../locales/ru.ftl");
const EN_FTL: &str = include_str!("../../locales/en.ftl");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Auto,
    Ru,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    Ru,
    En,
}

impl Language {
    pub fn resolve(self) -> Locale {
        match self {
            Language::Ru => Locale::Ru,
            Language::En => Locale::En,
            Language::Auto => system_locale(),
        }
    }

    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Language::Ru,
            2 => Language::En,
            _ => Language::Auto,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Language::Auto => 0,
            Language::Ru => 1,
            Language::En => 2,
        }
    }
}

/// Определить язык системы по переменным окружения; если неизвестен — английский.
pub fn system_locale() -> Locale {
    #[cfg(target_os = "android")]
    return if crate::android::language() == "ru" { Locale::Ru } else { Locale::En };
    #[cfg(not(target_os = "android"))]
    environment_locale()
}

#[cfg(not(target_os = "android"))]
fn environment_locale() -> Locale {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var)
            && !val.is_empty()
            && val != "C"
            && val != "POSIX"
        {
            let lower = val.to_lowercase();
            if lower.starts_with("ru") {
                return Locale::Ru;
            }
            return Locale::En;
        }
    }
    Locale::En
}

#[derive(Debug, Clone)]
pub struct Catalog {
    locale: Locale,
    primary: Arc<HashMap<String, String>>,
    fallback: Option<Arc<HashMap<String, String>>>,
}

fn parsed_en() -> Arc<HashMap<String, String>> {
    static EN: OnceLock<Arc<HashMap<String, String>>> = OnceLock::new();
    EN.get_or_init(|| Arc::new(parse_ftl(EN_FTL))).clone()
}

fn parsed_ru() -> Arc<HashMap<String, String>> {
    static RU: OnceLock<Arc<HashMap<String, String>>> = OnceLock::new();
    RU.get_or_init(|| Arc::new(parse_ftl(RU_FTL))).clone()
}

impl Catalog {
    pub fn new(locale: Locale) -> Self {
        match locale {
            Locale::En => Self { locale, primary: parsed_en(), fallback: None },
            Locale::Ru => Self { locale, primary: parsed_ru(), fallback: Some(parsed_en()) },
        }
    }

    pub fn locale(&self) -> Locale {
        self.locale
    }

    pub fn get(&self, key: &str) -> String {
        self.fmt(key, &[])
    }

    pub fn fmt(&self, key: &str, args: &[(&str, &str)]) -> String {
        let Some(template) = self.primary.get(key).or_else(|| self.fallback.as_deref().and_then(|f| f.get(key))) else {
            return key.to_owned();
        };
        render(template, args, self.locale)
    }

    pub fn count(&self, key: &str, n: u64) -> String {
        let num = n.to_string();
        self.fmt(key, &[("n", &num)])
    }
}

/// Разобрать `.ftl` на пары `ключ -> шаблон` (включая многострочные селекторы).
pub fn parse_ftl(src: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut current_key: Option<String> = None;
    let mut current_val = String::new();

    let flush = |map: &mut HashMap<String, String>, key: &mut Option<String>, val: &mut String| {
        if let Some(k) = key.take() {
            map.insert(k, val.trim().to_owned());
            val.clear();
        }
    };

    for raw_line in src.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let is_continuation = raw_line.starts_with(' ') || raw_line.starts_with('\t') || trimmed == "}";
        if !is_continuation
            && let Some((k, v)) = raw_line.split_once('=')
            && is_ident(k.trim())
        {
            flush(&mut map, &mut current_key, &mut current_val);
            current_key = Some(k.trim().to_owned());
            current_val.push_str(v.trim());
        } else if current_key.is_some() {
            if !current_val.is_empty() {
                current_val.push('\n');
            }
            current_val.push_str(trimmed);
        }
    }
    flush(&mut map, &mut current_key, &mut current_val);
    map
}

fn is_ident(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn plural_category(locale: Locale, n: u64) -> &'static str {
    match locale {
        Locale::En => {
            if n == 1 {
                "one"
            } else {
                "other"
            }
        }
        Locale::Ru => {
            let (d, h) = (n % 10, n % 100);
            if d == 1 && h != 11 {
                "one"
            } else if (2..=4).contains(&d) && !(12..=14).contains(&h) {
                "few"
            } else {
                "other"
            }
        }
    }
}

fn render(template: &str, args: &[(&str, &str)], locale: Locale) -> String {
    // Сначала проверяем, не селектор ли это `{ $var -> ... }`.
    if let Some(body) = template.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
        && let Some((head, variants)) = body.split_once("->")
        && let Some(var) = head.trim().strip_prefix('$')
    {
        let value = args.iter().find(|(k, _)| *k == var).map(|(_, v)| *v).unwrap_or("");
        let cat = value.parse::<u64>().ok().map(|n| plural_category(locale, n));
        let mut default_branch = "";
        let mut chosen = None;
        for line in variants.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let is_default = line.starts_with('*');
            let rest = line.strip_prefix('*').unwrap_or(line);
            if let Some(rest) = rest.strip_prefix('[')
                && let Some((label, text)) = rest.split_once(']')
            {
                let label = label.trim();
                let text = text.trim();
                if is_default {
                    default_branch = text;
                }
                if label == value || cat == Some(label) {
                    chosen = Some(text);
                }
            }
        }
        return substitute(chosen.unwrap_or(default_branch), args);
    }
    substitute(template, args)
}

fn substitute(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('}') {
            let expr = after[..end].trim();
            if let Some(var) = expr.strip_prefix('$') {
                if let Some((_, val)) = args.iter().find(|(k, _)| *k == var) {
                    out.push_str(val);
                }
            } else {
                out.push('{');
                out.push_str(expr);
                out.push('}');
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ru_and_en_have_matching_keys() {
        let ru = parse_ftl(RU_FTL);
        let en = parse_ftl(EN_FTL);
        let missing_in_ru: Vec<_> = en.keys().filter(|k| !ru.contains_key(*k)).collect();
        let missing_in_en: Vec<_> = ru.keys().filter(|k| !en.contains_key(*k)).collect();
        assert!(missing_in_ru.is_empty(), "нет в ru.ftl: {missing_in_ru:?}");
        assert!(missing_in_en.is_empty(), "нет в en.ftl: {missing_in_en:?}");
    }

    #[test]
    fn plurals_and_interpolation_work() {
        let ru = Catalog::new(Locale::Ru);
        let en = Catalog::new(Locale::En);
        assert_eq!(ru.count("count-tracks", 1), "1 трек");
        assert_eq!(ru.count("count-tracks", 2), "2 трека");
        assert_eq!(ru.count("count-tracks", 5), "5 треков");
        assert_eq!(ru.count("count-tracks", 11), "11 треков");
        assert_eq!(en.count("count-tracks", 1), "1 track");
        assert_eq!(en.count("count-tracks", 5), "5 tracks");
        assert_eq!(en.fmt("settings-connect", &[("service", "Spotify")]), "Connect Spotify");
        assert_eq!(ru.fmt("settings-connect", &[("service", "Spotify")]), "Подключить Spotify");
    }

    #[test]
    fn slint_ui_has_no_hardcoded_tr_or_cyrillic() {
        let ui_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        let mut bad = Vec::new();
        for entry in std::fs::read_dir(&ui_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|s| s.to_str()) != Some("slint") {
                continue;
            }
            let content = std::fs::read_to_string(&path).unwrap();
            for (idx, line) in content.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                if code.contains("@tr(") {
                    bad.push(format!("{}:{}: осталось @tr(...)", path.file_name().unwrap().to_string_lossy(), idx + 1));
                }
                if !code.contains("event.text ==") && code.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)) {
                    bad.push(format!("{}:{}: кириллица в коде UI", path.file_name().unwrap().to_string_lossy(), idx + 1));
                }
            }
        }
        assert!(bad.is_empty(), "найдены вписанные тексты в Slint:\n{}", bad.join("\n"));
    }
}
