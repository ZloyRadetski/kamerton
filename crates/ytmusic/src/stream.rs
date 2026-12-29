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

/// Без защитного токена (PO token) YouTube часто отдаёт лишь первый мегабайт, дальше 403.
const PROBE_AT: u64 = 1 << 20;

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

/// Клиенты без cookie: прямые AAC-потоки и запасные клиенты с расшифровкой.
const ANONYMOUS: [Plan; 6] = [
    anon(&IOS, None),
    anon(&ANDROID_VR, None),
    anon(&IOS_PRODUCER, None),
    anon(&VISIONOS, None),
    anon(&TV_SIMPLY, Some(Build::Tv)),
    anon(&WEB_SAFARI, Some(Build::Web)),
];

/// С Premium веб-плеер отдаёт 256 кбит/с AAC без PO-токена.
const PREMIUM: [Plan; 3] = [
    personal(&WEB, Build::Web),
    personal(&TV, Build::Tv),
    personal(&TV_SIMPLY, Build::Tv),
];

/// На бесплатном тарифе начинаем с прямого `IOS` / `ANDROID_VR` (мгновенный AAC без JS и без SABR),
/// затем пробуем вошедшие клиенты (на случай возрастных ограничений) и остальные анонимные.
const FREE: [Plan; 9] = [
    anon(&IOS, None),
    anon(&ANDROID_VR, None),
    personal(&TV, Build::Tv),
    personal(&TV_SIMPLY, Build::Tv),
    personal(&WEB, Build::Web),
    anon(&IOS_PRODUCER, None),
    anon(&VISIONOS, None),
    anon(&TV_SIMPLY, Some(Build::Tv)),
    anon(&WEB_SAFARI, Some(Build::Web)),
];

pub(crate) async fn resolve(service: &YtMusic, video: &str) -> Result<AudioStream> {
    let free = matches!(service.auth(), AuthState::SignedIn { premium: Some(false), .. });
    let plans: Vec<Plan> = match service.auth() {
        AuthState::SignedIn { premium: Some(false), .. } => FREE.to_vec(),
        AuthState::SignedIn { .. } => PREMIUM.iter().chain(&ANONYMOUS).copied().collect(),
        AuthState::SignedOut => ANONYMOUS.to_vec(),
    };
    let mut failure = None;
    for plan in plans {
        match attempt(service, plan, video).await {
            Ok(stream) => return Ok(stream),
            // Дело не в клиенте: следующий не поможет, а лишний запрос только навредит.
            Err(error @ (Error::Offline | Error::RateLimited { .. })) => return Err(error),
            // На платном тарифе протухший вход сообщаем сразу, на бесплатном — играем через анонимного клиента.
            Err(Error::AuthRequired) if plan.profile.name == WEB.name && !free => return Err(Error::AuthRequired),
            Err(Error::AuthRequired) => {
                tracing::debug!(client = plan.profile.name, "клиент потребовал вход, пробуем следующий");
            }
            Err(error) => {
                tracing::debug!(client = plan.profile.name, %error, "клиент не дал поток");
                if plan.signed_in || failure.is_none() {
                    failure = Some(error);
                }
            }
        }
    }
    Err(failure.unwrap_or_else(|| Error::Unavailable("YouTube не дал звук этого трека".into())))
}

async fn attempt(service: &YtMusic, plan: Plan, video: &str) -> Result<AudioStream> {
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
    let response = if plan.signed_in {
        service.personal(profile, "player", body).await?
    } else {
        service.anonymous(profile, "player", body).await?
    };
    check_playable(&response).inspect_err(|_| {
        // Отказ «ты бот» часто привязан к номеру посетителя.
        if !plan.signed_in && response["playabilityStatus"]["status"] == "LOGIN_REQUIRED" {
            api.forget_visitor();
        }
    })?;
    if response["videoDetails"]["videoId"].as_str().is_some_and(|id| id != video) {
        return Err(Error::Unavailable("YouTube подменил трек".into()));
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

async fn probe(api: &Api, profile: &Profile, url: &str, length: Option<u64>) -> Result<()> {
    let at = if length.is_some_and(|l| l <= PROBE_AT + 1) { 0 } else { PROBE_AT };
    let response = api
        .http
        .get(url)
        .header("User-Agent", profile.user_agent)
        .header("Range", format!("bytes={at}-{}", at + 1))
        .send()
        .await
        .map_err(network)?;
    match response.status().as_u16() {
        200 | 206 => Ok(()),
        429 => Err(Error::RateLimited { retry_after_secs: None }),
        // Файл короче мегабайта, а длину не сказали.
        416 => Ok(()),
        _ => Err(Error::Unavailable("YouTube отдаёт только начало трека: без защитного токена целиком его не скачать".into())),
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
