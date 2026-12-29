//! Адрес звука для нашего плеера. Вошедшему пользователю YouTube даёт весь трек, но адрес надо
//! расшифровать скриптом плеера. Без входа пробуем клиентов с прямыми адресами. В обоих случаях
//! проверяем, что скачать можно не только начало.

use crate::YtMusic;
use crate::cipher::{Build, Player};
use crate::innertube::{ANDROID_VR, Api, IOS, IOS_PRODUCER, Profile, TV, TV_SIMPLY, VISIONOS, WEB, WEB_SAFARI, network};
use crate::parse::{array, text};
use kamerton_core::{AudioStream, AuthState, Error, Result, Service};
use reqwest::Url;
use serde_json::{Value, json};
use std::time::Duration;

/// Где проверять ссылку, если длину файла не сказали.
const PROBE_AT: u64 = 2 << 20;
/// Сколько ждать прямых клиентов в каждом круге. Отказы «вы не бот» и «слишком много запросов» относятся к соединению,
/// поэтому перед повтором открываем новое. Обычный ответ приходит за доли секунды, а с отказом YouTube тянет
/// до 10 секунд, поэтому сначала ждём мало. Всё вместе должно уложиться в 30 секунд, которые даёт плеер.
const WAITS: [Duration; 4] =
    [Duration::from_millis(1200), Duration::from_millis(1200), Duration::from_millis(2500), Duration::from_millis(5000)];
/// Столько явных «слишком много запросов» терпим, прежде чем считать блокировку настоящей.
const LIMITED: usize = 3;
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 400 });

#[derive(Clone, Copy)]
struct Plan {
    profile: &'static Profile,
    build: Option<Build>,
    signed_in: bool,
}

const fn anon(profile: &'static Profile, build: Option<Build>) -> Plan {
    Plan { profile, build, signed_in: false }
}

const fn personal(profile: &'static Profile, build: Build) -> Plan {
    Plan { profile, build: Some(build), signed_in: true }
}

/// Прямые AAC-потоки, которые без PO-токена скачиваются целиком.
const DIRECT: [Plan; 2] = [anon(&VISIONOS, None), anon(&IOS_PRODUCER, None)];

/// Запасные клиенты без cookie. `IOS` и `ANDROID_VR` без PO-токена обычно обрываются
/// после первого мегабайта (около минуты звука), поэтому годятся только для коротких треков.
const FALLBACK: [Plan; 4] =
    [anon(&IOS, None), anon(&ANDROID_VR, None), anon(&TV_SIMPLY, Some(Build::Tv)), anon(&WEB_SAFARI, Some(Build::Web))];

/// С Premium веб-плеер отдаёт 256 кбит/с AAC без PO-токена.
const PREMIUM: [Plan; 3] = [personal(&WEB, Build::Web), personal(&TV, Build::Tv), personal(&TV_SIMPLY, Build::Tv)];

/// На бесплатном тарифе вход нужен, только когда анонимно не вышло (например, возрастное ограничение).
const FREE: [Plan; 3] = [personal(&TV, Build::Tv), personal(&TV_SIMPLY, Build::Tv), personal(&WEB, Build::Web)];

/// Почему клиент не дал поток.
struct Refusal {
    error: Error,
    /// Отказ случайный: тот же запрос стоит повторить.
    again: bool,
}

impl From<Error> for Refusal {
    fn from(error: Error) -> Self {
        Self { error, again: false }
    }
}

pub(crate) async fn resolve(service: &YtMusic, video: &str) -> Result<AudioStream> {
    let free = matches!(service.auth(), AuthState::SignedIn { premium: Some(false), .. });
    let (before, after): (&'static [Plan], &'static [Plan]) = match service.auth() {
        AuthState::SignedIn { premium: Some(false), .. } => (&[], &FREE),
        AuthState::SignedIn { .. } => (&PREMIUM, &[]),
        AuthState::SignedOut => (&[], &[]),
    };
    let direct = WAITS.iter().enumerate().flat_map(|(round, wait)| DIRECT.map(|plan| (round, plan, Some(*wait))));
    let once = |plans: &'static [Plan]| plans.iter().map(|plan| (0, *plan, None));
    // Клиенты, которым повтор не поможет.
    let mut hopeless = vec![];
    let mut limited = 0;
    let mut failure = None;
    for (round, plan, wait) in once(before).chain(direct).chain(once(after)).chain(once(&FALLBACK)) {
        if round > 0 {
            if hopeless.contains(&plan.profile.name) {
                continue;
            }
            tokio::time::sleep(PAUSE).await;
        }
        if !plan.signed_in {
            ensure_visitor(service).await?;
        }
        let work = attempt(service, plan, video);
        let result = match wait {
            Some(wait) => tokio::time::timeout(wait, work).await.unwrap_or_else(|_| {
                Err(Refusal { error: Error::Unavailable("YouTube слишком долго отвечает".into()), again: true })
            }),
            None => work.await,
        };
        let error = match result {
            Ok(stream) => return Ok(stream),
            Err(Refusal { error, again }) => {
                let limit = matches!(error, Error::RateLimited { retry_after_secs: None });
                limited += usize::from(limit);
                if again {
                    service.api.reconnect();
                } else if !limit {
                    hopeless.push(plan.profile.name);
                }
                error
            }
        };
        match error {
            Error::RateLimited { retry_after_secs: None } if limited < LIMITED => {
                tracing::debug!(client = plan.profile.name, "слишком много запросов, пробуем следующий");
                failure.get_or_insert(error);
            }
            // Дело не в клиенте: следующий не поможет, а лишний запрос только навредит.
            Error::Offline | Error::RateLimited { .. } => return Err(error),
            // На платном тарифе протухший вход сообщаем сразу, на бесплатном — играем через анонимного клиента.
            Error::AuthRequired if plan.profile.name == WEB.name && !free => return Err(Error::AuthRequired),
            Error::AuthRequired => {
                tracing::debug!(client = plan.profile.name, "клиент потребовал вход, пробуем следующий");
            }
            error => {
                tracing::debug!(client = plan.profile.name, %error, "клиент не дал поток");
                if plan.signed_in || failure.is_none() {
                    failure = Some(error);
                }
            }
        }
    }
    // Все попытки впустую: возможно, YouTube невзлюбил именно этот номер посетителя.
    service.api.forget_visitor();
    Err(failure.unwrap_or_else(|| Error::Unavailable("YouTube не дал звук этого трека".into())))
}

async fn attempt(service: &YtMusic, plan: Plan, video: &str) -> std::result::Result<AudioStream, Refusal> {
    let api = &service.api;
    let profile = plan.profile;
    let mut body = json!({ "videoId": video, "contentCheckOk": true, "racyCheckOk": true });
    let player = match plan.build {
        Some(build) => {
            let player = service.cipher.player(api, build).await?;
            body["playbackContext"] =
                json!({ "contentPlaybackContext": { "html5Preference": "HTML5_PREF_WANTS", "signatureTimestamp": player.sts } });
            Some(player)
        }
        None => None,
    };
    let response =
        if plan.signed_in { service.personal(profile, "player", body).await? } else { service.anonymous(profile, "player", body).await? };
    check_playable(&response).map_err(|error| Refusal { again: !plan.signed_in && suspects_bot(&response), error })?;
    if response["videoDetails"]["videoId"].as_str().is_some_and(|id| id != video) {
        return Err(Error::Unavailable("YouTube подменил трек".into()).into());
    }
    let streaming = &response["streamingData"];
    let format = pick(streaming, player.is_some()).ok_or_else(|| {
        Error::Unavailable(if streaming["serverAbrStreamingUrl"].is_string() {
            "YouTube отдал трек только в своём закрытом формате (SABR)".into()
        } else {
            "у трека нет звука в AAC".into()
        })
    })?;
    let url = match &player {
        Some(player) => open_url(service, player, format).await?,
        None => format["url"].as_str().unwrap_or_default().to_owned(),
    };
    let content_length = format["contentLength"].as_str().and_then(|v| v.parse().ok());
    let duration_ms = format["approxDurationMs"]
        .as_str()
        .and_then(|v| v.parse().ok())
        .or_else(|| response["videoDetails"]["lengthSeconds"].as_str()?.parse::<u64>().ok().map(|s| s * 1000));

    probe(api, profile, &url, content_length).await?;
    Ok(AudioStream {
        url,
        headers: vec![("User-Agent".into(), profile.user_agent.into())],
        mime: format["mimeType"].as_str().unwrap_or("audio/mp4").to_owned(),
        content_length,
        duration_ms,
    })
}

/// Без номера посетителя YouTube почти всегда считает нас ботом. Обычно номер уже есть: его дала главная страница.
async fn ensure_visitor(service: &YtMusic) -> Result<()> {
    if service.api.has_visitor() {
        return Ok(());
    }
    let ask = || service.anonymous(&WEB, "browse", json!({ "browseId": "FEmusic_home" }));
    let mut reply = tokio::time::timeout(WAITS[2], ask()).await;
    if reply.is_err() {
        service.api.reconnect();
        reply = tokio::time::timeout(WAITS[3], ask()).await;
    }
    match reply {
        Ok(Err(error @ (Error::Offline | Error::RateLimited { .. }))) => Err(error),
        // Без номера шансы хуже, но они есть.
        _ => Ok(()),
    }
}

/// `LOGIN_REQUIRED` бывает и из-за возраста или закрытого видео: там повтор не поможет.
fn suspects_bot(response: &Value) -> bool {
    let status = &response["playabilityStatus"];
    // Язык ответа задаём мы сами (`hl`), но английский текст тоже встречается.
    let reason = status["reason"].as_str().unwrap_or_default().to_lowercase();
    status["status"] == "LOGIN_REQUIRED" && (reason.contains("бот") || reason.contains("bot"))
}

/// Готовый адрес из `url` или `signatureCipher`: подпись и `n` считает скрипт плеера.
async fn open_url(service: &YtMusic, player: &Player, format: &Value) -> Result<String> {
    let unreadable = || Error::ServiceChanged("адрес звука YouTube не разобрать".into());
    let (address, signature) = match format["url"].as_str() {
        Some(url) => (url.to_owned(), None),
        None => {
            let (mut url, mut sig, mut name) = (None, None, "signature".to_owned());
            // Строка устроена как параметры адреса, поэтому разбираем её как адрес.
            let cipher = Url::parse(&format!("http://x/?{}", cipher(format).unwrap_or_default())).map_err(|_| unreadable())?;
            for (key, value) in cipher.query_pairs() {
                match &*key {
                    "url" => url = Some(value.into_owned()),
                    "s" => sig = Some(value.into_owned()),
                    "sp" => name = value.into_owned(),
                    _ => {}
                }
            }
            (url.ok_or_else(unreadable)?, sig.map(|sig| (name, sig)))
        }
    };
    let mut url = Url::parse(&address).map_err(|_| unreadable())?;
    let n = url.query_pairs().find(|(key, _)| key == "n").map(|(_, value)| value.into_owned());
    let (name, sig) = signature.unzip();
    let solved = service.cipher.solve(player, n, sig).await?;
    if let Some(n) = solved.n {
        let rest: Vec<(String, String)> = url.query_pairs().filter(|(key, _)| key != "n").map(|(k, v)| (k.into(), v.into())).collect();
        url.query_pairs_mut().clear().extend_pairs(rest).append_pair("n", &n);
    }
    if let (Some(name), Some(sig)) = (name, solved.sig) {
        url.query_pairs_mut().append_pair(&name, &sig);
    }
    Ok(url.into())
}

fn cipher(format: &Value) -> Option<&str> {
    format["signatureCipher"].as_str().or_else(|| format["cipher"].as_str())
}

fn check_playable(response: &Value) -> Result<()> {
    let status = &response["playabilityStatus"];
    match status["status"].as_str() {
        Some("OK") => Ok(()),
        Some(state) => {
            let reason = status["reason"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| text(&status["errorScreen"]["playerErrorMessageRenderer"]["reason"]));
            let reason = if reason.is_empty() { state.to_owned() } else { reason };
            Err(Error::Unavailable(reason))
        }
        None => Err(Error::ServiceChanged("ответ плеера без статуса".into())),
    }
}

/// Лучший AAC только со звуком (обычный предпочтительнее DRC); если такого нет — маленький mp4 с видео.
/// Зашифрованные адреса годятся, только если есть чем их открыть.
fn pick(streaming: &Value, ciphered: bool) -> Option<&Value> {
    let usable = |f: &&Value| {
        (f["url"].is_string() || ciphered && cipher(f).is_some())
            && f["drmFamilies"].is_null()
            && f["audioTrack"]["audioIsDefault"] != false
    };
    let audio = array(&streaming["adaptiveFormats"])
        .iter()
        .filter(usable)
        .filter(|f| f["mimeType"].as_str().is_some_and(|m| m.starts_with("audio/mp4") && m.contains("mp4a")))
        .max_by_key(|f| (f["isDrc"] != true, f["bitrate"].as_u64()));
    audio.or_else(|| array(&streaming["formats"]).iter().filter(usable).find(|f| f["itag"] == 18))
}

/// Без PO-токена YouTube может отдать только начало, дальше 403. Граница плавает чуть за первым мегабайтом,
/// поэтому спрашиваем самый конец файла.
async fn probe(api: &Api, profile: &Profile, url: &str, length: Option<u64>) -> std::result::Result<(), Refusal> {
    let at = length.map_or(PROBE_AT, |length| length.saturating_sub(2));
    let response = api
        .http()
        .get(url)
        .header("User-Agent", profile.user_agent)
        .header("Range", format!("bytes={at}-{}", at + 1))
        .send()
        .await
        .map_err(network)?;
    match response.status().as_u16() {
        200 | 206 => Ok(()),
        429 => Err(Error::RateLimited { retry_after_secs: None }.into()),
        // Файл короче, а длину не сказали.
        416 => Ok(()),
        _ => Err(Refusal {
            error: Error::Unavailable("YouTube отдаёт только начало трека: без защитного токена целиком его не скачать".into()),
            again: true,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_aac_audio() {
        let data = json!({"adaptiveFormats":[
            {"itag":251,"mimeType":"audio/webm; codecs=\"opus\"","bitrate":160_000,"url":"a"},
            {"itag":139,"mimeType":"audio/mp4; codecs=\"mp4a.40.5\"","bitrate":49_000,"url":"b"},
            {"itag":140,"mimeType":"audio/mp4; codecs=\"mp4a.40.2\"","bitrate":130_000,"url":"c"},
            {"itag":141,"mimeType":"audio/mp4; codecs=\"mp4a.40.2\"","bitrate":260_000,"signatureCipher":"s=1"},
            {"itag":140,"mimeType":"audio/mp4; codecs=\"mp4a.40.2\"","bitrate":900_000,"url":"d","isDrc":true}
        ],"formats":[{"itag":18,"mimeType":"video/mp4","url":"e"}]});
        assert_eq!(pick(&data, false).unwrap()["url"], "c");
        assert_eq!(pick(&data, true).unwrap()["itag"], 141);
        let muxed = json!({"formats":[{"itag":18,"mimeType":"video/mp4","url":"e"}]});
        assert_eq!(pick(&muxed, false).unwrap()["url"], "e");
        assert!(pick(&json!({}), true).is_none());
    }

    #[test]
    fn playability() {
        assert!(check_playable(&json!({"playabilityStatus":{"status":"OK"}})).is_ok());
        let refused = json!({"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Войдите"}});
        assert_eq!(check_playable(&refused), Err(Error::Unavailable("Войдите".into())));
        assert!(matches!(check_playable(&json!({})), Err(Error::ServiceChanged(_))));
    }
}
