//! Два ненастоящих сервиса с входом в несколько шагов.

use super::{Mode, content};
use async_trait::async_trait;
use kamerton_core::*;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};

/// Сколько «ждём» браузер или плеер.
const EXTERNAL_WAIT: Duration = Duration::from_secs(6);

pub struct DemoService {
    info: ServiceInfo,
    mode: Mode,
    long: bool,
    shelves: bool,
    account: Mutex<bool>,
    liked: Mutex<HashSet<MediaId>>,
}

impl DemoService {
    pub fn new(info: ServiceInfo, mode: Mode, signed_in: bool, long: bool, shelves: bool) -> Arc<Self> {
        let liked = [0, 2, 3].map(|i| content::track(info.id, i).id).into();
        Arc::new(Self { info, mode, long, shelves, account: Mutex::new(signed_in), liked: Mutex::new(liked) })
    }

    fn signed_in(&self) -> AuthState {
        AuthState::SignedIn { account: "demo".into(), premium: (self.info.id == "spotify").then_some(true) }
    }

    /// Задержки и ошибки выбранного режима.
    async fn catalogue(&self) -> Result<()> {
        match self.mode {
            Mode::Normal => Ok(()),
            Mode::Loading => std::future::pending().await,
            Mode::Offline => Err(Error::Offline),
            Mode::Outdated => Err(Error::PlayerOutdated(
                "Сборке больше 90 дней, и Spotify с ней не играет. Скачай новую: входить заново не нужно.".into(),
            )),
        }
    }

    fn steps(&self) -> Vec<LoginStep> {
        let step = |id, title: &str, text: &str, action: &str| LoginStep {
            id,
            number: 1,
            total: 1,
            title: title.into(),
            text: text.into(),
            instructions: Vec::new(),
            link: None,
            code: None,
            field: None,
            note: None,
            action: action.into(),
            waits: false,
        };
        let lines = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
        let link = |label: &str, url: &str| Some((label.to_string(), url.to_string()));
        if self.info.id != "spotify" {
            let mut steps = vec![
                LoginStep {
                    instructions: lines(&["Открой приватное окно браузера", "Войди в свой аккаунт на music.youtube.com"]),
                    link: link("Открыть YouTube Music", "https://music.youtube.com/"),
                    ..step("open", "Войди в браузере", "Пароль вводишь там, Kamerton его не видит.", "Я вошёл")
                },
                LoginStep {
                    instructions: lines(&["Нажми F12, открой вкладку «Сеть» и обнови страницу", "Скопируй значение Cookie и вставь сюда"]),
                    field: Some(LoginField::Secret { label: "Cookie".into(), placeholder: "SID=…; SAPISID=…".into() }),
                    note: Some("Cookie открывают доступ к аккаунту, никому их не показывай.".into()),
                    ..step("cookie", "Скопируй cookie", "Всё в том же окне.", "Войти")
                },
            ];
            for (i, s) in steps.iter_mut().enumerate() {
                s.number = i as u8 + 1;
                s.total = 2;
            }
            return steps;
        }
        let mut steps = vec![
            LoginStep {
                instructions: lines(&[
                    "Открой сайт Spotify для разработчиков",
                    "Создай приложение с любым названием",
                    "Скопируй Client ID и вставь сюда",
                ]),
                link: link("Открыть сайт Spotify", "https://developer.spotify.com/dashboard"),
                field: Some(LoginField::Text { label: "Client ID".into(), placeholder: "Вставь Client ID".into() }),
                ..step("client", "Доступ к библиотеке", "Нужен для поиска и твоих плейлистов.", "Войти через браузер")
            },
            LoginStep {
                instructions: lines(&["Скачай Soloist с сайта Spotify", "Выбери скачанный файл здесь"]),
                link: link("Открыть страницу загрузки", "https://developer.spotify.com/"),
                note: Some("Каждая сборка работает 90 дней. Напомним заранее.".into()),
                field: Some(LoginField::File { label: "Файл Soloist".into() }),
                ..step(
                    "player",
                    "Скачай Soloist",
                    "Это официальный плеер Spotify без окна. Он играет звук, а управляешь ты из Kamerton.",
                    "Выбрать файл",
                )
            },
            LoginStep {
                link: link("Получить ключ", "https://developer.spotify.com/dashboard"),
                field: Some(LoginField::Secret { label: "Ключ Soloist".into(), placeholder: "Вставь ключ".into() }),
                note: Some("Ключ хранится в защищённом хранилище этого устройства.".into()),
                ..step("key", "Вставь ключ", "Личный ключ Soloist создаётся на том же сайте. Никому его не показывай.", "Продолжить")
            },
            LoginStep {
                instructions: lines(&[
                    "Открой Spotify на любом устройстве в этой же сети",
                    "Включи любой трек",
                    "Нажми на значок устройств и выбери Kamerton",
                ]),
                waits: true,
                ..step(
                    "connect",
                    "Выбери Kamerton в Spotify",
                    "Последний шаг, нужен один раз. Потом приложение Spotify можно закрыть.",
                    "Проверить подключение",
                )
            },
        ];
        for (i, s) in steps.iter_mut().enumerate() {
            s.number = i as u8 + 1;
            s.total = 4;
        }
        steps
    }

    /// Шаг с номером с нуля, для снимков.
    pub fn step(&self, index: usize) -> Option<LoginStep> {
        self.steps().into_iter().nth(index)
    }
}

#[async_trait]
impl Service for DemoService {
    fn info(&self) -> &ServiceInfo {
        &self.info
    }

    fn auth(&self) -> AuthState {
        if *self.account.lock().unwrap_or_else(|e| e.into_inner()) { self.signed_in() } else { AuthState::SignedOut }
    }

    async fn restore(&self) -> Result<AuthState> {
        Ok(self.auth())
    }

    async fn login_start(&self) -> Result<LoginStep> {
        self.step(0).ok_or(Error::Unsupported)
    }

    async fn login_submit(&self, step: &str, input: LoginInput) -> Result<LoginProgress> {
        let steps = self.steps();
        let index = steps.iter().position(|s| s.id == step).ok_or(Error::Unsupported)?;
        let current = &steps[index];
        match (&current.field, &input) {
            (Some(_), LoginInput::Value(v)) if v.is_empty() => {
                return Err(Error::InvalidInput("Поле пустое".into()));
            }
            _ if current.waits => tokio::time::sleep(EXTERNAL_WAIT).await,
            _ => {}
        }
        match steps.into_iter().nth(index + 1) {
            Some(next) => Ok(LoginProgress::Next(Box::new(next))),
            None => {
                *self.account.lock().unwrap_or_else(|e| e.into_inner()) = true;
                Ok(LoginProgress::Done(self.signed_in()))
            }
        }
    }

    async fn logout(&self) -> Result<()> {
        *self.account.lock().unwrap_or_else(|e| e.into_inner()) = false;
        Ok(())
    }

    async fn home(&self) -> Result<Vec<Shelf>> {
        self.catalogue().await?;
        Ok(content::home(self.info.id))
    }

    async fn home_feed(&self, _chip: Option<&str>, next: Option<&str>) -> Result<HomeFeed> {
        self.catalogue().await?;
        if next.is_some() {
            return Ok(HomeFeed::default());
        }
        let chips = if self.info.id == "spotify" {
            vec![
                HomeChip { title: String::new(), token: "period:short".into() },
                HomeChip { title: String::new(), token: "period:medium".into() },
                HomeChip { title: String::new(), token: "period:long".into() },
            ]
        } else {
            vec![
                HomeChip { title: String::new(), token: "explore".into() },
                HomeChip { title: "Релакс".into(), token: "p:relax".into() },
                HomeChip { title: "Энергия".into(), token: "p:energy".into() },
            ]
        };
        let shelves = if self.shelves { content::track_shelves(self.info.id) } else { content::home(self.info.id) };
        Ok(HomeFeed { chips, shelves, next: None })
    }

    async fn search(&self, query: &str) -> Result<SearchResults> {
        self.catalogue().await?;
        let query = query.to_lowercase();
        let has = |text: &str| text.to_lowercase().contains(&query);
        let id = self.info.id;
        let tracks = content::tracks_from(id, 0).into_iter().filter(|t| has(&t.title) || has(&t.artist_line())).collect();
        let collections =
            content::artists(id).into_iter().chain(content::albums(id)).chain(content::playlists(id)).filter(|c| has(&c.title)).collect();
        Ok(SearchResults { tracks, collections })
    }

    async fn open(&self, id: &MediaId) -> Result<CollectionPage> {
        self.catalogue().await?;
        let service = self.info.id;
        let known = content::artists(service)
            .into_iter()
            .chain(content::albums(service))
            .chain(content::playlists(service))
            .chain(content::home(service).into_iter().flat_map(|s| s.items))
            .find(|c| c.id == *id);
        let mut info = known.unwrap_or_else(|| content::collection(service, id.kind, &id.raw, "", 0, "violet"));
        let mut shelves = Vec::new();
        let tracks = match id.kind {
            Kind::Artist => {
                let albums = content::artist_albums(service, &id.raw);
                if !albums.is_empty() {
                    shelves.push(Shelf::collections("@shelf-albums-singles", albums));
                }
                info.track_count = None;
                content::tracks_from(service, 0).into_iter().filter(|t| t.artist_line() == id.raw).collect()
            }
            _ => {
                // У каждой коллекции свой порядок, чтобы они различались.
                let first = match info.title.as_str() {
                    "Любимое" | "Понравилось" | "Каверы" => 0,
                    title => title.len() % 9,
                };
                if self.long { content::long_list(service, 200) } else { content::tracks_from(service, first) }
            }
        };
        if id.kind == Kind::Playlist {
            info.subtitle = String::new();
            info.track_count = Some(tracks.len() as u32);
        } else {
            info.subtitle = String::new();
        }
        Ok(CollectionPage { info, tracks, next: None, shelves, editable: id.kind == Kind::Playlist })
    }

    async fn library(&self, section: LibrarySection, _next: Option<&str>) -> Result<LibraryPage> {
        let id = self.info.id;
        let collections = |items| Ok(LibraryPage::Collections(Page { items, next: None }));
        match section {
            // Плейлисты нужны и боковой панели, поэтому в учебных ошибках они есть.
            LibrarySection::Playlists => collections(content::playlists(id)),
            LibrarySection::Albums => collections(content::albums(id)),
            LibrarySection::Artists => collections(content::artists(id)),
            LibrarySection::Tracks => {
                self.catalogue().await?;
                Ok(LibraryPage::Tracks(Page { items: content::tracks_from(id, 0), next: None }))
            }
        }
    }

    async fn is_liked(&self, track: &MediaId) -> Result<bool> {
        Ok(self.liked.lock().unwrap_or_else(|e| e.into_inner()).contains(track))
    }

    async fn are_liked(&self, tracks: &[MediaId]) -> Result<Vec<bool>> {
        let set = self.liked.lock().unwrap_or_else(|e| e.into_inner());
        Ok(tracks.iter().map(|t| set.contains(t)).collect())
    }

    async fn set_liked(&self, track: &MediaId, liked: bool) -> Result<()> {
        let mut set = self.liked.lock().unwrap_or_else(|e| e.into_inner());
        if liked {
            set.insert(track.clone());
        } else {
            set.remove(track);
        }
        Ok(())
    }

    async fn add_to_playlist(&self, _playlist: &MediaId, _track: &MediaId) -> Result<bool> {
        Ok(true)
    }

    async fn remove_from_playlist(&self, _playlist: &MediaId, _track: &MediaId) -> Result<()> {
        Ok(())
    }

    async fn playlists_with(&self, _track: &MediaId) -> Result<Vec<MediaId>> {
        Ok(content::playlists(self.info.id).into_iter().skip(1).step_by(2).map(|c| c.id).collect())
    }

    async fn lyrics(&self, track: &Track) -> Result<Option<Lyrics>> {
        Ok(content::lyrics(track))
    }

    async fn radio(&self, seed: &MediaId) -> Result<Vec<Track>> {
        let mut tracks = content::tracks_from(self.info.id, 1);
        tracks.retain(|t| &t.id != seed);
        Ok(tracks)
    }

    async fn related(&self, track: &MediaId) -> Result<Vec<Shelf>> {
        self.catalogue().await?;
        let mut tracks = content::tracks_from(self.info.id, 2);
        tracks.retain(|t| &t.id != track);
        Ok(vec![
            Shelf::tracks("@shelf-similar-tracks", tracks.into_iter().take(5).collect()),
            Shelf::collections("@shelf-albums-singles", content::albums(self.info.id)),
        ])
    }
}
