//! Вход через отдельное окно установленного браузера с временным профилем.
//! Основной профиль браузера не трогаем, а временную папку удаляем сразу после входа или отмены.

use crate::auth::Cookies;
use kamerton_core::{Error, Result};
use std::future::Future;

#[cfg(not(target_os = "android"))]
use serde_json::{Value, json};
#[cfg(not(target_os = "android"))]
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// Страница входа Google с автоматическим переходом на YouTube Music.
#[cfg(not(target_os = "android"))]
const LOGIN_URL: &str =
    "https://accounts.google.com/ServiceLogin?service=youtube&uilel=3&passive=true&continue=https%3A%2F%2Fmusic.youtube.com%2F";

#[cfg(not(target_os = "android"))]
const WAIT_LIMIT: Duration = Duration::from_secs(600);
#[cfg(not(target_os = "android"))]
const POLL_EVERY: Duration = Duration::from_millis(900);

#[cfg(not(target_os = "android"))]
static SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Chromium,
    Firefox,
}

#[derive(Debug, Clone)]
pub(crate) struct Browser {
    pub name: &'static str,
    pub program: String,
    pub kind: Kind,
}

/// Найти установленный браузер, подходящий для автоматического входа.
#[cfg(target_os = "android")]
pub(crate) fn detect() -> Option<Browser> {
    None
}

#[cfg(not(target_os = "android"))]
pub(crate) fn detect() -> Option<Browser> {
    let has_sqlite = find_in_path("sqlite3").is_some();
    let candidates: &[(&str, &str, Kind)] = &[
        ("Google Chrome", "google-chrome-stable", Kind::Chromium),
        ("Google Chrome", "google-chrome", Kind::Chromium),
        ("Chromium", "chromium", Kind::Chromium),
        ("Chromium", "chromium-browser", Kind::Chromium),
        ("Brave", "brave-browser", Kind::Chromium),
        ("Brave", "brave", Kind::Chromium),
        ("Vivaldi", "vivaldi-stable", Kind::Chromium),
        ("Vivaldi", "vivaldi", Kind::Chromium),
        ("Microsoft Edge", "microsoft-edge-stable", Kind::Chromium),
        ("Microsoft Edge", "microsoft-edge", Kind::Chromium),
        ("Firefox", "firefox", Kind::Firefox),
        ("Firefox", "firefox-esr", Kind::Firefox),
        ("LibreWolf", "librewolf", Kind::Firefox),
        ("Zen", "zen-browser", Kind::Firefox),
        ("Zen", "zen", Kind::Firefox),
        ("Floorp", "floorp", Kind::Firefox),
        ("Waterfox", "waterfox", Kind::Firefox),
    ];

    let preferred = default_browser_hint();
    // Сначала пробуем системный браузер по умолчанию, чтобы открыть знакомое пользователю окно.
    if let Some(hint) = preferred.as_deref() {
        for &(name, bin, kind) in candidates {
            if kind == Kind::Firefox && !has_sqlite {
                continue;
            }
            if matches_hint(hint, bin)
                && let Some(path) = find_in_path(bin)
            {
                return Some(Browser { name, program: path, kind });
            }
        }
    }
    for &(name, bin, kind) in candidates {
        if kind == Kind::Firefox && !has_sqlite {
            continue;
        }
        if let Some(path) = find_in_path(bin) {
            return Some(Browser { name, program: path, kind });
        }
    }
    None
}

#[cfg(not(target_os = "android"))]
fn matches_hint(hint: &str, bin: &str) -> bool {
    let h = hint.to_ascii_lowercase();
    let b = bin.to_ascii_lowercase();
    h.contains(&b) || b.split('-').next().is_some_and(|stem| stem.len() >= 3 && h.contains(stem))
}

#[cfg(not(target_os = "android"))]
fn default_browser_hint() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let out = Command::new("xdg-settings")
            .args(["get", "default-web-browser"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!s.is_empty()).then_some(s)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(not(target_os = "android"))]
fn find_in_path(bin: &str) -> Option<String> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let full = dir.join(bin);
        if is_executable(&full) {
            return Some(full.to_string_lossy().into_owned());
        }
    }
    None
}

#[cfg(not(target_os = "android"))]
fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Открыть окно браузера и дождаться подтверждённого входа на YouTube Music.
#[cfg(target_os = "android")]
pub(crate) async fn sign_in<T, F, Fut>(_browser: &Browser, _verify: F) -> Result<T>
where
    F: Fn(Cookies) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    Err(Error::Unsupported)
}

#[cfg(not(target_os = "android"))]
pub(crate) async fn sign_in<T, F, Fut>(browser: &Browser, verify: F) -> Result<T>
where
    F: Fn(Cookies) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let dir = temp_profile_dir()?;
    let mut guard = Guard { child: None, dir: dir.clone() };
    match browser.kind {
        Kind::Firefox => {
            prepare_firefox_profile(&dir)?;
            let child = Command::new(&browser.program)
                .args(["--no-remote", "--new-instance", "-profile"])
                .arg(&dir)
                .arg(LOGIN_URL)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| Error::Other(format!("не удалось открыть {}: {e}", browser.name)))?;
            guard.child = Some(child);
            wait_firefox(&mut guard, &verify).await
        }
        Kind::Chromium => {
            let child = Command::new(&browser.program)
                .arg(format!("--app={LOGIN_URL}"))
                .arg(format!("--user-data-dir={}", dir.display()))
                .args(["--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| Error::Other(format!("не удалось открыть {}: {e}", browser.name)))?;
            guard.child = Some(child);
            wait_chromium(&mut guard, &verify).await
        }
    }
}

/// Следит за временным процессом и профилем: при отмене или завершении всё удаляется без следа.
#[cfg(not(target_os = "android"))]
struct Guard {
    child: Option<Child>,
    dir: PathBuf,
}

#[cfg(not(target_os = "android"))]
impl Guard {
    fn exited(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(Some(_))),
            None => true,
        }
    }
}

#[cfg(not(target_os = "android"))]
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(not(target_os = "android"))]
fn temp_profile_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("kamerton-ytlogin-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| Error::Other(format!("не удалось создать временный профиль: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

#[cfg(not(target_os = "android"))]
fn prepare_firefox_profile(dir: &Path) -> Result<()> {
    let prefs = r#"user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
user_pref("browser.tabs.warnOnClose", false);
user_pref("browser.sessionstore.resume_from_crash", false);
"#;
    std::fs::write(dir.join("user.js"), prefs)
        .map_err(|e| Error::Other(format!("не удалось подготовить профиль Firefox: {e}")))
}

#[cfg(not(target_os = "android"))]
async fn wait_firefox<T, F, Fut>(guard: &mut Guard, verify: &F) -> Result<T>
where
    F: Fn(Cookies) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let deadline = Instant::now() + WAIT_LIMIT;
    let mut last_header = String::new();
    loop {
        let exited = guard.exited();
        let dir = guard.dir.clone();
        let cookies = tokio::task::spawn_blocking(move || read_firefox_cookies(&dir)).await.ok().flatten();
        if let Some(cookies) = cookies
            && cookies.looks_signed_in()
        {
            let header = cookies.header();
            if header != last_header || exited {
                last_header = header;
                if let Ok(done) = verify(cookies).await {
                    return Ok(done);
                }
            }
        }
        if exited {
            return Err(Error::InvalidInput("Окно браузера закрыто до завершения входа. Попробуй ещё раз.".into()));
        }
        if Instant::now() >= deadline {
            return Err(Error::InvalidInput("Время ожидания входа вышло. Попробуй ещё раз.".into()));
        }
        tokio::time::sleep(POLL_EVERY).await;
    }
}

/// Сделать снимок `cookies.sqlite` (+ WAL) во временную папку и прочитать cookie для YouTube Music.
#[cfg(not(target_os = "android"))]
pub(crate) fn read_firefox_cookies(profile_dir: &Path) -> Option<Cookies> {
    let src = profile_dir.join("cookies.sqlite");
    if !src.is_file() {
        return None;
    }
    let snap = profile_dir.join(".snap");
    let _ = std::fs::remove_dir_all(&snap);
    std::fs::create_dir_all(&snap).ok()?;
    let copy_if = |name: &str| {
        let from = profile_dir.join(name);
        if from.is_file() {
            let _ = std::fs::copy(&from, snap.join(name));
        }
    };
    copy_if("cookies.sqlite");
    copy_if("cookies.sqlite-wal");
    copy_if("cookies.sqlite-shm");

    let sql = "SELECT name, value FROM moz_cookies \
               WHERE originAttributes = '' \
                 AND host IN ('music.youtube.com', '.music.youtube.com', 'youtube.com', '.youtube.com') \
               ORDER BY length(host) ASC;";
    let out = Command::new("sqlite3")
        .args(["-init", "/dev/null", "-batch", "-noheader", "-list", "-separator", "\t"])
        .arg(snap.join("cookies.sqlite"))
        .arg(sql)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok();
    let _ = std::fs::remove_dir_all(&snap);
    let out = out.filter(|o| o.status.success())?;
    let pairs = parse_tab_cookies(&String::from_utf8_lossy(&out.stdout));
    Some(Cookies::from_pairs(pairs))
}

#[cfg(not(target_os = "android"))]
fn parse_tab_cookies(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (name, value) = line.split_once('\t')?;
            Some((name.trim().to_owned(), value.trim().to_owned()))
        })
        .collect()
}

#[cfg(not(target_os = "android"))]
async fn wait_chromium<T, F, Fut>(guard: &mut Guard, verify: &F) -> Result<T>
where
    F: Fn(Cookies) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let deadline = Instant::now() + WAIT_LIMIT;
    let port_file = guard.dir.join("DevToolsActivePort");
    let ws_url = loop {
        if guard.exited() {
            return Err(Error::InvalidInput("Окно браузера закрыто до завершения входа. Попробуй ещё раз.".into()));
        }
        if let Ok(text) = tokio::fs::read_to_string(&port_file).await {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next())
                && port.trim().parse::<u16>().is_ok()
                && path.starts_with('/')
            {
                break format!("ws://127.0.0.1:{}{}", port.trim(), path.trim());
            }
        }
        if Instant::now() >= deadline {
            return Err(Error::Other("браузер не открыл локальный порт входа".into()));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    };

    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), tokio_tungstenite::connect_async(&ws_url))
        .await
        .map_err(|_| Error::Other("не удалось подключиться к окну браузера".into()))?
        .map_err(|_| Error::Other("не удалось подключиться к окну браузера".into()))?;

    let mut req_id = 1u64;
    let mut last_header = String::new();
    loop {
        if guard.exited() {
            return Err(Error::InvalidInput("Окно браузера закрыто до завершения входа. Попробуй ещё раз.".into()));
        }
        if Instant::now() >= deadline {
            return Err(Error::InvalidInput("Время ожидания входа вышло. Попробуй ещё раз.".into()));
        }
        let id = req_id;
        req_id += 1;
        let cmd = json!({ "id": id, "method": "Storage.getCookies", "params": {} }).to_string();
        if socket.send(Message::text(cmd)).await.is_err() {
            if guard.exited() {
                return Err(Error::InvalidInput("Окно браузера закрыто до завершения входа. Попробуй ещё раз.".into()));
            }
            tokio::time::sleep(POLL_EVERY).await;
            continue;
        }
        let reply = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(Ok(frame)) = socket.next().await {
                if let Message::Text(text) = frame
                    && let Ok(v) = serde_json::from_str::<Value>(&text)
                    && v["id"].as_u64() == Some(id)
                {
                    return Some(v);
                }
            }
            None
        })
        .await
        .ok()
        .flatten();

        if let Some(v) = reply
            && let Some(cookies) = parse_cdp_cookies(&v)
            && cookies.looks_signed_in()
        {
            let header = cookies.header();
            if header != last_header {
                last_header = header;
                if let Ok(done) = verify(cookies).await {
                    let _ = socket.close(None).await;
                    return Ok(done);
                }
            }
        }
        tokio::time::sleep(POLL_EVERY).await;
    }
}

#[cfg(not(target_os = "android"))]
fn parse_cdp_cookies(reply: &Value) -> Option<Cookies> {
    let list = reply.pointer("/result/cookies")?.as_array()?;
    let mut rows: Vec<(usize, String, String)> = list
        .iter()
        .filter_map(|c| {
            let domain = c["domain"].as_str()?;
            if !matches!(domain, "music.youtube.com" | ".music.youtube.com" | "youtube.com" | ".youtube.com") {
                return None;
            }
            Some((domain.len(), c["name"].as_str()?.to_owned(), c["value"].as_str()?.to_owned()))
        })
        .collect();
    rows.sort_by_key(|(len, _, _)| *len);
    Some(Cookies::from_pairs(rows.into_iter().map(|(_, n, v)| (n, v))))
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    #[test]
    fn cdp_cookies_filter_youtube_and_prioritize_specific_host() {
        let reply = json!({
            "id": 1,
            "result": {
                "cookies": [
                    {"domain": ".google.com", "name": "SAPISID", "value": "wrong"},
                    {"domain": ".youtube.com", "name": "SAPISID", "value": "yt_base"},
                    {"domain": "music.youtube.com", "name": "SAPISID", "value": "yt_music"},
                    {"domain": ".youtube.com", "name": "LOGIN_INFO", "value": "tok"},
                    {"domain": ".youtube.com", "name": "UNRELATED", "value": "skip"}
                ]
            }
        });
        let cookies = parse_cdp_cookies(&reply).unwrap();
        assert!(cookies.looks_signed_in());
        assert_eq!(cookies.header(), "LOGIN_INFO=tok; SAPISID=yt_music");
    }

    #[test]
    fn reads_firefox_sqlite_wal_cookies() {
        if find_in_path("sqlite3").is_none() {
            return;
        }
        let dir = temp_profile_dir().unwrap();
        let db = dir.join("cookies.sqlite");
        let setup = "PRAGMA journal_mode=WAL;\
            CREATE TABLE moz_cookies (originAttributes TEXT, name TEXT, value TEXT, host TEXT);\
            INSERT INTO moz_cookies VALUES ('', 'SAPISID', 'base', '.youtube.com');\
            INSERT INTO moz_cookies VALUES ('', 'SAPISID', 'exact', 'music.youtube.com');\
            INSERT INTO moz_cookies VALUES ('', 'LOGIN_INFO', 'li=1==', '.youtube.com');\
            INSERT INTO moz_cookies VALUES ('', 'SAPISID', 'other', '.google.com');\
            INSERT INTO moz_cookies VALUES ('^partitionKey=(x)', 'LOGIN_INFO', 'partitioned', '.youtube.com');";
        let status = Command::new("sqlite3")
            .args(["-init", "/dev/null", "-batch"])
            .arg(&db)
            .arg(setup)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());

        let cookies = read_firefox_cookies(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(cookies.looks_signed_in());
        assert_eq!(cookies.header(), "LOGIN_INFO=li=1==; SAPISID=exact");
    }
}
