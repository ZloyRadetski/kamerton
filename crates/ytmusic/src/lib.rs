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
use auth::{Change, Cookies, STEP_BROWSER, STEP_BROWSER_WAIT, STEP_COOKIE, STEP_OPEN, Session};
use cipher::Cipher;
use innertube::{ANDROID_MUSIC, Api, Credentials, ORIGIN, Profile, WEB};
use kamerton_core::{
    AudioStream, AuthState, Capabilities, Collection, CollectionPage, Error, HomeChip, HomeFeed, Kind, LibraryPage, LibrarySection,
    LoginInput, LoginProgress, LoginStep, Lyrics, MediaId, Page, Result, SearchResults, SecretStore, Service, ServiceInfo, Shelf,
    StreamResolver, Track,
};
use serde_json::{Map, Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

const INFO: ServiceInfo = ServiceInfo {
    id: "ytmusic",
    name: "YouTube Music",
    login_hint: "Вход через окно браузера",
    capabilities: Capabilities { library: true, likes: true, edit_playlists: true, lyrics: true, radio: true, related: true },
};

// Фильтры поиска веб-плеера (значения как в ytmusicapi, MIT).
const ONLY_SONGS: &str = "EgWKAQIIAWoMEA4QChADEAQQCRAF";
const ONLY_ALBUMS: &str = "EgWKAQIYAWoMEA4QChADEAQQCRAF";

/// «Мне понравилось» — обычный плейлист с постоянным именем.
const LIKED: &str = "LM";
/// Мелкие обновления cookie (`SIDCC`) сохраняем достаточно быстро, чтобы они не терялись при выходе.
const SAVE_EVERY: Duration = Duration::from_secs(30);

#[derive(Default)]
struct State {
    /// Растёт при входе и выходе: ответ на старый запрос не должен менять новый вход.
    generation: u64,
    session: Option<Session>,
    saved: Option<Instant>,
    unsaved: bool,
}

pub struct YtMusic {
    api: Api,
    cipher: Cipher,
    secrets: Arc<dyn SecretStore>,
    state: Mutex<State>,
    /// Запись и стирание секретов по очереди, чтобы поздняя запись не пережила выход.
    store: Arc<tokio::sync::Mutex<()>>,
    /// В тестах локальный браузер не запускаем.
    allow_browser: bool,
}

impl YtMusic {
    /// `cache` — папка для подготовленного скрипта плеера. Без неё он готовится заново при каждом запуске.
    pub fn new(secrets: Arc<dyn SecretStore>, cache: Option<PathBuf>) -> Result<Arc<Self>> {
        Self::with_options(secrets, cache, ORIGIN, true)
    }

    #[cfg(test)]
    fn with_base(secrets: Arc<dyn SecretStore>, cache: Option<PathBuf>, base: &str) -> Result<Arc<Self>> {
        Self::with_options(secrets, cache, base, false)
    }

    fn with_options(secrets: Arc<dyn SecretStore>, cache: Option<PathBuf>, base: &str, allow_browser: bool) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            api: Api::new(base)?,
            cipher: Cipher::new(cache),
            secrets,
            state: Mutex::default(),
            store: Arc::default(),
            allow_browser,
        }))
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
        let reply = self.api.post(profile, endpoint, object(body), credentials.as_ref()).await?;
        if credentials.is_some() {
            self.keep_cookies(generation, &reply.set_cookies).await;
        }
        Ok(reply.json)
    }

    async fn anonymous(&self, profile: &Profile, endpoint: &str, body: Value) -> Result<Value> {
        Ok(self.api.post(profile, endpoint, object(body), None).await?.json)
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
        let guard = self.store.clone().lock_owned().await;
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
        Ok(AuthState::SignedIn { account, premium })
    }

    async fn browse_library(&self, section: LibrarySection, next: Option<&str>) -> Result<LibraryPage> {
        self.signed_in()?;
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
            _ => LibraryPage::Collections(parse::library_collections(&json)?),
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
        Ok(self.auth())
    }

    async fn login_start(&self) -> Result<LoginStep> {
        if self.allow_browser
            && let Some(browser) = browser::detect()
        {
            return Ok(auth::step_browser(browser.name));
        }
        Ok(auth::step_open())
    }

    async fn login_submit(&self, step: &str, input: LoginInput) -> Result<LoginProgress> {
        match (step, input) {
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
        let json = self.web("browse", json!({ "continuation": list_token(next)? })).await?;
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

    async fn add_to_playlist(&self, playlist: &MediaId, track: &MediaId) -> Result<()> {
        own(playlist, &[Kind::Playlist])?;
        own(track, &[Kind::Track])?;
        self.signed_in()?;
        if playlist.raw == LIKED {
            return self.set_liked(track, true).await;
        }
        let body = json!({
            "playlistId": playlist.raw,
            "actions": [{ "action": "ACTION_ADD_VIDEO", "addedVideoId": track.raw }],
        });
        let json = self.web("browse/edit_playlist", body).await?;
        if json["status"] == "STATUS_SUCCEEDED" {
            Ok(())
        } else {
            Err(Error::Unavailable("не получилось добавить: возможно, плейлист чужой или трек в нём уже есть".into()))
        }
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
