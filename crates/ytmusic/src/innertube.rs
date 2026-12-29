//! Клиент InnerTube: клиенты, заголовки, разбор отказов. Адреса потоков и куки в журнал не попадают.

use crate::auth::Cookies;
use kamerton_core::{Error, Result};
use serde_json::{Map, Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) const ORIGIN: &str = "https://music.youtube.com";
pub(crate) const YOUTUBE: &str = "https://www.youtube.com";
const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0";

/// Кем мы представляемся. От этого зависит формат ответа и то, что отдаёт YouTube.
pub(crate) struct Profile {
    pub name: &'static str,
    pub number: u16,
    /// Сайт, к которому обращаемся; для него же подписывается вход.
    pub origin: &'static str,
    /// `None` — версия веб-плеера, она строится из сегодняшней даты.
    pub version: Option<&'static str>,
    pub user_agent: &'static str,
    pub device: &'static [(&'static str, &'static str)],
    /// Версия Android SDK (передаётся числом в `context.client.androidSdkVersion`).
    pub sdk: Option<u32>,
}

/// Веб-плеер YouTube Music: весь каталог, библиотека и звук с Premium.
pub(crate) const WEB: Profile =
    Profile { name: "WEB_REMIX", number: 67, origin: ORIGIN, version: None, user_agent: BROWSER_UA, device: &[], sdk: None };

/// Веб-плеер Safari на YouTube: часто отдаёт прямые потоки без SABR.
pub(crate) const WEB_SAFARI: Profile = Profile {
    name: "WEB",
    number: 1,
    origin: YOUTUBE,
    version: None,
    user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3 Safari/605.1.15",
    device: &[],
    sdk: None,
};

/// YouTube на телевизоре: вошедшему пользователю отдаёт обычные адреса звука. Значения взяты из yt-dlp (Unlicense).
pub(crate) const TV: Profile = Profile {
    name: "TVHTML5",
    number: 7,
    origin: YOUTUBE,
    version: Some("5.20260707"),
    user_agent: "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version",
    device: &[],
    sdk: None,
};

/// Упрощённый клиент телевизора (yt-dlp `tv_simply`).
pub(crate) const TV_SIMPLY: Profile = Profile {
    name: "TVHTML5_SIMPLY",
    number: 75,
    origin: YOUTUBE,
    version: Some("1.0"),
    user_agent: "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version",
    device: &[],
    sdk: None,
};

/// Нужен только ради текста с отметками времени.
pub(crate) const ANDROID_MUSIC: Profile = Profile {
    name: "ANDROID_MUSIC",
    number: 21,
    origin: ORIGIN,
    version: Some("7.21.50"),
    user_agent: "com.google.android.apps.youtube.music/7.21.50 (Linux; U; Android 11) gzip",
    device: &[("osName", "Android"), ("osVersion", "11")],
    sdk: Some(30),
};

// Клиенты ниже отдают прямые адреса AAC без JavaScript и без PO-токена (значения из yt-dlp, Unlicense).
pub(crate) const ANDROID_VR: Profile = Profile {
    name: "ANDROID_VR",
    number: 28,
    origin: YOUTUBE,
    version: Some("1.65.10"),
    user_agent: "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
    device: &[("deviceMake", "Oculus"), ("deviceModel", "Quest 3"), ("osName", "Android"), ("osVersion", "12L")],
    sdk: Some(32),
};

pub(crate) const IOS: Profile = Profile {
    name: "IOS",
    number: 5,
    origin: YOUTUBE,
    version: Some("20.10.4"),
    user_agent: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    device: &[("deviceMake", "Apple"), ("deviceModel", "iPhone16,2"), ("osName", "iPhone"), ("osVersion", "18.3.2.22D82")],
    sdk: None,
};

pub(crate) const IOS_PRODUCER: Profile = Profile {
    name: "IOS_PRODUCER",
    number: 92,
    origin: ORIGIN,
    version: Some("0.147.945"),
    user_agent: "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    device: &[("deviceMake", "Apple"), ("deviceModel", "iPhone16,2"), ("osName", "iPhone"), ("osVersion", "18.3.2.22D82")],
    sdk: None,
};

pub(crate) const VISIONOS: Profile = Profile {
    name: "VISIONOS",
    number: 101,
    origin: ORIGIN,
    version: Some("1.02"),
    user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
    device: &[("deviceMake", "Apple"), ("deviceModel", "RealityDevice17,1"), ("osName", "visionOS"), ("osVersion", "26.5.23O471")],
    sdk: None,
};

/// Куки и номер аккаунта для запроса от имени пользователя.
#[derive(Clone)]
pub(crate) struct Credentials {
    pub cookies: Cookies,
    pub authuser: u32,
    pub page_id: Option<String>,
}

pub(crate) struct Reply {
    pub json: Value,
    pub set_cookies: Vec<String>,
}

pub(crate) struct Api {
    http: Mutex<reqwest::Client>,
    /// Тесты подменяют адрес на локальный.
    pub base: String,
    /// Анонимный номер посетителя: без него YouTube не продолжает списки и чаще считает нас ботом.
    visitor: Arc<Mutex<Option<String>>>,
}

fn client(base: &str) -> Result<reqwest::Client> {
    // Провайдер уже мог выбрать кто-то другой — это не ошибка.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(2)
        // Удачное соединение бережём между треками: на новом YouTube может замолчать.
        .pool_idle_timeout(Duration::from_secs(10 * 60))
        .http2_keep_alive_interval(Duration::from_secs(30))
        .http2_keep_alive_timeout(Duration::from_secs(5))
        .http2_keep_alive_while_idle(true)
        // Перенаправление от API — это всегда отказ, и куки по нему слать незачем.
        .redirect(reqwest::redirect::Policy::none());
    #[cfg(target_os = "android")]
    let builder =
        builder.tls_certs_only(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().filter_map(|der| reqwest::Certificate::from_der(der).ok()));
    #[cfg(not(test))]
    let _ = base;
    #[cfg(test)]
    let builder = if base == ORIGIN { builder } else { builder.no_proxy() };
    builder.build().map_err(|_| Error::Other("не удалось создать HTTP-клиент".into()))
}

impl Api {
    pub fn new(base: &str) -> Result<Self> {
        let http = Mutex::new(client(base)?);
        Ok(Self { http, base: base.to_owned(), visitor: Arc::default() })
    }

    /// Тот же посетитель, но своё новое соединение.
    pub fn fork(&self) -> Result<Self> {
        Ok(Self { http: Mutex::new(client(&self.base)?), base: self.base.clone(), visitor: self.visitor.clone() })
    }

    /// Дальше работать через соединение `other`.
    pub fn adopt(&self, other: &Self) {
        let http = other.http();
        *self.http.lock().unwrap_or_else(|e| e.into_inner()) = http;
    }

    pub fn http(&self) -> reqwest::Client {
        self.http.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Начать новые соединения. За прокси или VPN с несколькими выходами YouTube отказывает конкретному выходу,
    /// и на старом соединении отказ повторялся бы вечно.
    pub fn reconnect(&self) {
        if let Ok(http) = client(&self.base) {
            *self.http.lock().unwrap_or_else(|e| e.into_inner()) = http;
        }
    }

    pub async fn post(
        &self,
        profile: &Profile,
        endpoint: &str,
        body: Map<String, Value>,
        credentials: Option<&Credentials>,
    ) -> Result<Reply> {
        let result = self.send(profile, endpoint, body.clone(), credentials).await;
        if !matches!(result, Err(Error::RateLimited { retry_after_secs: None })) {
            return result;
        }
        self.reconnect();
        // Плеер повторяет сам, с другим клиентом. Отклонённый запрос YouTube не выполнял, повторять его безопасно.
        if endpoint == "player" { result } else { self.send(profile, endpoint, body, credentials).await }
    }

    async fn send(
        &self,
        profile: &Profile,
        endpoint: &str,
        mut body: Map<String, Value>,
        credentials: Option<&Credentials>,
    ) -> Result<Reply> {
        let major = if profile.number == 1 { 2 } else { 1 };
        let version = profile.version.map_or_else(|| web_version(major), str::to_owned);
        let visitor = self.visitor.lock().unwrap_or_else(|e| e.into_inner()).clone();

        let mut client = Map::new();
        client.insert("clientName".into(), profile.name.into());
        client.insert("clientVersion".into(), version.clone().into());
        client.insert("hl".into(), "ru".into());
        for (key, value) in profile.device {
            client.insert((*key).into(), (*value).into());
        }
        if let Some(sdk) = profile.sdk {
            client.insert("androidSdkVersion".into(), sdk.into());
        }
        if let Some(visitor) = &visitor {
            client.insert("visitorData".into(), visitor.clone().into());
        }
        body.insert("context".into(), json!({ "client": client }));

        let mut request = self
            .http()
            .post(format!("{}/youtubei/v1/{endpoint}?prettyPrint=false", self.host(profile.origin)))
            .header("Content-Type", "application/json")
            .header("User-Agent", profile.user_agent)
            .header("X-Youtube-Client-Name", profile.number.to_string())
            .header("X-Youtube-Client-Version", &version);
        // Мобильные клиенты (IOS / Android / visionOS) не шлют заголовок `Origin`: с ним WAF YouTube отвечает 403 Sorry.
        if credentials.is_some() || profile.device.is_empty() {
            request = request.header("Origin", profile.origin);
        }
        if let Some(visitor) = &visitor {
            request = request.header("X-Goog-Visitor-Id", visitor);
        }
        if let Some(c) = credentials {
            request = request
                .header("Cookie", sensitive(&c.cookies.header())?)
                .header("X-Origin", profile.origin)
                .header("X-Goog-AuthUser", c.authuser.to_string());
            if let Some(hash) = c.cookies.authorization(unix_time(), profile.origin) {
                request = request.header("Authorization", sensitive(&hash)?);
            }
            if let Some(page) = &c.page_id {
                request = request.header("X-Goog-PageId", page);
            }
        }

        let response = request.body(Value::Object(body).to_string()).send().await.map_err(network)?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok());
        if status != 200 {
            let retry_after = header("retry-after").and_then(|v| v.parse().ok());
            let sorry_redirect = header("location").is_some_and(|v| v.contains("/sorry"));
            let text = response.text().await.unwrap_or_default();
            let sorry = sorry_redirect || text.contains("automated queries") || text.contains("/sorry/");
            return Err(status_error(status, sorry, retry_after, credentials.is_some()));
        }
        let set_cookies = response.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok().map(str::to_owned)).collect();
        let bytes = response.bytes().await.map_err(network)?;
        let json: Value = serde_json::from_slice(&bytes).map_err(|_| Error::ServiceChanged("ответ не похож на JSON".into()))?;

        if let Some(new) = json.pointer("/responseContext/visitorData").and_then(Value::as_str) {
            self.visitor.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| new.to_owned());
        }
        // YouTube не отвечает ошибкой на протухшие куки, а молча отдаёт анонимную страницу.
        if credentials.is_some() && logged_out(&json) {
            return Err(Error::AuthRequired);
        }
        Ok(Reply { json, set_cookies })
    }

    /// Адрес сайта; в тестах все сайты заменяет локальный сервер.
    pub fn host<'a>(&'a self, origin: &'a str) -> &'a str {
        if self.base == ORIGIN { origin } else { &self.base }
    }

    pub fn has_visitor(&self) -> bool {
        self.visitor.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Посетитель привязан к аккаунту: после входа и выхода берём нового.
    pub fn forget_visitor(&self) {
        *self.visitor.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn sensitive(value: &str) -> Result<reqwest::header::HeaderValue> {
    let mut header =
        reqwest::header::HeaderValue::from_str(value).map_err(|_| Error::InvalidInput("В cookie есть недопустимые символы".into()))?;
    header.set_sensitive(true);
    Ok(header)
}

/// Текст ошибки `reqwest` не передаём дальше: в нём может быть адрес.
pub(crate) fn network(error: reqwest::Error) -> Error {
    if error.is_builder() { Error::Other("не удалось составить запрос".into()) } else { Error::Offline }
}

fn status_error(status: u16, sorry: bool, retry_after_secs: Option<u64>, signed_in: bool) -> Error {
    match status {
        _ if sorry => Error::RateLimited { retry_after_secs },
        429 => Error::RateLimited { retry_after_secs },
        401 => Error::AuthRequired,
        403 if signed_in => Error::Unavailable("YouTube не разрешил это действие".into()),
        403 => Error::Unavailable("YouTube отклонил запрос".into()),
        404 => Error::Unavailable("не найдено".into()),
        500.. => Error::Unavailable("YouTube временно не отвечает".into()),
        _ => Error::ServiceChanged(format!("неожиданный ответ {status}")),
    }
}

fn logged_out(json: &Value) -> bool {
    let services = json.pointer("/responseContext/serviceTrackingParams").and_then(Value::as_array);
    let mut saw_zero = false;
    for p in services.into_iter().flatten().filter_map(|s| s.get("params").and_then(Value::as_array)).flatten() {
        if p["key"] == "logged_in" {
            if p["value"] == "1" {
                return false;
            }
            if p["value"] == "0" {
                saw_zero = true;
            }
        }
    }
    saw_zero
}

pub(crate) fn unix_time() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `1.ГГГГММДД.01.00` (WEB_REMIX) или `2.ГГГГММДД.01.00` (WEB): так версия не устаревает.
fn web_version(major: u8) -> String {
    let (y, m, d) = civil_date(unix_time() / 86_400);
    format!("{major}.{y:04}{m:02}{d:02}.01.00")
}

/// Дата по числу дней с 1970-01-01 (алгоритм Говарда Хиннанта).
fn civil_date(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + u64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(civil_date(0), (1970, 1, 1));
        assert_eq!(civil_date(19_782), (2024, 2, 29));
        assert_eq!(civil_date(20_816), (2026, 12, 29));
    }

    #[test]
    fn refusals() {
        assert_eq!(status_error(403, true, None, true), Error::RateLimited { retry_after_secs: None });
        assert_eq!(status_error(429, false, Some(7), false), Error::RateLimited { retry_after_secs: Some(7) });
        assert_eq!(status_error(401, false, None, true), Error::AuthRequired);
    }

    #[test]
    fn logged_out_marker() {
        let page = |v| json!({"responseContext":{"serviceTrackingParams":[{"params":[{"key":"logged_in","value":v}]}]}});
        assert!(logged_out(&page("0")));
        assert!(!logged_out(&page("1")));
        assert!(!logged_out(&json!({})));
    }
}
