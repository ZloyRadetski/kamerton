//! Spotify: каталог и библиотека через Web API, звук через Soloist.
//! Ключи у каждого пользователя свои, секреты живут только в `SecretStore`.

mod api;
mod auth;
mod catalog;
mod engine;
mod login;
mod platform;
mod player;
mod protocol;
#[cfg(target_os = "linux")]
mod pulse;
mod soloist;
mod store;

pub use engine::SoloistEngine;

use async_trait::async_trait;
use kamerton_core::{
    AuthState, Capabilities, CollectionPage, HomeFeed, Kind, LibraryPage, LibrarySection, LoginInput, LoginProgress, LoginStep, MediaId,
    Page, Result, SearchResults, SecretStore, Service, ServiceInfo, Shelf, Track,
};
use std::{path::PathBuf, sync::Arc, time::Duration};

const INFO: ServiceInfo = ServiceInfo {
    id: "spotify",
    name: "Spotify",
    login_hint: "Нужен Premium. Четыре шага",
    capabilities: Capabilities { library: true, likes: true, edit_playlists: true, lyrics: false, radio: true, related: true, download: false, clips: false, transitions: false },
};

/// Адреса и сроки. Менять нужно только в тестах.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Config {
    pub api: String,
    pub accounts: String,
    /// За сколько до конца трека отдаём Soloist следующий.
    pub handover: Duration,
    /// Сколько ждём запуска Soloist. Меньше, чем ждёт сессия.
    pub startup: Duration,
    /// Сколько ждём, пока Soloist начнёт трек.
    pub load: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api: "https://api.spotify.com/v1".into(),
            accounts: "https://accounts.spotify.com".into(),
            handover: Duration::from_secs(15),
            startup: Duration::from_secs(20),
            load: Duration::from_secs(15),
        }
    }
}

pub struct Spotify {
    api: api::Api,
    soloist: Arc<soloist::Soloist>,
    engine: Arc<SoloistEngine>,
    login: login::Login,
    auth: std::sync::Mutex<AuthState>,
}

impl Spotify {
    /// `data_dir` — отдельная папка только для Spotify: при выходе всё в ней удаляется.
    pub fn new(secrets: Arc<dyn SecretStore>, data_dir: impl Into<PathBuf>) -> Arc<Self> {
        Self::with_config(secrets, data_dir, Config::default())
    }

    #[doc(hidden)]
    pub fn with_config(secrets: Arc<dyn SecretStore>, data_dir: impl Into<PathBuf>, config: Config) -> Arc<Self> {
        // Провайдер криптографии один на программу. Если его уже поставили, это не ошибка.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let store = store::Store::new(secrets);
        let soloist = Arc::new(soloist::Soloist::new(store.clone(), data_dir.into()));
        Arc::new(Self {
            api: api::Api::new(store, config.clone()),
            engine: Arc::new(SoloistEngine::new(soloist.clone(), config)),
            soloist,
            login: login::Login::default(),
            auth: Default::default(),
        })
    }

    pub fn engine(&self) -> Arc<SoloistEngine> {
        self.engine.clone()
    }

    /// Сколько дней ещё проработает сборка Soloist. `None`, если понять не удалось.
    /// Дата сборки берётся из вывода `--version`, его формат в документации не описан.
    pub async fn soloist_days_left(&self) -> Option<i64> {
        self.soloist.days_left().await
    }

    fn set_auth(&self, state: AuthState) {
        *self.auth.lock().unwrap() = state;
    }

    /// Вход отозван или истёк: запоминаем это, чтобы `auth` не врал.
    fn check<T>(&self, result: Result<T>) -> Result<T> {
        if matches!(result, Err(kamerton_core::Error::AuthRequired)) {
            self.set_auth(AuthState::SignedOut);
        }
        result
    }
}

#[async_trait]
impl Service for Spotify {
    fn info(&self) -> &ServiceInfo {
        &INFO
    }
    fn failures(&self) -> u64 {
        self.api.failures()
    }
    fn auth(&self) -> AuthState {
        self.auth.lock().unwrap().clone()
    }
    async fn restore(&self) -> Result<AuthState> {
        let state = self.restore_state().await?;
        self.set_auth(state.clone());
        Ok(state)
    }
    async fn login_start(&self) -> Result<LoginStep> {
        self.begin_login().await
    }
    async fn login_submit(&self, step: &str, input: LoginInput) -> Result<LoginProgress> {
        self.submit_login(step, input).await
    }
    async fn logout(&self) -> Result<()> {
        self.login.cancel().await;
        // Сначала процесс, потом его папка.
        kamerton_core::Engine::release(&*self.engine).await?;
        self.set_auth(AuthState::SignedOut);
        self.api.forget().await?;
        self.soloist.wipe().await
    }

    async fn home(&self) -> Result<Vec<Shelf>> {
        self.check(self.api.home().await)
    }
    async fn home_feed(&self, chip: Option<&str>, next: Option<&str>) -> Result<HomeFeed> {
        self.check(self.api.home_feed(chip, next).await)
    }
    async fn search(&self, query: &str) -> Result<SearchResults> {
        self.check(self.api.search(query).await)
    }
    async fn open(&self, id: &MediaId) -> Result<CollectionPage> {
        self.check(self.api.open(id).await)
    }
    async fn open_more(&self, id: &MediaId, next: &str) -> Result<Page<Track>> {
        self.check(self.api.open_more(id, next).await)
    }
    async fn library(&self, section: LibrarySection, next: Option<&str>) -> Result<LibraryPage> {
        self.check(self.api.library(section, next).await)
    }
    async fn is_liked(&self, track: &MediaId) -> Result<bool> {
        self.check(self.api.is_liked(track).await)
    }
    async fn are_liked(&self, tracks: &[MediaId]) -> Result<Vec<bool>> {
        self.check(self.api.are_liked(tracks).await)
    }
    async fn set_liked(&self, track: &MediaId, liked: bool) -> Result<()> {
        self.check(self.api.set_liked(track, liked).await)
    }
    async fn add_to_playlist(&self, playlist: &MediaId, track: &MediaId) -> Result<bool> {
        self.check(self.api.add_to_playlist(playlist, track).await)
    }
    async fn remove_from_playlist(&self, playlist: &MediaId, track: &MediaId) -> Result<()> {
        self.check(self.api.remove_from_playlist(playlist, track).await)
    }
    async fn radio(&self, seed: &MediaId) -> Result<Vec<Track>> {
        let soloist = if seed.kind == Kind::Track { self.engine.autoplay_for(&seed.raw) } else { Vec::new() };
        self.check(self.api.radio_with_autoplay(seed, &soloist).await)
    }
    async fn related(&self, track: &MediaId) -> Result<Vec<Shelf>> {
        let soloist = self.engine.autoplay_for(&track.raw);
        self.check(self.api.related_with_autoplay(track, &soloist).await)
    }
    fn late(&self, owner: Option<&MediaId>, tracks: &[Track]) -> Option<String> {
        catalog::collaborators(owner, tracks)
    }
    async fn late_shelves(&self, late: &str) -> Result<Vec<Shelf>> {
        self.check(self.api.collaborators_shelf(late).await)
    }
}
