//! Адрес звука для нашего плеера. Вошедшему пользователю YouTube даёт весь трек, но адрес надо
//! расшифровать скриптом плеера. Без входа пробуем клиентов с прямыми адресами. В обоих случаях
//! проверяем, что скачать можно не только начало.

use crate::YtMusic;
use crate::cipher::{Build, Player};
use crate::innertube::{ANDROID_VR, Api, IOS, IOS_PRODUCER, Profile, TV, TV_SIMPLY, VISIONOS, WEB, WEB_SAFARI, network};
use crate::parse::{array, text};
use kamerton_core::{AudioStream, AuthState, Clip, Error, Result, Service};
use reqwest::Url;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{task::JoinSet, time::Instant};

/// Где проверять ссылку, если длину файла не сказали.
const PROBE_AT: u64 = 2 << 20;
/// Столько переадресаций подряд проходим, проверяя ссылку.
const REDIRECTS: usize = 3;
/// Сколько ждать прямых клиентов в каждом круге. Отказы «вы не бот» и «слишком много запросов» относятся к соединению,
/// а на неудачном соединении YouTube может молчать до 10 секунд. Обычный ответ приходит за доли секунды.
/// Всё вместе должно уложиться в 30 секунд, которые даёт плеер.
const WAITS: [Duration; 4] =
    [Duration::from_millis(2500), Duration::from_millis(2500), Duration::from_millis(2500), Duration::from_millis(5000)];
/// Молчит дольше — не ждём, а пробуем рядом следующего на новом соединении.
const HEDGE: Duration = Duration::from_millis(500);
/// Больше запросов сразу не держим, чтобы не злить YouTube.
const AT_ONCE: usize = 3;
const VISITOR_WAITS: [Duration; 2] = [Duration::from_millis(1200), Duration::from_millis(5000)];
/// Адрес перестаём использовать заранее: трек ещё должен успеть доиграть.
const SPARE: Duration = Duration::from_secs(15 * 60);
/// Столько не повторяем анонимных клиентов при активном входе после их провала (например, проверка «вы не бот»).
const ANON_RETRY: Duration = Duration::from_secs(20 * 60);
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

/// Что берём из ответа плеера.
#[derive(Clone, Copy)]
enum Want {
    Sound,
    /// Картинка без звука, меньшая сторона не больше этой.
    Picture(u32),
}

/// Рабочий адрес и какой это был формат.
struct Opened {
    stream: AudioStream,
    format: Value,
}

/// Почему клиент не дал поток.
struct Refusal {
    error: Error,
    /// Отказ случайный: тот же запрос стоит повторить.
    again: bool,
    /// Отказ относится к соединению API (а не к CDN потока) — имеет смысл переподключиться.
    reconnect: bool,
}

impl From<Error> for Refusal {
    fn from(error: Error) -> Self {
        Self { error, again: false, reconnect: false }
    }
}

fn anon_is_blocked(service: &YtMusic) -> bool {
    service.anon_blocked.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|at| at.elapsed() < ANON_RETRY)
}

fn mark_anon_blocked(service: &YtMusic) {
    *service.anon_blocked.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
}

fn clear_anon_blocked(service: &YtMusic) {
    *service.anon_blocked.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Что известно после неудачных попыток.
struct Tries {
    want: Want,
    free: bool,
    limited: usize,
    failure: Option<Error>,
}

impl Tries {
    /// Учесть отказ. `Err` — пробовать дальше незачем.
    fn refused(&mut self, plan: Plan, error: Error) -> Result<()> {
        let client = plan.profile.name;
        self.limited += usize::from(matches!(error, Error::RateLimited { retry_after_secs: None }));
        match error {
            Error::RateLimited { retry_after_secs: None } if self.limited < LIMITED => {
                tracing::debug!(client, "слишком много запросов, пробуем следующий");
                self.failure.get_or_insert(error);
            }
            // Дело не в клиенте: следующий не поможет, а лишний запрос только навредит.
            Error::Offline | Error::RateLimited { .. } => return Err(error),
            // На платном тарифе протухший вход сообщаем сразу, на бесплатном — играем через анонимного клиента.
            Error::AuthRequired if client == WEB.name && !self.free => return Err(Error::AuthRequired),
            Error::AuthRequired => tracing::debug!(client, "клиент потребовал вход, пробуем следующий"),
            error => {
                tracing::debug!(client, %error, "клиент не дал поток");
                if plan.signed_in || self.failure.is_none() {
                    self.failure = Some(error);
                }
            }
        }
        Ok(())
    }

    /// Клиенты по очереди, каждый по одному разу. Для вошедших сначала пробуем последнего сработавшего.
    async fn each(
        &mut self,
        service: &YtMusic,
        plans: &[Plan],
        video: &str,
        media: Option<&reqwest::Client>,
    ) -> Result<Option<Opened>> {
        let lead = service.signed_lead.load(Relaxed);
        let first = (lead != 0).then(|| plans.iter().position(|p| p.signed_in && p.profile.number == lead)).flatten();
        let ordered = first.into_iter().chain((0..plans.len()).filter(|&i| Some(i) != first)).map(|i| plans[i]);
        for plan in ordered {
            if !plan.signed_in {
                ensure_visitor(&service.api).await?;
            }
            match attempt(service, plan, video, self.want, media).await {
                Ok(stream) => {
                    if plan.signed_in {
                        service.signed_lead.store(plan.profile.number, Relaxed);
                    }
                    return Ok(Some(stream));
                }
                Err(Refusal { error, reconnect, .. }) => {
                    if reconnect {
                        service.api.reconnect();
                    }
                    self.refused(plan, error)?;
                }
            }
        }
        Ok(None)
    }

    /// Прямые клиенты наперегонки: побеждает первый, кто дал рабочий адрес. Его соединение оставляем для следующих треков.
    /// Когда за гонкой есть авторизованный запасной путь (`has_fallback`), не крутим лишние круги при отказе «вы не бот».
    async fn race(&mut self, service: &YtMusic, video: &str, has_fallback: bool) -> Result<Option<Opened>> {
        ensure_visitor(&service.api).await?;
        let want = self.want;
        let lead = service.lead.load(Relaxed);
        let rounds = if has_fallback { 1 } else { WAITS.len() };
        let mut queue = (0..rounds).flat_map(|round| (0..DIRECT.len()).map(move |i| (round, (lead + i) % DIRECT.len()))).peekable();
        // Клиенты, которым повтор не поможет.
        let mut hopeless = vec![];
        let mut running = JoinSet::new();
        let mut stale = false;
        let mut reconnect_api = false;
        let mut due = Instant::now();
        loop {
            while queue.next_if(|(round, i)| *round > 0 && hopeless.contains(i)).is_some() {}
            let more = queue.peek().is_some();
            if !more && running.is_empty() {
                break;
            }
            tokio::select! {
                biased;
                Some(done) = running.join_next(), if !running.is_empty() => {
                    let (i, api, result): (usize, Arc<Api>, std::result::Result<Opened, Refusal>) =
                        done.map_err(|_| Error::Other("запрос адреса прервался".into()))?;
                    let Refusal { error, again, reconnect } = match result {
                        Ok(stream) => {
                            service.lead.store(i, Relaxed);
                            service.api.adopt(&api);
                            return Ok(Some(stream));
                        }
                        Err(refusal) => refusal,
                    };
                    stale |= again;
                    reconnect_api |= reconnect;
                    if !again && !matches!(error, Error::RateLimited { retry_after_secs: None } | Error::Offline) {
                        hopeless.push(i);
                    }
                    // Оборвалось одно соединение, но другие ещё живы.
                    if !(error == Error::Offline && !running.is_empty()) {
                        self.refused(DIRECT[i], error)?;
                    }
                    let pause = if queue.peek().is_some_and(|(round, _)| *round > 0) { PAUSE } else { Duration::ZERO };
                    due = due.min(Instant::now() + pause);
                }
                () = tokio::time::sleep_until(due), if more && running.len() < AT_ONCE => {
                    let Some((round, i)) = queue.next() else { continue };
                    let api = if stale || !running.is_empty() { Arc::new(service.api.fork()?) } else { service.api.clone() };
                    // Только первая попытка: после отказа или рядом с молчащей проверяем на новом соединении.
                    let media = service.media.get().filter(|_| !stale && running.is_empty()).cloned();
                    let video = video.to_owned();
                    running.spawn(async move {
                        let result = tokio::time::timeout(WAITS[round], direct(&api, DIRECT[i].profile, &video, want, media.as_ref())).await.unwrap_or_else(|_| {
                            Err(Refusal { error: Error::Unavailable("YouTube слишком долго отвечает".into()), again: true, reconnect: true })
                        });
                        (i, api, result)
                    });
                    due = Instant::now() + HEDGE;
                }
            }
        }
        if reconnect_api && !has_fallback {
            service.api.reconnect();
        }
        Ok(None)
    }
}

pub(crate) async fn resolve(service: &YtMusic, video: &str) -> Result<AudioStream> {
    let signed_in = matches!(service.auth(), AuthState::SignedIn { .. });
    let free = matches!(service.auth(), AuthState::SignedIn { premium: Some(false), .. });
    let skip_anon = signed_in && anon_is_blocked(service);
    let (before, after): (&[Plan], &[Plan]) = match service.auth() {
        AuthState::SignedIn { premium: Some(false), .. } if skip_anon => (&FREE, &[]),
        AuthState::SignedIn { premium: Some(false), .. } => (&[], &FREE),
        AuthState::SignedIn { .. } => (&PREMIUM, &[]),
        AuthState::SignedOut => (&[], &[]),
    };
    let media = service.media.get();
    let mut tries = Tries { want: Want::Sound, free, limited: 0, failure: None };
    if let Some(found) = tries.each(service, before, video, media).await? {
        return Ok(found.stream);
    }
    if !skip_anon {
        if let Some(found) = tries.race(service, video, !after.is_empty()).await? {
            clear_anon_blocked(service);
            return Ok(found.stream);
        }
        if signed_in {
            mark_anon_blocked(service);
        }
    }
    for plans in [after, &FALLBACK] {
        if let Some(found) = tries.each(service, plans, video, media).await? {
            return Ok(found.stream);
        }
    }
    if skip_anon && let Some(found) = tries.race(service, video, true).await? {
        clear_anon_blocked(service);
        return Ok(found.stream);
    }
    // Все попытки впустую: возможно, YouTube невзлюбил именно этот номер посетителя.
    service.api.forget_visitor();
    Err(tries.failure.unwrap_or_else(|| Error::Unavailable("YouTube не дал звук этого трека".into())))
}

/// Картинка видео без звука.
pub(crate) async fn picture(service: &YtMusic, video: &str, size: u32) -> Result<Clip> {
    let signed_in = matches!(service.auth(), AuthState::SignedIn { .. });
    let skip_anon = signed_in && anon_is_blocked(service);
    let media = service.media.get();
    let mut tries = Tries { want: Want::Picture(size), free: true, limited: 0, failure: None };
    let mut opened = if skip_anon {
        tries.each(service, &FREE, video, media).await?
    } else {
        let found = tries.race(service, video, signed_in).await?;
        if found.is_some() {
            clear_anon_blocked(service);
        } else if signed_in {
            mark_anon_blocked(service);
        }
        found
    };
    if opened.is_none() && signed_in && !skip_anon {
        opened = tries.each(service, &FREE, video, media).await?;
    }
    if opened.is_none() && skip_anon {
        opened = tries.race(service, video, true).await?;
        if opened.is_some() {
            clear_anon_blocked(service);
        }
    }
    let Some(Opened { stream, format }) = opened else {
        return Err(tries.failure.unwrap_or_else(|| Error::Unavailable("YouTube не дал картинку клипа".into())));
    };
    let number = |key: &str| format[key].as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 0);
    let (Some(width), Some(height)) = (number("width"), number("height")) else {
        return Err(Error::ServiceChanged("размер картинки клипа".into()));
    };
    Ok(Clip { url: stream.url, headers: stream.headers, width, height, fps: number("fps").unwrap_or(30), segments: Vec::new() })
}

fn question(video: &str) -> Value {
    json!({ "videoId": video, "contentCheckOk": true, "racyCheckOk": true })
}

async fn attempt(
    service: &YtMusic,
    plan: Plan,
    video: &str,
    want: Want,
    media: Option<&reqwest::Client>,
) -> std::result::Result<Opened, Refusal> {
    let api = &service.api;
    let profile = plan.profile;
    let Some(build) = plan.build else { return direct(api, profile, video, want, media).await };
    let player = service.cipher.player(api, build).await?;
    let mut body = question(video);
    body["playbackContext"] =
        json!({ "contentPlaybackContext": { "html5Preference": "HTML5_PREF_WANTS", "signatureTimestamp": player.sts } });
    let response =
        if plan.signed_in { service.personal(profile, "player", body).await? } else { service.anonymous(profile, "player", body).await? };
    let format = accept(&response, video, want, true, plan.signed_in)?;
    let url = open_url(service, &player, format).await?;
    deliver(api, profile, &response, format, url, media).await
}

/// Клиент с готовыми адресами: без входа и без скрипта плеера.
async fn direct(
    api: &Api,
    profile: &Profile,
    video: &str,
    want: Want,
    media: Option<&reqwest::Client>,
) -> std::result::Result<Opened, Refusal> {
    let response = api.post(profile, "player", crate::object(question(video)), None).await?.json;
    let format = accept(&response, video, want, false, false)?;
    let url = format["url"].as_str().unwrap_or_default().to_owned();
    deliver(api, profile, &response, format, url, media).await
}

/// Можно ли играть этот ответ и что из него брать.
fn accept<'a>(response: &'a Value, video: &str, want: Want, ciphered: bool, signed_in: bool) -> std::result::Result<&'a Value, Refusal> {
    check_playable(response).map_err(|error| {
        let bot = !signed_in && suspects_bot(response);
        Refusal { again: bot, reconnect: bot, error }
    })?;
    if response["videoDetails"]["videoId"].as_str().is_some_and(|id| id != video) {
        return Err(Error::Unavailable("YouTube подменил трек".into()).into());
    }
    let streaming = &response["streamingData"];
    let found = match want {
        Want::Sound => pick(streaming, ciphered),
        Want::Picture(size) => pick_picture(streaming, ciphered, size),
    };
    found.ok_or_else(|| {
        Error::Unavailable(if streaming["serverAbrStreamingUrl"].is_string() {
            "YouTube отдал трек только в своём закрытом формате (SABR)".into()
        } else if matches!(want, Want::Picture(_)) {
            "у клипа нет картинки в H.264".into()
        } else {
            "у трека нет звука в AAC".into()
        })
        .into()
    })
}

async fn deliver(
    api: &Api,
    profile: &Profile,
    response: &Value,
    format: &Value,
    url: String,
    media: Option<&reqwest::Client>,
) -> std::result::Result<Opened, Refusal> {
    let content_length = format["contentLength"].as_str().and_then(|v| v.parse().ok());
    let duration_ms = format["approxDurationMs"]
        .as_str()
        .and_then(|v| v.parse().ok())
        .or_else(|| response["videoDetails"]["lengthSeconds"].as_str()?.parse::<u64>().ok().map(|s| s * 1000));

    let http = media.cloned().unwrap_or_else(|| api.http());
    let url = probe(&http, profile, url, content_length).await?;
    let stream = AudioStream {
        expires: expires(&url),
        url,
        headers: vec![("User-Agent".into(), profile.user_agent.into())],
        mime: format["mimeType"].as_str().unwrap_or("audio/mp4").to_owned(),
        content_length,
        duration_ms,
    };
    Ok(Opened { stream, format: format.clone() })
}

/// До какого времени адрес годится: YouTube пишет это в нём самом.
fn expires(url: &str) -> Option<SystemTime> {
    let url = Url::parse(url).ok()?;
    let secs = url.query_pairs().find(|(key, _)| key == "expire")?.1.parse().ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs))?.checked_sub(SPARE)
}

/// Без номера посетителя YouTube почти всегда считает нас ботом. Обычно номер уже есть: его дала главная страница.
pub(crate) async fn ensure_visitor(api: &Api) -> Result<()> {
    if api.has_visitor() {
        return Ok(());
    }
    // Мимо общей очереди: от номера зависит звук.
    let ask = || api.post(&WEB, "browse", crate::object(json!({ "browseId": "FEmusic_home" })), None);
    let mut reply = tokio::time::timeout(VISITOR_WAITS[0], ask()).await;
    if reply.is_err() {
        api.reconnect();
        reply = tokio::time::timeout(VISITOR_WAITS[1], ask()).await;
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
    let usable = |f: &&Value| usable(f, ciphered) && f["audioTrack"]["audioIsDefault"] != false;
    let audio = array(&streaming["adaptiveFormats"])
        .iter()
        .filter(usable)
        .filter(|f| f["mimeType"].as_str().is_some_and(|m| m.starts_with("audio/mp4") && m.contains("mp4a")))
        .max_by_key(|f| (f["isDrc"] != true, f["bitrate"].as_u64()));
    audio.or_else(|| array(&streaming["formats"]).iter().filter(usable).find(|f| f["itag"] == 18))
}

fn usable(f: &Value, ciphered: bool) -> bool {
    (f["url"].is_string() || ciphered && cipher(f).is_some()) && f["drmFamilies"].is_null()
}

/// H.264 без звука: самая крупная картинка, что не больше нужной, иначе самая мелкая. 60 кадров в секунду клипу ни к чему.
fn pick_picture(streaming: &Value, ciphered: bool, size: u32) -> Option<&Value> {
    let side = |f: &Value| f["width"].as_u64().unwrap_or(0).min(f["height"].as_u64().unwrap_or(0));
    let mut found: Vec<_> = array(&streaming["adaptiveFormats"])
        .iter()
        .filter(|f| usable(f, ciphered) && side(f) > 0 && f["fps"].as_u64().is_none_or(|fps| fps <= 30))
        .filter(|f| f["mimeType"].as_str().is_some_and(|m| m.starts_with("video/mp4") && m.contains("avc1")))
        .collect();
    found.sort_by_key(|f| side(f));
    found.iter().rev().find(|f| side(f) <= size.into()).or(found.first()).copied()
}

/// Без PO-токена YouTube может отдать только начало, дальше 403. Граница плавает чуть за первым мегабайтом,
/// поэтому спрашиваем самый конец файла.
///
/// Сервер с файлом часто переадресует на другой. Клиент плеера идёт туда сам, а клиент API переадресации
/// не выполняет, поэтому для него идём по ним вручную. Возвращает конечный адрес: плееру лишний шаг не нужен.
async fn probe(http: &reqwest::Client, profile: &Profile, mut url: String, length: Option<u64>) -> std::result::Result<String, Refusal> {
    let at = length.map_or(PROBE_AT, |length| length.saturating_sub(2));
    let mut redirects = 0;
    loop {
        let response = http
            .get(&url)
            .header("User-Agent", profile.user_agent)
            .header("Range", format!("bytes={at}-{}", at + 1))
            .send()
            .await
            .map_err(network)?;
        match response.status().as_u16() {
            // 416: файл короче, а длину не сказали.
            status @ (200 | 206 | 416) => {
                let url = response.url().to_string();
                // Дочитываем пару байт: только тогда соединение вернётся в запас и достанется плееру.
                if status == 206 {
                    let _ = response.bytes().await;
                }
                return Ok(url);
            }
            429 => return Err(Error::RateLimited { retry_after_secs: None }.into()),
            301 | 302 | 303 | 307 | 308 if redirects < REDIRECTS => {
                let next = response.headers().get("location").and_then(|v| v.to_str().ok());
                let Some(next) = next.and_then(|next| response.url().join(next).ok()) else { break };
                url = next.into();
                redirects += 1;
            }
            _ => break,
        }
    }
    Err(Refusal {
        error: Error::Unavailable("YouTube отдаёт только начало трека: без защитного токена целиком его не скачать".into()),
        again: true,
        reconnect: false,
    })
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
    fn picks_picture_by_size() {
        let f = |itag: u32, mime: &str, w: u32, h: u32, fps: u32| json!({"itag":itag,"mimeType":mime,"width":w,"height":h,"fps":fps,"url":"u"});
        let avc = "video/mp4; codecs=\"avc1.4d401f\"";
        let data = json!({"adaptiveFormats":[
            f(137, avc, 1920, 1080, 25), f(298, avc, 1280, 720, 50), f(136, avc, 1280, 720, 25), f(134, avc, 640, 360, 25),
            f(398, "video/mp4; codecs=\"av01.0.05M.08\"", 854, 480, 25), {"itag":140,"mimeType":"audio/mp4; codecs=\"mp4a.40.2\"","url":"a"}
        ]});
        assert_eq!(pick_picture(&data, false, 720).unwrap()["itag"], 136);
        assert_eq!(pick_picture(&data, false, 480).unwrap()["itag"], 134);
        assert_eq!(pick_picture(&data, false, 144).unwrap()["itag"], 134, "меньше нет — берём самую мелкую");
        assert!(pick_picture(&json!({}), false, 720).is_none());
    }

    #[test]
    fn address_knows_its_term() {
        let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000) - SPARE;
        assert_eq!(expires("https://x/videoplayback?a=1&expire=1800000000&b=2"), Some(at));
        assert_eq!(expires("https://x/videoplayback?a=1"), None);
    }

    #[test]
    fn playability() {
        assert!(check_playable(&json!({"playabilityStatus":{"status":"OK"}})).is_ok());
        let refused = json!({"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Войдите"}});
        assert_eq!(check_playable(&refused), Err(Error::Unavailable("Войдите".into())));
        assert!(matches!(check_playable(&json!({})), Err(Error::ServiceChanged(_))));
    }
}
