//! Вход: пользователь сам копирует cookie из своего браузера. Здесь разбор вставленного,
//! подпись запросов, хранение и тексты шагов. Ни одно значение куки не попадает в журнал.

use kamerton_core::{Error, LoginField, LoginStep, Result, SecretStore};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const META_KEY: &str = "ytmusic.session";
/// Диспетчер учётных данных Windows вмещает 2560 байт UTF-16 на запись.
const CHUNK: usize = 1000;
/// С запасом: столько частей стираем при выходе, даже если описание потеряно.
const MAX_CHUNKS: usize = 16;

/// Только то, что нужно для входа и удержания сессии; остальные куки не сохраняются.
const KEPT: [&str; 22] = [
    "SID",
    "HSID",
    "SSID",
    "APISID",
    "SAPISID",
    "__Secure-1PSID",
    "__Secure-3PSID",
    "__Secure-1PAPISID",
    "__Secure-3PAPISID",
    "__Secure-1PSIDTS",
    "__Secure-3PSIDTS",
    "__Secure-1PSIDRTS",
    "__Secure-3PSIDRTS",
    "SIDCC",
    "__Secure-1PSIDCC",
    "__Secure-3PSIDCC",
    "LOGIN_INFO",
    "VISITOR_INFO1_LIVE",
    "SOCS",
    "CONSENT",
    "YSC",
    "__Secure-ROLLOUT_TOKEN",
];

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Cookies(BTreeMap<String, String>);

/// Насколько важно сразу записать изменение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Change {
    None,
    /// `*SIDCC` меняются с каждым ответом.
    Minor,
    Major,
}

impl Cookies {
    /// Разобрать значение заголовка `Cookie`.
    pub fn parse(header: &str) -> Self {
        let pairs = header.split(';').filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            let (name, value) = (name.trim(), value.trim());
            (KEPT.contains(&name) && !value.is_empty()).then(|| (name.to_owned(), value.to_owned()))
        });
        Self(pairs.collect())
    }

    /// Построить набор cookie из пар `(имя, значение)` — например из браузера.
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut map = BTreeMap::new();
        for (name, value) in pairs {
            let (name, value) = (name.trim(), value.trim());
            if KEPT.contains(&name) && !value.is_empty() {
                map.insert(name.to_owned(), value.to_owned());
            }
        }
        Self(map)
    }

    pub fn header(&self) -> String {
        self.0.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ")
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    fn signing_key(&self) -> Option<&str> {
        self.get("SAPISID").or_else(|| self.get("__Secure-3PAPISID"))
    }

    /// Похожи ли куки на вход: без этих двух YouTube считает нас гостем.
    pub fn looks_signed_in(&self) -> bool {
        self.signing_key().is_some() && (self.get("LOGIN_INFO").is_some() || self.get("__Secure-3PSID").is_some())
    }

    /// `Authorization`: SHA-1 от времени, ключа и адреса сайта.
    pub fn authorization(&self, time: u64, origin: &str) -> Option<String> {
        let schemes = [
            ("SAPISIDHASH", self.signing_key()),
            ("SAPISID1PHASH", self.get("__Secure-1PAPISID")),
            ("SAPISID3PHASH", self.get("__Secure-3PAPISID")),
        ];
        let parts: Vec<String> = schemes
            .into_iter()
            .filter_map(|(scheme, key)| {
                let input = format!("{time} {} {}", key?, origin);
                Some(format!("{scheme} {time}_{}", sha1_hex(input.as_bytes())))
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    /// Принять `Set-Cookie`. Стирания пропускаем: выход делает только пользователь.
    pub fn merge(&mut self, set_cookie: &str) -> Change {
        let Some((name, value)) = set_cookie.split(';').next().and_then(|p| p.split_once('=')) else {
            return Change::None;
        };
        let (name, value) = (name.trim(), value.trim());
        let deleted = value.is_empty() || value == "deleted" || value == "EXPIRED";
        if deleted || !KEPT.contains(&name) || self.get(name) == Some(value) {
            return Change::None;
        }
        self.0.insert(name.to_owned(), value.to_owned());
        if name.ends_with("SIDCC") || name.ends_with("PSIDTS") || name.ends_with("PSIDRTS") {
            if name.ends_with("SIDCC") { Change::Minor } else { Change::Major }
        } else {
            Change::Major
        }
    }
}

fn sha1_hex(data: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, data);
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// То, что вставил пользователь.
pub(crate) struct Pasted {
    pub cookies: Cookies,
    pub authuser: u32,
    pub page_id: Option<String>,
}

/// Принимает значение заголовка `Cookie`, заголовки запроса целиком или «Копировать как cURL».
pub(crate) fn parse_pasted(input: &str) -> Result<Pasted> {
    let mut cookie = None;
    let mut authuser = 0;
    let mut page_id = None;
    for (name, value) in header_lines(input) {
        match name.as_str() {
            "cookie" => cookie = Some(value),
            "x-goog-authuser" => authuser = value.parse().unwrap_or(0),
            "x-goog-pageid" => page_id = Some(value),
            _ => {}
        }
    }
    let cookies = Cookies::parse(cookie.as_deref().unwrap_or(input.trim()));
    if !cookies.looks_signed_in() {
        return Err(Error::InvalidInput(
            "Тут нет cookie от входа. Скопируй значение заголовка Cookie целиком из запроса к music.youtube.com, \
             когда ты уже вошёл."
                .into(),
        ));
    }
    Ok(Pasted { cookies, authuser, page_id })
}

/// Пары «имя заголовка — значение» из разных способов копирования.
fn header_lines(input: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut add = |text: &str| {
        if let Some((name, value)) = text.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                found.push((name, value.trim().to_owned()));
            }
        }
    };
    if input.trim_start().starts_with("curl ") {
        let mut words = shell_words(input).into_iter();
        while let Some(word) = words.next() {
            match word.as_str() {
                "-H" | "--header" => add(&words.next().unwrap_or_default()),
                "-b" | "--cookie" => add(&format!("cookie: {}", words.next().unwrap_or_default())),
                _ => {}
            }
        }
    } else {
        // Chrome копирует заголовки то в одну строку `имя: значение`, то в две: имя, потом значение.
        let mut lines = input.lines().map(str::trim).peekable();
        while let Some(line) = lines.next() {
            let lower = line.trim_end_matches(':').to_ascii_lowercase();
            if matches!(lower.as_str(), "cookie" | "x-goog-authuser" | "x-goog-pageid") {
                if let Some(value) = lines.peek() {
                    add(&format!("{lower}: {value}"));
                }
            } else {
                add(line);
            }
        }
    }
    found
}

/// Слова из команды cURL: кавычки обоих видов, `$'…'`, переносы `\` и `^` из Windows.
fn shell_words(input: &str) -> Vec<String> {
    let input = input.replace("^\r\n", " ").replace("^\n", " ").replace("\\\r\n", " ").replace("\\\n", " ");
    // cURL для cmd.exe экранирует кавычки и прочее знаком `^`.
    let input = if input.contains("^\"") { input.replace("^\\^\"", "\"").replace('^', "") } else { input };
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') if matches!(chars.peek(), Some('"' | '\\')) => word.extend(chars.next()),
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, '$') if chars.peek() == Some(&'\'') => {}
            (None, '\\') => word.extend(chars.next()),
            (None, c) if c.is_whitespace() => {
                if started || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                started = false;
            }
            (None, c) => word.push(c),
        }
    }
    if started || !word.is_empty() {
        words.push(word);
    }
    words
}

#[derive(Clone)]
pub(crate) struct Session {
    pub cookies: Cookies,
    pub authuser: u32,
    pub page_id: Option<String>,
    pub account: String,
    pub premium: Option<bool>,
}

#[derive(Serialize, Deserialize)]
struct Meta {
    account: String,
    premium: Option<bool>,
    authuser: u32,
    page_id: Option<String>,
    chunks: usize,
}

fn chunk_key(n: usize) -> String {
    format!("ytmusic.cookie.{n}")
}

/// Записать вход. Вызывать из `spawn_blocking`.
pub(crate) fn save(store: &dyn SecretStore, session: &Session) -> Result<()> {
    let header = session.cookies.header();
    let chunks = split(&header, CHUNK);
    if chunks.len() > MAX_CHUNKS {
        return Err(Error::InvalidInput("Cookie слишком длинные".into()));
    }
    for (n, chunk) in chunks.iter().enumerate() {
        store.set(&chunk_key(n), chunk)?;
    }
    let meta = Meta {
        account: session.account.clone(),
        premium: session.premium,
        authuser: session.authuser,
        page_id: session.page_id.clone(),
        chunks: chunks.len(),
    };
    let meta = serde_json::to_string(&meta).map_err(|_| Error::Other("не удалось записать вход".into()))?;
    store.set(META_KEY, &meta)?;
    for n in chunks.len()..MAX_CHUNKS {
        if store.get(&chunk_key(n))?.is_none() {
            break;
        }
        store.delete(&chunk_key(n))?;
    }
    Ok(())
}

/// Прочитать вход. Неполный или непонятный считается отсутствующим.
pub(crate) fn load(store: &dyn SecretStore) -> Result<Option<Session>> {
    let Some(meta) = store.get(META_KEY)? else {
        return Ok(None);
    };
    let Ok(meta) = serde_json::from_str::<Meta>(&meta) else {
        return Ok(None);
    };
    let mut header = String::new();
    for n in 0..meta.chunks.min(MAX_CHUNKS) {
        let Some(chunk) = store.get(&chunk_key(n))? else {
            return Ok(None);
        };
        header.push_str(&chunk);
    }
    let cookies = Cookies::parse(&header);
    Ok(cookies.looks_signed_in().then_some(Session {
        cookies,
        authuser: meta.authuser,
        page_id: meta.page_id,
        account: meta.account,
        premium: meta.premium,
    }))
}

pub(crate) fn erase(store: &dyn SecretStore) -> Result<()> {
    // Стираем всё, даже если что-то не получилось, и сообщаем о первой неудаче.
    let mut result = store.delete(META_KEY);
    for n in 0..MAX_CHUNKS {
        result = result.and(store.delete(&chunk_key(n)));
    }
    result
}

fn split(text: &str, size: usize) -> Vec<&str> {
    let mut rest = text;
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let mut at = size.min(rest.len());
        while !rest.is_char_boundary(at) {
            at -= 1;
        }
        let (part, tail) = rest.split_at(at);
        parts.push(part);
        rest = tail;
    }
    parts
}

pub(crate) const STEP_BROWSER: &str = "browser";
pub(crate) const STEP_BROWSER_WAIT: &str = "browser_wait";
pub(crate) const STEP_WINDOW: &str = "window";
pub(crate) const STEP_OPEN: &str = "open";
pub(crate) const STEP_COOKIE: &str = "cookie";

pub(crate) fn step_browser(name: &str) -> LoginStep {
    LoginStep {
        id: STEP_BROWSER,
        number: 1,
        total: 1,
        title: "Войди в YouTube Music".into(),
        text: format!(
            "Откроется отдельное окно {name} с чистым профилем. Войди в аккаунт Google — Kamerton сам подхватит вход \
             и закроет окно."
        ),
        instructions: vec![
            "Нажми кнопку ниже — откроется отдельное окно браузера.".into(),
            "Войди в свой аккаунт Google и дождись загрузки music.youtube.com.".into(),
            "После входа окно закроется само.".into(),
        ],
        link: None,
        code: None,
        field: None,
        note: Some("Твой основной профиль браузера не затрагивается, а временная папка удаляется сразу после входа.".into()),
        action: "Открыть окно входа".into(),
        waits: false,
    }
}

pub(crate) fn step_browser_wait(name: &str) -> LoginStep {
    LoginStep {
        id: STEP_BROWSER_WAIT,
        number: 1,
        total: 1,
        title: "Войди в окне браузера".into(),
        text: format!(
            "Окно {name} открыто. Войди в свой аккаунт Google и дождись загрузки music.youtube.com — после этого вход \
             завершится сам."
        ),
        instructions: Vec::new(),
        link: None,
        code: None,
        field: None,
        note: Some("Если окно закрылось раньше времени, нажми кнопку ниже, чтобы открыть его снова.".into()),
        action: "Открыть окно заново".into(),
        waits: true,
    }
}

pub(crate) fn step_window() -> LoginStep {
    LoginStep {
        id: STEP_WINDOW,
        number: 1,
        total: 1,
        title: "Войди в YouTube Music".into(),
        text: "Откроется страница входа Google. Войди в аккаунт — окно закроется само.".into(),
        instructions: Vec::new(),
        link: None,
        code: None,
        field: None,
        note: Some("Пароль вводится на странице Google, Kamerton его не видит. Сам вход хранится на телефоне в зашифрованном виде.".into()),
        action: "Войти".into(),
        waits: false,
    }
}

pub(crate) fn step_open() -> LoginStep {
    LoginStep {
        id: STEP_OPEN,
        number: 1,
        total: 2,
        title: "Войди в браузере".into(),
        text: "Google не даёт сторонним плеерам входить самим. Поэтому ты входишь в браузере и отдаёшь Kamerton \
               cookie этого входа."
            .into(),
        instructions: vec![
            "Открой приватное окно браузера.".into(),
            "Зайди в нём на music.youtube.com и войди в свой аккаунт.".into(),
            "Окно пока не закрывай и из аккаунта не выходи.".into(),
        ],
        link: Some(("Открыть YouTube Music".into(), crate::innertube::ORIGIN.into())),
        code: None,
        field: None,
        note: Some("Нужен компьютер: в браузере телефона cookie не достать.".into()),
        action: "Я вошёл".into(),
        waits: false,
    }
}

pub(crate) fn step_cookie() -> LoginStep {
    LoginStep {
        id: STEP_COOKIE,
        number: 2,
        total: 2,
        title: "Скопируй cookie".into(),
        text: "Всё в том же окне.".into(),
        instructions: vec![
            "Нажми F12, открой вкладку «Сеть» (Network) и обнови страницу.".into(),
            "В фильтре напиши browse и выбери любой запрос к music.youtube.com.".into(),
            "В заголовках запроса найди Cookie, нажми правой кнопкой и выбери «Копировать значение».".into(),
            "Вставь сюда, а приватное окно просто закрой.".into(),
        ],
        link: None,
        code: None,
        field: Some(LoginField::Secret { label: "Cookie".into(), placeholder: "SID=…; SAPISID=…".into() }),
        note: Some(
            "Cookie открывают доступ ко всему аккаунту Google, никому их не показывай. Kamerton хранит их только \
             в системном хранилище паролей. Выход в Kamerton стирает их только здесь: чтобы отозвать совсем, заверши \
             этот сеанс в настройках аккаунта Google, в разделе «Безопасность»."
                .into(),
        ),
        action: "Войти".into(),
        waits: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::MemorySecrets;

    const COOKIE: &str = "PREF=hl=ru; SID=a; SAPISID=sap; __Secure-3PAPISID=three; LOGIN_INFO=x:y; OTHER=1";

    #[test]
    fn keeps_only_needed_cookies() {
        let cookies = Cookies::parse(COOKIE);
        assert_eq!(cookies.header(), "LOGIN_INFO=x:y; SAPISID=sap; SID=a; __Secure-3PAPISID=three");
        assert!(cookies.looks_signed_in());
        assert!(!Cookies::parse("PREF=1; SID=a").looks_signed_in());
    }

    #[test]
    fn signs_requests() {
        // Проверено `sha1sum` от строки «1700000000 sap https://music.youtube.com».
        let value = Cookies::parse("SAPISID=sap").authorization(1_700_000_000, crate::innertube::ORIGIN);
        assert_eq!(value.as_deref(), Some("SAPISIDHASH 1700000000_9a820ff9b7c4f184eef2132ec4d5cef13d503972"));
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn accepts_every_way_of_copying() {
        let variants = [
            COOKIE.to_owned(),
            format!("Cookie: {COOKIE}"),
            format!("POST /youtubei/v1/browse HTTP/2\nX-Goog-AuthUser: 2\ncookie: {COOKIE}\nOrigin: x"),
            format!("x-goog-authuser\n2\ncookie\n{COOKIE}"),
            format!("curl 'https://music.youtube.com/x' \\\n  -H 'x-goog-authuser: 2' \\\n  -H 'cookie: {COOKIE}'"),
            format!("curl \"https://music.youtube.com/x\" -b \"{COOKIE}\" -H \"x-goog-authuser: 2\""),
            format!("curl ^\"https://music.youtube.com/x^\" ^\n  -H ^\"x-goog-authuser: 2^\" ^\n  -b ^\"{COOKIE}^\""),
        ];
        for (i, input) in variants.iter().enumerate() {
            let pasted = parse_pasted(input).unwrap_or_else(|e| panic!("вариант {i}: {e}"));
            assert_eq!(pasted.cookies.header(), Cookies::parse(COOKIE).header(), "вариант {i}");
            assert_eq!(pasted.authuser, if i < 2 { 0 } else { 2 }, "вариант {i}");
        }
        assert!(matches!(parse_pasted("hello"), Err(Error::InvalidInput(_))));
    }

    #[test]
    fn merges_fresh_cookies() {
        let mut cookies = Cookies::parse(COOKIE);
        assert_eq!(cookies.merge("SIDCC=1; Path=/; Domain=.youtube.com"), Change::Minor);
        assert_eq!(cookies.merge("__Secure-3PSIDTS=2; Secure"), Change::Major);
        assert_eq!(cookies.merge("SID=a; Path=/"), Change::None);
        assert_eq!(cookies.merge("SID=; Max-Age=0"), Change::None);
        assert_eq!(cookies.merge("TRACKER=1"), Change::None);
        assert!(cookies.header().contains("SID=a"));
    }

    #[test]
    fn stores_in_small_parts_and_erases() {
        let store = MemorySecrets::default();
        let long = format!("SAPISID=s; LOGIN_INFO={}", "x".repeat(2500));
        let mut session = Session { cookies: Cookies::parse(&long), authuser: 1, page_id: None, account: "Я".into(), premium: None };
        save(&store, &session).unwrap();
        for n in 0..3 {
            assert!(store.get(&chunk_key(n)).unwrap().unwrap().len() <= CHUNK);
        }
        assert_eq!(load(&store).unwrap().unwrap().cookies.header(), session.cookies.header());
        // Стал короче — лишние части пропадают.
        session.cookies = Cookies::parse(COOKIE);
        save(&store, &session).unwrap();
        assert!(store.get(&chunk_key(1)).unwrap().is_none());
        erase(&store).unwrap();
        assert!(load(&store).unwrap().is_none());
        assert!(store.get(&chunk_key(0)).unwrap().is_none());
    }
}
