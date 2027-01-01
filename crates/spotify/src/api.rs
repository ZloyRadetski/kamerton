//! HTTP к Web API: токены, обновление, лимиты и перевод ошибок в общие.

use crate::{
    Config,
    store::{self, Store},
};
use kamerton_core::{Collection, Error, Result, gate::Gate};
use reqwest::{Client, Method, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::Instant;

/// Обновляем чуть раньше срока, чтобы запрос не ушёл с протухшим токеном.
const MARGIN_SECS: u64 = 60;

#[derive(Clone, Serialize, Deserialize)]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
    /// Секунды Unix.
    pub expires_at: u64,
}

/// Ответ `/api/token`.
#[derive(Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[derive(Clone)]
pub struct Api {
    inner: Arc<Inner>,
}

struct Inner {
    config: Config,
    store: Store,
    http: OnceLock<Client>,
    /// Под этим замком идёт и обновление: оно всегда одно.
    tokens: tokio::sync::Mutex<Option<Tokens>>,
    /// Очередь запросов; она же помнит, до какого момента Spotify просил не приходить.
    gate: Gate<String, Value>,
    /// Растёт при входе и выходе.
    account: AtomicU64,
    /// Срок ожидания с прошлого запуска уже прочитан.
    block_loaded: tokio::sync::OnceCell<()>,
    /// Недавние ответы: лимит Spotify маленький, а одно и то же нужно главной, радио и «Похожему».
    answers: Mutex<HashMap<String, (Instant, Value)>>,
    /// Кэш новинок подписанных артистов на сеанс, чтобы не расходовать лимит запросов.
    releases: Mutex<Option<(Instant, Vec<Collection>)>>,
}

const RELEASES_TTL: Duration = Duration::from_secs(1800);
const ANSWERS_MAX: usize = 32;
/// Короткое ожидание незачем помнить между запусками.
const BLOCK_SAVE_SECS: u64 = 30;
/// Защита от сбитых часов: дольше суток сохранённому сроку не верим.
const BLOCK_MAX_SECS: u64 = 24 * 3600;

/// Сколько можно помнить ответ. Плейлисты и лайки меняет сам человек, их не запоминаем.
fn answer_ttl(url: &str) -> Option<Duration> {
    let minutes = match url {
        "/me/player/recently-played" => 5,
        "/search" | "/me/top/tracks" | "/me/top/artists" => 30,
        _ if url.starts_with("/tracks/") || url.starts_with("/artists/") => 30,
        _ => return None,
    };
    Some(Duration::from_secs(minutes * 60))
}

impl Api {
    pub fn new(store: Store, config: Config) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                store,
                http: OnceLock::new(),
                tokens: Default::default(),
                gate: Default::default(),
                account: Default::default(),
                block_loaded: Default::default(),
                answers: Default::default(),
                releases: Default::default(),
            }),
        }
    }

    pub(crate) fn cached_releases(&self) -> Option<Vec<Collection>> {
        self.inner
            .releases
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(at, _)| at.elapsed() < RELEASES_TTL)
            .map(|(_, items)| items.clone())
    }

    pub(crate) fn store_releases(&self, items: Vec<Collection>) {
        *self.inner.releases.lock().unwrap() = Some((Instant::now(), items));
    }

    pub fn config(&self) -> &Config {
        &self.inner.config
    }
    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    fn http(&self) -> Result<&Client> {
        if let Some(client) = self.inner.http.get() {
            return Ok(client);
        }
        let client = Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("Kamerton/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| Error::Other(format!("не удалось настроить сеть: {e}")))?;
        Ok(self.inner.http.get_or_init(|| client))
    }

    /// Запрос токена. Ошибка `Err(Some(code))` — отказ Spotify с его кодом.
    pub async fn token_request(&self, form: &[(&str, &str)]) -> Result<TokenResponse, Result<String>> {
        let url = format!("{}/api/token", self.config().accounts);
        let response = self.http().map_err(Err)?.post(url).form(form).send().await.map_err(|e| Err(network(e)))?;
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(Err(Error::RateLimited { retry_after_secs: retry_after(&response) }));
        }
        let body = response.bytes().await.map_err(|e| Err(network(e)))?;
        if status.is_success() {
            return serde_json::from_slice(&body).map_err(|_| Err(Error::ServiceChanged("непонятный ответ на вход".into())));
        }
        if status.is_client_error() {
            let code = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["error"].as_str().map(str::to_owned));
            return Err(Ok(code.unwrap_or_else(|| status.as_u16().to_string())));
        }
        Err(Err(Error::Other(format!("Spotify не отвечает (код {})", status.as_u16()))))
    }

    /// Сохранить токены после входа.
    pub async fn remember(&self, tokens: Tokens) -> Result<()> {
        let mut slot = self.inner.tokens.lock().await;
        self.save(&tokens).await?;
        *slot = Some(tokens);
        self.forget_answers();
        // Читать старый срок после нового входа уже не нужно.
        let _ = self.inner.block_loaded.set(());
        self.inner.gate.resume();
        self.store().delete(store::BLOCKED).await
    }

    /// Ответы принадлежат аккаунту: новому они не подходят, даже если ещё в пути.
    fn forget_answers(&self) {
        self.inner.account.fetch_add(1, Ordering::SeqCst);
        self.inner.gate.forget();
        *self.inner.releases.lock().unwrap() = None;
        self.inner.answers.lock().unwrap().clear();
    }

    /// Номер входа: по нему отсеиваются ответы, запрошенные прошлым аккаунтом.
    pub(crate) fn account(&self) -> u64 {
        self.inner.account.load(Ordering::SeqCst)
    }

    pub fn failures(&self) -> u64 {
        self.inner.gate.failures()
    }

    async fn save(&self, tokens: &Tokens) -> Result<()> {
        let json = serde_json::to_string(tokens).map_err(|e| Error::Other(e.to_string()))?;
        self.store().set(store::TOKENS, json).await
    }

    /// Удалить всё из хранилища. Замок токенов не даёт обновлению записать их обратно.
    pub async fn forget(&self) -> Result<()> {
        let mut slot = self.inner.tokens.lock().await;
        *slot = None;
        self.forget_answers();
        let mut result = Ok(());
        for key in store::ALL {
            result = result.and(self.store().delete(key).await);
        }
        result
    }

    /// Действующий токен. `stale` — тот, что уже не приняли.
    async fn access(&self, stale: Option<String>) -> Result<String> {
        let api = self.clone();
        // Отдельная задача: даже если запрос бросят, новый refresh-токен не потеряется.
        tokio::spawn(async move { api.access_locked(stale).await }).await.map_err(|_| Error::Other("обновление входа прервано".into()))?
    }

    async fn access_locked(&self, stale: Option<String>) -> Result<String> {
        let mut slot = self.inner.tokens.lock().await;
        if slot.is_none() {
            let saved = self.store().get(store::TOKENS).await?;
            *slot = saved.and_then(|s| serde_json::from_str(&s).ok());
        }
        let Some(tokens) = slot.clone() else {
            return Err(Error::AuthRequired);
        };
        let rejected = stale.as_deref() == Some(tokens.access.as_str());
        if !rejected && tokens.expires_at > unix_now() + MARGIN_SECS {
            return Ok(tokens.access);
        }
        let client_id = self.store().get(store::CLIENT_ID).await?.ok_or(Error::AuthRequired)?;
        let form = [("grant_type", "refresh_token"), ("refresh_token", tokens.refresh.as_str()), ("client_id", client_id.as_str())];
        match self.token_request(&form).await {
            Ok(r) => {
                let new = Tokens {
                    access: r.access_token,
                    // Новый refresh-токен приходит не всегда, тогда старый действует.
                    refresh: r.refresh_token.unwrap_or(tokens.refresh),
                    expires_at: unix_now() + r.expires_in.unwrap_or(3600),
                };
                *slot = Some(new.clone());
                self.save(&new).await?;
                Ok(new.access)
            }
            Err(Ok(code)) if code == "invalid_grant" => {
                // Токен отозван или вышли его 180 дней.
                *slot = None;
                self.store().delete(store::TOKENS).await?;
                Err(Error::AuthRequired)
            }
            Err(Ok(code)) => Err(Error::Other(format!("Spotify не обновил вход: {code}"))),
            Err(Err(e)) => Err(e),
        }
    }

    /// `url` — путь от корня API или полная ссылка на следующую страницу.
    pub async fn request(&self, method: Method, url: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<Value> {
        let url = self.url(url)?;
        self.inner.block_loaded.get_or_init(|| self.load_block()).await;
        // Одинаковые запросы объединяем, только если они ничего не меняют.
        let key = (method == Method::GET).then(|| format!("{url} {query:?}"));
        self.inner.gate.run(key, self.send(method, &url, query, body)).await
    }

    async fn send(&self, method: Method, url: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<Value> {
        let mut token = self.access(None).await?;
        let mut retried = false;
        loop {
            let mut request = self.http()?.request(method.clone(), url).bearer_auth(&token);
            if !query.is_empty() {
                request = request.query(query);
            }
            request = match body {
                Some(json) => request.header(header::CONTENT_TYPE, "application/json").body(json.to_string()),
                None if method != Method::GET => request.header(header::CONTENT_LENGTH, 0),
                None => request,
            };
            let response = request.send().await.map_err(network)?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED && !retried {
                retried = true;
                token = self.access(Some(token)).await?;
                continue;
            }
            if status == StatusCode::TOO_MANY_REQUESTS {
                let secs = retry_after(&response);
                self.inner.gate.pause(Duration::from_secs(secs.unwrap_or(1)));
                tracing::warn!(secs, "Spotify просит подождать");
                if let Some(secs) = secs.filter(|s| *s >= BLOCK_SAVE_SECS)
                    && let Err(error) = self.store().set(store::BLOCKED, (unix_now() + secs).to_string()).await
                {
                    tracing::warn!(%error, "срок ожидания Spotify не сохранился");
                }
                return Err(Error::RateLimited { retry_after_secs: secs });
            }
            let bytes = response.bytes().await.map_err(network)?;
            if !status.is_success() {
                if status.is_server_error() {
                    self.inner.gate.failed();
                }
                return Err(failure(status, &bytes));
            }
            if bytes.iter().all(u8::is_ascii_whitespace) {
                return Ok(Value::Null);
            }
            return match serde_json::from_slice(&bytes) {
                Ok(value) => Ok(value),
                // На изменения Spotify иногда отвечает не JSON, это не ошибка.
                Err(_) if method != Method::GET => Ok(Value::Null),
                Err(_) => Err(Error::ServiceChanged("ответ не разобрать".into())),
            };
        }
    }

    pub async fn get(&self, url: &str, query: &[(&str, &str)]) -> Result<Value> {
        let Some(ttl) = answer_ttl(url) else {
            return self.request(Method::GET, url, query, None).await;
        };
        let key = format!("{url} {query:?}");
        if let Some((at, value)) = self.inner.answers.lock().unwrap().get(&key)
            && at.elapsed() < ttl
        {
            return Ok(value.clone());
        }
        let account = self.account();
        let value = self.request(Method::GET, url, query, None).await?;
        if account != self.account() {
            return Ok(value);
        }
        let mut answers = self.inner.answers.lock().unwrap();
        if answers.len() >= ANSWERS_MAX {
            answers.retain(|_, (at, _)| at.elapsed() < ttl);
        }
        if answers.len() >= ANSWERS_MAX
            && let Some(oldest) = answers.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone())
        {
            answers.remove(&oldest);
        }
        answers.insert(key, (Instant::now(), value.clone()));
        Ok(value)
    }

    /// Вспомнить срок ожидания с прошлого запуска, чтобы не стучаться раньше времени.
    async fn load_block(&self) {
        let Ok(Some(saved)) = self.store().get(store::BLOCKED).await else { return };
        let left = saved.parse::<u64>().unwrap_or(0).saturating_sub(unix_now()).min(BLOCK_MAX_SECS);
        if left > 0 {
            self.inner.gate.pause(Duration::from_secs(left));
        }
    }

    /// Токен уходит только на адрес API, что бы ни лежало в метке страницы.
    fn url(&self, url: &str) -> Result<String> {
        let base = &self.config().api;
        if url.starts_with('/') {
            return Ok(format!("{base}{url}"));
        }
        if url.strip_prefix(base.as_str()).is_some_and(|rest| rest.starts_with('/')) {
            return Ok(url.to_owned());
        }
        Err(Error::ServiceChanged("чужой адрес следующей страницы".into()))
    }
}

pub fn network(error: reqwest::Error) -> Error {
    if error.is_builder() { Error::Other("неверный запрос".into()) } else { Error::Offline }
}

fn retry_after(response: &reqwest::Response) -> Option<u64> {
    response.headers().get(header::RETRY_AFTER)?.to_str().ok()?.trim().parse().ok()
}

fn failure(status: StatusCode, body: &[u8]) -> Error {
    let value: Value = serde_json::from_slice(body).unwrap_or_default();
    let message = value["error"]["message"].as_str().or_else(|| value["error"].as_str()).unwrap_or_default();
    let lower = message.to_lowercase();
    match status.as_u16() {
        401 => Error::AuthRequired,
        403 if lower.contains("premium") => Error::PremiumRequired,
        403 if lower.contains("not registered") => Error::Other("добавь свой аккаунт в User Management приложения на сайте Spotify".into()),
        403 | 404 => Error::Unavailable(if message.is_empty() { "Spotify не отдаёт это".into() } else { message.into() }),
        400 => Error::ServiceChanged(format!("Spotify отклонил запрос: {message}")),
        code => Error::Other(format!("Spotify не отвечает (код {code})")),
    }
}
