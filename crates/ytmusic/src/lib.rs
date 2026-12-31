//! YouTube Music через внутренний API (InnerTube): каталог, библиотека и адрес звука.
//!
//! Вход — по cookie, которые пользователь сам скопировал из своего браузера. Профили
//! браузеров не читаются, DRM не обходится, платные возможности без Premium не открываются.

mod auth;
mod browser;
mod cipher;
mod innertube;
mod parse;
mod stream;
#[cfg(test)]
mod tests;

use async_trait::async_trait;
use auth::{Change, Cookies, STEP_BROWSER, STEP_BROWSER_WAIT, STEP_COOKIE, STEP_OPEN, STEP_WINDOW, Session};
use cipher::Cipher;
use innertube::{ANDROID_MUSIC, Api, Credentials, ORIGIN, Profile, WEB, WEB_SAFARI};
use kamerton_core::{
    AudioStream, AuthState, Capabilities, Clip, Collection, CollectionPage, Error, HomeChip, HomeFeed, Kind, LibraryPage, LibrarySection,
    LoginInput, LoginProgress, LoginStep, Lyrics, MediaId, Page, Result, SearchResults, SecretStore, Service, ServiceInfo, Shelf,
    StreamResolver, Track,
    gate::Gate,
};
use serde_json::{Map, Value, json};
use std::{
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU16, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const INFO: ServiceInfo = ServiceInfo {
    id: "ytmusic",
    name: "YouTube Music",
    login_hint: "Вход через окно браузера",
    capabilities: Capabilities { library: true, likes: true, edit_playlists: true, lyrics: true, radio: true, related: true, download: true, clips: true, transitions: true },
};

// Фильтры поиска веб-плеера (значения как в ytmusicapi, MIT).
const ONLY_SONGS: &str = "EgWKAQIIAWoMEA4QChADEAQQCRAF";
const ONLY_VIDEOS: &str = "EgWKAQIQAWoMEA4QChADEAQQCRAF";
const ONLY_ALBUMS: &str = "EgWKAQIYAWoMEA4QChADEAQQCRAF";

/// «Мне понравилось» — обычный плейлист с постоянным именем.
const LIKED: &str = "LM";
/// Мелкие обновления cookie (`SIDCC`) сохраняем достаточно быстро, чтобы они не терялись при выходе.
const SAVE_EVERY: Duration = Duration::from_secs(30);

/// Что спрашиваем и от чьего имени: клиент, номер входа, адрес и тело запроса.
type Ask = (u16, Option<u64>, String, String);

/// Пауза, если YouTube отказал из-за частоты, но не сказал, сколько ждать.
const LIMIT_PAUSE: Duration = Duration::from_secs(5);

#[derive(Default)]
struct State {
    /// Растёт при входе и выходе: ответ на старый запрос не должен менять новый вход.
    generation: u64,
    session: Option<Session>,
    saved: Option<Instant>,
    unsaved: bool,
}

pub struct YtMusic {
    api: Arc<Api>,
    /// Очередь запросов каталога. Звук идёт мимо неё: он не должен ждать страниц.
    gate: Gate<Ask, Value>,
    cipher: Arc<Cipher>,
    /// Какой прямой клиент сработал в прошлый раз: с него и начинаем.
    lead: AtomicUsize,
    /// Номер авторизованного клиента, который дал звук в прошлый раз (`0` — ещё не знаем).
    signed_lead: AtomicU16,
    /// Когда анонимные прямые клиенты не сработали при активном входе: временно пропускаем их.
    anon_blocked: Mutex<Option<Instant>>,
    secrets: Arc<dyn SecretStore>,
    state: Mutex<State>,
    /// Запись и стирание секретов по очереди, чтобы поздняя запись не пережила выход.
    store: Arc<tokio::sync::Mutex<()>>,
    /// В тестах локальный браузер не запускаем и заранее ничего не готовим.
    allow_browser: bool,
    /// Своё окно входа, если его умеет показать сама программа.
    window: Option<LoginWindow>,
    /// HTTP-клиент плеера: им проверяем адрес звука.
    media: OnceLock<reqwest::Client>,
}

/// Ключ для объединения одинаковых запросов. Запросы, которые что-то меняют, не объединяем.
fn ask(profile: &Profile, owner: Option<u64>, endpoint: &str, body: &Value) -> Option<Ask> {
    matches!(endpoint, "browse" | "next" | "search").then(|| (profile.number, owner, endpoint.to_owned(), body.to_string()))
}

/// Пока не отпущен, при отмене возвращает пометку «cookie не сохранены».
struct Pending<'a>(Option<&'a Mutex<State>>);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.0 {
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            state.unsaved = true;
            state.saved = None;
        }
    }
}

/// Показать страницу входа и вернуть cookie; `None` — окно закрыли.
pub type LoginWindow = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send>> + Send + Sync>;

impl YtMusic {
    /// `cache` — папка для подготовленного скрипта плеера. Без неё он готовится заново при каждом запуске.
    pub fn new(secrets: Arc<dyn SecretStore>, cache: Option<PathBuf>) -> Result<Arc<Self>> {
        Self::with_options(secrets, cache, ORIGIN, true, None)
    }

    /// То же, но вход идёт в окне самой программы, а не в браузере.
    pub fn with_login_window(secrets: Arc<dyn SecretStore>, cache: Option<PathBuf>, window: LoginWindow) -> Result<Arc<Self>> {
        Self::with_options(secrets, cache, ORIGIN, true, Some(window))
    }

    #[cfg(test)]
    fn with_base(secrets: Arc<dyn SecretStore>, cache: Option<PathBuf>, base: &str) -> Result<Arc<Self>> {
        Self::with_options(secrets, cache, base, false, None)
    }

    fn with_options(
        secrets: Arc<dyn SecretStore>,
        cache: Option<PathBuf>,
        base: &str,
        allow_browser: bool,
        window: Option<LoginWindow>,
    ) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            api: Arc::new(Api::new(base)?),
            gate: Gate::default(),
            cipher: Arc::new(Cipher::new(cache)),
            lead: AtomicUsize::new(0),
            signed_lead: AtomicU16::new(0),
            anon_blocked: Mutex::default(),
            secrets,
            state: Mutex::default(),
            store: Arc::default(),
            allow_browser,
            window,
            media: OnceLock::new(),
        }))
    }

    /// Проверять адреса звука тем же клиентом, которым плеер их скачивает: соединение достаётся ему открытым.
    pub fn use_media_client(&self, client: reqwest::Client) {
        let _ = self.media.set(client);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn signed_in(&self) -> Result<()> {
        if self.state().session.is_some() { Ok(()) } else { Err(Error::AuthRequired) }
    }

    /// Запрос веб-плеера: от имени пользователя, если вход есть, иначе анонимно.
    async fn web(&self, endpoint: &str, body: Value) -> Result<Value> {
        self.personal(&WEB, endpoint, body).await
    }

    async fn personal(&self, profile: &Profile, endpoint: &str, body: Value) -> Result<Value> {
        let (generation, credentials) = {
            let state = self.state();
            let credentials = state.session.as_ref().map(|s| Credentials {
                cookies: s.cookies.clone(),
                authuser: s.authuser,
                page_id: s.page_id.clone(),
            });
            (state.generation, credentials)
        };
        let owner = credentials.is_some().then_some(generation);
        let ask = ask(profile, owner, endpoint, &body);
        let send = async {
            let reply = self.api.post(profile, endpoint, object(body), credentials.as_ref()).await?;
            if credentials.is_some() {
                self.keep_cookies(generation, &reply.set_cookies).await;
            }
            Ok(reply.json)
        };
        self.queued(endpoint, ask, send).await
    }

    async fn anonymous(&self, profile: &Profile, endpoint: &str, body: Value) -> Result<Value> {
        let ask = ask(profile, None, endpoint, &body);
        self.queued(endpoint, ask, async { Ok(self.api.post(profile, endpoint, object(body), None).await?.json) }).await
    }

    async fn queued(&self, endpoint: &str, ask: Option<Ask>, send: impl Future<Output = Result<Value>>) -> Result<Value> {
        if endpoint == "player" {
            return send.await;
        }
        let send = async {
            let result = send.await;
            if let Err(Error::RateLimited { retry_after_secs }) = &result {
                self.gate.pause(retry_after_secs.map_or(LIMIT_PAUSE, Duration::from_secs));
            }
            result
        };
        self.gate.run(ask, send).await
    }

    /// YouTube подновляет cookie в ответах; без этого вход протухает раньше.
    async fn keep_cookies(&self, generation: u64, set_cookies: &[String]) {
        let session = {
            let mut state = self.state();
            if state.generation != generation {
                return;
            }
            let Some(session) = &mut state.session else {
                return;
            };
            let change = set_cookies.iter().map(|c| session.cookies.merge(c)).max().unwrap_or(Change::None);
            state.unsaved |= change != Change::None;
            let due = state.saved.is_none_or(|at| at.elapsed() >= SAVE_EVERY);
            if !(change == Change::Major || state.unsaved && due) {
                return;
            }
            state.saved = Some(Instant::now());
            state.unsaved = false;
            state.session.clone()
        };
        let Some(session) = session else { return };
        // Запрос могут бросить, пока мы ждём очереди на запись: тогда пусть сохранит следующий.
        let mut pending = Pending(Some(&self.state));
        let guard = self.store.clone().lock_owned().await;
        pending.0 = None;
        if self.state().generation != generation {
            return;
        }
        let secrets = self.secrets.clone();
        let saved = blocking(move || {
            let _guard = guard;
            auth::save(&*secrets, &session)
        })
        .await;
        if let Err(error) = saved {
            tracing::warn!(%error, "не удалось сохранить обновлённый вход YouTube Music");
        }
    }

    /// Проверить вставленное и запомнить.
    async fn sign_in(&self, pasted: &str) -> Result<AuthState> {
        let pasted = auth::parse_pasted(pasted)?;
        self.sign_in_cookies(pasted.cookies, pasted.authuser, pasted.page_id).await
    }

    /// Проверить cookie через `account_menu` и сохранить сессию.
    async fn sign_in_cookies(&self, cookies: Cookies, authuser: u32, page_id: Option<String>) -> Result<AuthState> {
        let credentials = Credentials { cookies, authuser, page_id };
        self.api.forget_visitor();
        let refused =
            || Error::InvalidInput("YouTube не принял эти cookie. Проверь, что в том окне ты всё ещё вошёл, и попробуй заново.".into());
        let reply = match self.api.post(&WEB, "account/account_menu", Map::new(), Some(&credentials)).await {
            Err(Error::AuthRequired) => return Err(refused()),
            reply => reply?,
        };
        let (account, premium) = parse::account(&reply.json).ok_or_else(refused)?;
        let mut cookies = credentials.cookies;
        for set_cookie in &reply.set_cookies {
            cookies.merge(set_cookie);
        }
        let session = Session { cookies, authuser: credentials.authuser, page_id: credentials.page_id, account: account.clone(), premium };

        let guard = self.store.clone().lock_owned().await;
        let secrets = self.secrets.clone();
        let to_save = session.clone();
        let guard = blocking(move || {
            auth::save(&*secrets, &to_save).inspect_err(|_| {
                // Половина входа в хранилище хуже, чем никакого.
                let _ = auth::erase(&*secrets);
            })?;
            Ok(guard)
        })
        .await?;
        let mut state = self.state();
        *state = State { generation: state.generation + 1, session: Some(session), saved: Some(Instant::now()), unsaved: false };
        drop(state);
        drop(guard);
        self.signed_lead.store(0, Ordering::Relaxed);
        *self.anon_blocked.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(AuthState::SignedIn { account, premium })
    }

    /// Найти трек в плейлисте. `first` — хватит и одного, иначе листаем до конца.
    async fn places(&self, playlist: &MediaId, video: &str, first: bool) -> Result<Vec<parse::Place>> {
        let mut json = self.web("browse", json!({ "browseId": format!("VL{}", playlist.raw) })).await?;
        let mut next = parse::collection_page(playlist, &json)?.next;
        let mut found = parse::places(&json, video);
        // В плейлисте не больше пяти тысяч треков, по сотне на страницу.
        for _ in 0..100 {
            let Some(token) = next.take().filter(|_| !first || found.is_empty()) else { break };
            json = self.web("browse", json!({ "continuation": list_token(&token)? })).await?;
            next = parse::more_tracks(&json)?.next;
            found.extend(parse::places(&json, video));
        }
        Ok(found)
    }

    async fn browse_library(&self, section: LibrarySection, next: Option<&str>) -> Result<LibraryPage> {
        self.signed_in()?;
        if section == LibrarySection::Tracks {
            let (body, web_body, try_ll) = match next {
                Some(next) => {
                    let (ytm, web) = split_list_tokens(next)?;
                    (json!({ "continuation": ytm }), web.map(|t| json!({ "continuation": t })), false)
                }
                None => (json!({ "browseId": "VLLM" }), Some(json!({ "browseId": "VLLM" })), true),
            };
            let (ytm_res, web_res) = if self.api.base == ORIGIN {
                match web_body {
                    Some(wbody) => {
                        let (a, b) = tokio::join!(self.web("browse", body), self.personal(&WEB_SAFARI, "browse", wbody));
                        (a, Some(b))
                    }
                    None => (self.web("browse", body).await, None),
                }
            } else {
                (self.web("browse", body).await, None)
            };
            let mut page = parse::library_tracks(&ytm_res?)?;
            if let Some(res) = web_res {
                let mut web_next = None;
                let mut got = false;
                if let Ok(wjson) = res {
                    let (plays, wnext) = parse::web_playlist_plays(&wjson);
                    if !plays.is_empty() {
                        apply_web_plays(&mut page.items, &plays);
                        web_next = wnext;
                        got = true;
                    }
                }
                if !got && try_ll && page.items.iter().any(|t| t.plays.is_none())
                    && let Ok(wjson) = self.personal(&WEB_SAFARI, "browse", json!({ "browseId": "VLLL" })).await
                {
                    let (plays, wnext) = parse::web_playlist_plays(&wjson);
                    apply_web_plays(&mut page.items, &plays);
                    web_next = wnext;
                }
                page.next = join_list_tokens(page.next, web_next);
            }
            return Ok(LibraryPage::Tracks(page));
        }
        let body = match next {
            Some(next) => json!({ "continuation": list_token(next)? }),
            None => json!({ "browseId": match section {
                LibrarySection::Playlists => "FEmusic_liked_playlists",
                LibrarySection::Albums => "FEmusic_liked_albums",
                LibrarySection::Artists => "FEmusic_library_corpus_track_artists",
                LibrarySection::Tracks => "VLLM",
            }}),
        };
        let json = self.web("browse", body).await?;
        Ok(match section {
            LibrarySection::Tracks => LibraryPage::Tracks(parse::library_tracks(&json)?),
            LibrarySection::Artists => {
                let mut page = parse::library_collections(&json)?;
                page.items.retain(|c| c.id.kind == Kind::Artist);
                LibraryPage::Collections(page)
            }
            _ => {
                // Лайки приложение показывает своей карточкой «Любимые треки», второй такой же список лишний.
                let mut page = parse::library_collections(&json)?;
                page.items.retain(|c| c.id.raw != LIKED);
                LibraryPage::Collections(page)
            }
        })
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| Error::Other("хранилище паролей не ответило".into()))?
}

fn object(body: Value) -> Map<String, Value> {
    match body {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// Идентификатор должен быть нашим и нужного вида.
fn own(id: &MediaId, kinds: &[Kind]) -> Result<()> {
    if id.service == INFO.id && kinds.contains(&id.kind) && !id.raw.is_empty() {
        Ok(())
    } else {
        Err(Error::InvalidInput("это не то, что можно открыть в YouTube Music".into()))
    }
}

fn list_token(next: &str) -> Result<&str> {
    next.strip_prefix(parse::NEXT_LIST).ok_or_else(|| Error::InvalidInput("неизвестное продолжение списка".into()))
}

fn split_list_tokens(next: &str) -> Result<(&str, Option<&str>)> {
    let raw = list_token(next)?;
    Ok(match raw.split_once('\n') {
        Some((ytm, web)) => (ytm, Some(web)),
        None => (raw, None),
    })
}

fn join_list_tokens(ytm: Option<String>, web: Option<String>) -> Option<String> {
    match (ytm, web) {
        (Some(t), Some(w)) if t.starts_with(parse::NEXT_LIST) => Some(format!("{t}\n{w}")),
        (t, _) => t,
    }
}

fn apply_web_plays(tracks: &mut [Track], plays: &std::collections::HashMap<String, String>) {
    for track in tracks {
        if track.plays.is_none()
            && let Some(count) = plays.get(&track.id.raw)
        {
            track.plays = Some(count.clone());
        }
    }
}

/// Артисты, затем альбомы, затем всё остальное, без повторов.
fn arrange(albums: Vec<Collection>, mixed: Vec<Collection>) -> Vec<Collection> {
    let (artists, rest): (Vec<_>, Vec<_>) = mixed.into_iter().partition(|c| c.id.kind == Kind::Artist);
    let mut seen = std::collections::HashSet::new();
    artists.into_iter().chain(albums).chain(rest).filter(|c| seen.insert(c.id.clone())).collect()
}

#[async_trait]
impl Service for YtMusic {
    fn info(&self) -> &ServiceInfo {
        &INFO
    }

    fn failures(&self) -> u64 {
        self.gate.failures()
    }

    fn auth(&self) -> AuthState {
        match &self.state().session {
            Some(s) => AuthState::SignedIn { account: s.account.clone(), premium: s.premium },
            None => AuthState::SignedOut,
        }
    }

    async fn restore(&self) -> Result<AuthState> {
        let guard = self.store.clone().lock_owned().await;
        let secrets = self.secrets.clone();
        let (session, guard) = blocking(move || Ok((auth::load(&*secrets)?, guard))).await?;
        {
            let mut state = self.state();
            *state = State { generation: state.generation + 1, session, saved: None, unsaved: false };
        }
        drop(guard);
        let auth = self.auth();
        // Номер посетителя нужен до первого трека. Берём его заранее, чтобы трек не ждал; в тестах не ходим.
        if self.api.base == ORIGIN {
            let api = self.api.clone();
            tokio::spawn(async move {
                if let Err(error) = stream::ensure_visitor(&api).await {
                    tracing::debug!(%error, "номер посетителя YouTube пока не получен");
                }
            });
        }
        // Скрипты плеера готовим заранее: при входе TV нужен и бесплатному тарифу (если анонимный доступ
        // закрыт проверкой «вы не бот»), и платному как основной запасной клиент.
        if self.allow_browser {
            let builds: &'static [cipher::Build] = match auth {
                AuthState::SignedIn { premium: Some(false), .. } => &[cipher::Build::Tv],
                AuthState::SignedIn { .. } => &[cipher::Build::Web, cipher::Build::Tv],
                AuthState::SignedOut => &[],
            };
            if !builds.is_empty() {
                let (api, cipher) = (self.api.clone(), self.cipher.clone());
                tokio::spawn(async move { cipher.warm_up(&api, builds).await });
            }
        }
        Ok(auth)
    }

    async fn login_start(&self) -> Result<LoginStep> {
        if self.window.is_some() {
            return Ok(auth::step_window());
        }
        if self.allow_browser
            && let Some(browser) = browser::detect()
        {
            return Ok(auth::step_browser(browser.name));
        }
        Ok(auth::step_open())
    }

    async fn login_submit(&self, step: &str, input: LoginInput) -> Result<LoginProgress> {
        match (step, input) {
            (STEP_WINDOW, LoginInput::Continue) => {
                let window = self.window.as_ref().ok_or(Error::Unsupported)?;
                let cookies = window().await?.ok_or_else(|| Error::InvalidInput("Вход не завершён: окно закрылось раньше.".into()))?;
                self.sign_in(&cookies).await.map(LoginProgress::Done)
            }
            (STEP_BROWSER, LoginInput::Continue) => {
                if let Some(browser) = browser::detect() {
                    Ok(LoginProgress::Next(Box::new(auth::step_browser_wait(browser.name))))
                } else {
                    Ok(LoginProgress::Next(Box::new(auth::step_open())))
                }
            }
            (STEP_BROWSER_WAIT, LoginInput::Wait) => {
                let Some(browser) = browser::detect() else {
                    return Ok(LoginProgress::Next(Box::new(auth::step_open())));
                };
                let state = browser::sign_in(&browser, |cookies| self.sign_in_cookies(cookies, 0, None)).await?;
                Ok(LoginProgress::Done(state))
            }
            (STEP_OPEN, LoginInput::Continue) => Ok(LoginProgress::Next(Box::new(auth::step_cookie()))),
            (STEP_COOKIE, LoginInput::Value(value)) => self.sign_in(&value).await.map(LoginProgress::Done),
            (STEP_COOKIE, _) => Err(Error::InvalidInput("Вставь cookie в поле.".into())),
            _ => Err(Error::InvalidInput("Начни вход заново.".into())),
        }
    }

    async fn logout(&self) -> Result<()> {
        let guard = self.store.clone().lock_owned().await;
        {
            let mut state = self.state();
            *state = State { generation: state.generation + 1, ..State::default() };
        }
        self.api.forget_visitor();
        self.signed_lead.store(0, Ordering::Relaxed);
        *self.anon_blocked.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let secrets = self.secrets.clone();
        blocking(move || {
            let _guard = guard;
            auth::erase(&*secrets)
        })
        .await
    }

    async fn home(&self) -> Result<Vec<Shelf>> {
        Ok(self.home_feed(None, None).await?.shelves)
    }

    async fn home_feed(&self, chip: Option<&str>, next: Option<&str>) -> Result<HomeFeed> {
        if let Some(token) = next {
            let json = self.web("browse", json!({ "continuation": token })).await?;
            return parse::home_feed(&json);
        }
        let body = match chip {
            Some("explore") => json!({ "browseId": "FEmusic_explore" }),
            Some(token) if token.starts_with("p:") => {
                json!({ "browseId": "FEmusic_home", "params": &token[2..] })
            }
            _ => json!({ "browseId": "FEmusic_home" }),
        };
        let json = self.web("browse", body).await?;
        let mut feed = parse::home_feed(&json)?;
        // На старте главной забираем ещё одну порцию, чтобы сразу были видны рекомендации, а дальше — догрузка при прокрутке.
        if chip.is_none()
            && feed.shelves.len() < 4
            && let Some(token) = feed.next.take()
            && let Ok(more_json) = self.web("browse", json!({ "continuation": token })).await
            && let Ok(more) = parse::home_feed(&more_json)
        {
            feed.shelves.extend(more.shelves);
            feed.next = more.next;
        }
        if chip.is_none() {
            feed.chips.insert(0, HomeChip { title: String::new(), token: "explore".into() });
        }
        Ok(feed)
    }

    async fn search(&self, query: &str) -> Result<SearchResults> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(SearchResults::default());
        }
        // Общий поиск даёт мало треков и без длительности, поэтому треки и альбомы спрашиваем отдельно.
        let ask = |params: Option<&str>| {
            let body = match params {
                Some(params) => json!({ "query": query, "params": params }),
                None => json!({ "query": query }),
            };
            async move { parse::search(&self.web("search", body).await?) }
        };
        let (songs, albums, mixed) = tokio::join!(ask(Some(ONLY_SONGS)), ask(Some(ONLY_ALBUMS)), ask(None));
        let (tracks, albums, mixed) = match (songs, mixed) {
            (Ok(songs), mixed) => {
                (songs.tracks, albums.map(|a| a.collections).unwrap_or_default(), mixed.map(|m| m.collections).unwrap_or_default())
            }
            (Err(_), Ok(mixed)) => (mixed.tracks, albums.map(|a| a.collections).unwrap_or_default(), mixed.collections),
            (Err(error), Err(_)) => return Err(error),
        };
        Ok(SearchResults { tracks, collections: arrange(albums, mixed) })
    }

    async fn open(&self, id: &MediaId) -> Result<CollectionPage> {
        own(id, &[Kind::Album, Kind::Artist, Kind::Playlist])?;
        let browse = match id.kind {
            Kind::Playlist => {
                if id.raw == LIKED {
                    self.signed_in()?;
                }
                format!("VL{}", id.raw)
            }
            _ => id.raw.clone(),
        };
        if id.kind == Kind::Playlist && self.api.base == ORIGIN {
            let (ytm_res, web_res) = tokio::join!(
                self.web("browse", json!({ "browseId": &browse })),
                self.personal(&WEB_SAFARI, "browse", json!({ "browseId": &browse })),
            );
            let mut page = parse::collection_page(id, &ytm_res?)?;
            let mut web_next = None;
            let mut got = false;
            if let Ok(wjson) = web_res {
                let (plays, wnext) = parse::web_playlist_plays(&wjson);
                if !plays.is_empty() {
                    apply_web_plays(&mut page.tracks, &plays);
                    web_next = wnext;
                    got = true;
                }
            }
            if !got && id.raw == LIKED && page.tracks.iter().any(|t| t.plays.is_none())
                && let Ok(wjson) = self.personal(&WEB_SAFARI, "browse", json!({ "browseId": "VLLL" })).await
            {
                let (plays, wnext) = parse::web_playlist_plays(&wjson);
                apply_web_plays(&mut page.tracks, &plays);
                web_next = wnext;
            }
            page.next = join_list_tokens(page.next, web_next);
            return Ok(page);
        }
        let json = self.web("browse", json!({ "browseId": browse })).await?;
        parse::collection_page(id, &json)
    }

    async fn open_more(&self, id: &MediaId, next: &str) -> Result<Page<Track>> {
        own(id, &[Kind::Album, Kind::Artist, Kind::Playlist])?;
        if let Some((list, shown)) = parse::split_top(next) {
            let json = self.web("browse", json!({ "browseId": list })).await?;
            let all = parse::collection_page(&parse::mid(Kind::Playlist, list.trim_start_matches("VL")), &json)?;
            let items = all.tracks.into_iter().filter(|t| !shown.contains(&t.id.raw.as_str())).collect();
            return Ok(Page { items, next: all.next });
        }
        let (ytm_tok, web_tok) = split_list_tokens(next)?;
        if id.kind == Kind::Playlist && self.api.base == ORIGIN
            && let Some(wtok) = web_tok
        {
            let (ytm_res, web_res) = tokio::join!(
                self.web("browse", json!({ "continuation": ytm_tok })),
                self.personal(&WEB_SAFARI, "browse", json!({ "continuation": wtok })),
            );
            let mut page = parse::more_tracks(&ytm_res?)?;
            if let Ok(wjson) = web_res {
                let (plays, wnext) = parse::web_playlist_plays(&wjson);
                apply_web_plays(&mut page.items, &plays);
                page.next = join_list_tokens(page.next, wnext);
            }
            return Ok(page);
        }
        let json = self.web("browse", json!({ "continuation": ytm_tok })).await?;
        parse::more_tracks(&json)
    }

    async fn library(&self, section: LibrarySection, next: Option<&str>) -> Result<LibraryPage> {
        self.browse_library(section, next).await
    }

    async fn is_liked(&self, track: &MediaId) -> Result<bool> {
        own(track, &[Kind::Track])?;
        self.signed_in()?;
        let json = self.web("next", json!({ "videoId": track.raw, "isAudioOnly": true })).await?;
        parse::liked(&json, &track.raw).ok_or_else(|| Error::ServiceChanged("отметка «нравится»".into()))
    }

    async fn set_liked(&self, id: &MediaId, liked: bool) -> Result<()> {
        own(id, &[Kind::Track, Kind::Playlist, Kind::Album, Kind::Artist])?;
        let target = match id.kind {
            Kind::Track => json!({ "videoId": id.raw }),
            Kind::Playlist => json!({ "playlistId": id.raw }),
            Kind::Album | Kind::Artist => return Err(Error::Unsupported),
        };
        self.signed_in()?;
        let endpoint = if liked { "like/like" } else { "like/removelike" };
        self.web(endpoint, json!({ "target": target })).await.map(drop)
    }

    async fn add_to_playlist(&self, playlist: &MediaId, track: &MediaId) -> Result<bool> {
        own(playlist, &[Kind::Playlist])?;
        own(track, &[Kind::Track])?;
        self.signed_in()?;
        if playlist.raw == LIKED {
            return self.set_liked(track, true).await.map(|()| true);
        }
        let body = json!({
            "playlistId": playlist.raw,
            "actions": [{ "action": "ACTION_ADD_VIDEO", "addedVideoId": track.raw }],
        });
        let json = self.web("browse/edit_playlist", body).await?;
        if json["status"] == "STATUS_SUCCEEDED" {
            return Ok(true);
        }
        // Причину отказа YouTube не называет, поэтому смотрим сами.
        if !self.places(playlist, &track.raw, true).await?.is_empty() {
            return Ok(false);
        }
        Err(Error::Unavailable("не получилось добавить: возможно, плейлист чужой".into()))
    }

    async fn remove_from_playlist(&self, playlist: &MediaId, track: &MediaId) -> Result<()> {
        own(playlist, &[Kind::Playlist])?;
        own(track, &[Kind::Track])?;
        self.signed_in()?;
        if playlist.raw == LIKED {
            return self.set_liked(track, false).await;
        }
        let places = self.places(playlist, &track.raw, false).await?;
        // Трека там уже нет: его убрали с другого устройства.
        if places.is_empty() {
            return Ok(());
        }
        let actions: Vec<Value> = places
            .iter()
            .map(|p| json!({ "action": "ACTION_REMOVE_VIDEO", "setVideoId": p.row, "removedVideoId": p.video }))
            .collect();
        let json = self.web("browse/edit_playlist", json!({ "playlistId": playlist.raw, "actions": actions })).await?;
        if json["status"] == "STATUS_SUCCEEDED" {
            Ok(())
        } else {
            Err(Error::Unavailable("не получилось убрать: возможно, плейлист чужой".into()))
        }
    }

    async fn playlists_with(&self, track: &MediaId) -> Result<Vec<MediaId>> {
        own(track, &[Kind::Track])?;
        self.signed_in()?;
        let json = self.web("playlist/get_add_to_playlist", json!({ "videoIds": [track.raw] })).await?;
        Ok(parse::playlists_with(&json))
    }

    async fn lyrics(&self, track: &Track) -> Result<Option<Lyrics>> {
        own(&track.id, &[Kind::Track])?;
        // Тексты общие для всех, поэтому куки здесь не нужны.
        let next = self.anonymous(&WEB, "next", json!({ "videoId": track.id.raw, "isAudioOnly": true })).await?;
        let Some(page) = parse::lyrics_page(&next)? else {
            return Ok(None);
        };
        let body = json!({ "browseId": page });
        if let Ok(json) = self.anonymous(&ANDROID_MUSIC, "browse", body.clone()).await
            && let Some(lyrics) = parse::timed_lyrics(&json)
        {
            return Ok(Some(lyrics));
        }
        Ok(parse::plain_lyrics(&self.anonymous(&WEB, "browse", body).await?))
    }

    async fn clip(&self, track: &Track, size: u32) -> Result<Option<Clip>> {
        own(&track.id, &[Kind::Track])?;
        // Готовую пару «песня — клип» YouTube показывает только вошедшим.
        let raw = &track.id.raw;
        let next = self.web("next", json!({ "videoId": raw, "playlistId": format!("RDAMVM{raw}") })).await?;
        let Some(panel) = parse::panel(&next, raw) else { return Ok(None) };
        let (video, segments) = if panel.moving {
            (raw.clone(), Vec::new())
        } else if let Some(pair) = panel.pair {
            pair
        } else {
            let Some(artist) = track.artists.first() else { return Ok(None) };
            let query = format!("{} {}", artist.name, track.title);
            let found = parse::clips(&self.anonymous(&WEB, "search", json!({ "query": query, "params": ONLY_VIDEOS })).await?);
            let length = track.duration_ms.or(panel.length_ms);
            match found.into_iter().find(|clip| parse::same_recording(track, length, clip)) {
                Some(clip) => (clip.id.raw, Vec::new()),
                None => return Ok(None),
            }
        };
        stream::picture(self, &video, size).await.map(|clip| Some(Clip { segments, ..clip }))
    }

    async fn radio(&self, seed: &MediaId) -> Result<Vec<Track>> {
        own(seed, &[Kind::Track, Kind::Playlist, Kind::Artist, Kind::Album])?;
        let (body, skip) = match seed.kind {
            Kind::Track => (
                json!({
                    "videoId": seed.raw,
                    "playlistId": format!("RDAMVM{}", seed.raw),
                    "isAudioOnly": true,
                }),
                Some(seed.raw.as_str()),
            ),
            Kind::Playlist => (
                json!({
                    "playlistId": format!("RDAMPL{}", seed.raw),
                    "isAudioOnly": true,
                }),
                None,
            ),
            Kind::Artist | Kind::Album => {
                let json = self.web("browse", json!({ "browseId": seed.raw })).await?;
                if let Some(playlist) = parse::radio_playlist(&json) {
                    (json!({ "playlistId": playlist, "isAudioOnly": true }), None)
                } else {
                    let page = parse::collection_page(seed, &json)?;
                    let Some(first) = page.tracks.first() else {
                        return Ok(Vec::new());
                    };
                    (
                        json!({
                            "videoId": first.id.raw,
                            "playlistId": format!("RDAMVM{}", first.id.raw),
                            "isAudioOnly": true,
                        }),
                        None,
                    )
                }
            }
        };
        let json = self.web("next", body).await?;
        Ok(parse::radio_tracks(&json, skip))
    }

    async fn related(&self, track: &MediaId) -> Result<Vec<Shelf>> {
        own(track, &[Kind::Track])?;
        let next = self.web("next", json!({ "videoId": track.raw, "isAudioOnly": true })).await?;
        let Some(browse) = parse::related_page(&next) else {
            return Ok(Vec::new());
        };
        let json = self.web("browse", json!({ "browseId": browse })).await?;
        parse::related_shelves(&json)
    }
}

#[async_trait]
impl StreamResolver for YtMusic {
    async fn resolve(&self, track: &MediaId) -> Result<AudioStream> {
        own(track, &[Kind::Track])?;
        stream::resolve(self, &track.raw).await
    }
}
