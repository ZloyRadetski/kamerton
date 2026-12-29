use crate::{Collection, CollectionPage, Error, HomeFeed, Lyrics, MediaId, Page, Result, SearchResults, Shelf, Track};
use async_trait::async_trait;
use tokio::sync::broadcast;

/// Что сервис умеет. Интерфейс прячет то, чего нет, и не проверяет имя сервиса.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub library: bool,
    pub likes: bool,
    pub edit_playlists: bool,
    pub lyrics: bool,
    pub radio: bool,
    pub related: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    /// Постоянный идентификатор, он же префикс `MediaId`: `spotify`, `ytmusic`.
    pub id: &'static str,
    pub name: &'static str,
    /// Короткая подпись на экране выбора, например «Нужен Premium. Четыре шага».
    pub login_hint: &'static str,
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AuthState {
    #[default]
    SignedOut,
    SignedIn {
        account: String,
        premium: Option<bool>,
    },
}

/// Экран входа. Его описывает сервис, а интерфейс только рисует.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginStep {
    /// Постоянное имя шага, возвращается в `LoginInput`.
    pub id: &'static str,
    /// Номер с единицы и число шагов.
    pub number: u8,
    pub total: u8,
    pub title: String,
    pub text: String,
    pub instructions: Vec<String>,
    /// Кнопка со ссылкой: подпись и адрес. Открывает браузер.
    pub link: Option<(String, String)>,
    /// Короткий код, который нужно показать крупно.
    pub code: Option<String>,
    pub field: Option<LoginField>,
    pub note: Option<String>,
    /// Главная кнопка.
    pub action: String,
    /// Шаг может завершиться сам: интерфейс сразу зовёт `login_submit` с `LoginInput::Wait`.
    pub waits: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginField {
    Text {
        label: String,
        placeholder: String,
    },
    Secret {
        label: String,
        placeholder: String,
    },
    /// Выбор файла, в ответе приходит путь.
    File {
        label: String,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub enum LoginInput {
    /// Нажата главная кнопка на шаге без поля.
    Continue,
    Value(String),
    /// Дождаться внешнего события: входа в браузере или подключения плеера.
    Wait,
}

// Значение может быть ключом, поэтому в отладочный вывод оно не попадает.
impl std::fmt::Debug for LoginInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LoginInput::Continue => "Continue",
            LoginInput::Value(_) => "Value(<скрыто>)",
            LoginInput::Wait => "Wait",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginProgress {
    Next(Box<LoginStep>),
    Done(AuthState),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LibrarySection {
    Playlists,
    Albums,
    Artists,
    Tracks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryPage {
    Collections(Page<Collection>),
    Tracks(Page<Track>),
}

/// Один музыкальный сервис: вход, каталог и библиотека. Звуком занимается `Engine`.
/// Новый сервис = реализация этого типа и движок к нему.
#[async_trait]
pub trait Service: Send + Sync {
    fn info(&self) -> &ServiceInfo;

    fn auth(&self) -> AuthState;
    /// Поднять сохранённый вход. Если его нет, вернуть `SignedOut`, а не ошибку.
    async fn restore(&self) -> Result<AuthState>;
    /// Начать вход заново, вернуть первый незавершённый шаг.
    async fn login_start(&self) -> Result<LoginStep>;
    /// Ошибка оставляет пользователя на том же шаге. Вызов с `Wait` можно отменить, бросив future.
    async fn login_submit(&self, step: &str, input: LoginInput) -> Result<LoginProgress>;
    /// Выйти и удалить все данные аккаунта.
    async fn logout(&self) -> Result<()>;

    async fn home(&self) -> Result<Vec<Shelf>>;
    /// Главная с фильтрами рекомендаций и догрузкой полок вниз.
    async fn home_feed(&self, _chip: Option<&str>, _next: Option<&str>) -> Result<HomeFeed> {
        Ok(HomeFeed { chips: Vec::new(), shelves: self.home().await?, next: None })
    }
    async fn search(&self, query: &str) -> Result<SearchResults>;
    /// Альбом, плейлист или исполнитель.
    async fn open(&self, id: &MediaId) -> Result<CollectionPage>;
    /// Следующая порция треков страницы.
    async fn open_more(&self, _id: &MediaId, _next: &str) -> Result<Page<Track>> {
        Err(Error::Unsupported)
    }

    async fn library(&self, _section: LibrarySection, _next: Option<&str>) -> Result<LibraryPage> {
        Err(Error::Unsupported)
    }
    async fn is_liked(&self, _track: &MediaId) -> Result<bool> {
        Err(Error::Unsupported)
    }
    /// Проверить лайки сразу для пачки треков, если сервис это умеет одним запросом.
    async fn are_liked(&self, _tracks: &[MediaId]) -> Result<Vec<bool>> {
        Err(Error::Unsupported)
    }
    async fn set_liked(&self, _track: &MediaId, _liked: bool) -> Result<()> {
        Err(Error::Unsupported)
    }
    async fn add_to_playlist(&self, _playlist: &MediaId, _track: &MediaId) -> Result<()> {
        Err(Error::Unsupported)
    }
    async fn lyrics(&self, _track: &Track) -> Result<Option<Lyrics>> {
        Ok(None)
    }
    /// Подобрать похожие треки (радио по треку, исполнителю или списку).
    async fn radio(&self, _seed: &MediaId) -> Result<Vec<Track>> {
        Err(Error::Unsupported)
    }
    /// Похожие треки, альбомы, плейлисты и исполнители для выбранного трека.
    async fn related(&self, _track: &MediaId) -> Result<Vec<Shelf>> {
        Err(Error::Unsupported)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// Состояние трека. Приходит при каждой смене и примерно раз в секунду при игре.
    Status { track: MediaId, playing: bool, buffering: bool, position_ms: u64, duration_ms: Option<u64> },
    /// Трек доиграл, следующий движку не передавали.
    Ended { track: MediaId },
    /// Трек доиграл, движок сам начал тот, что получил через `set_next`.
    Advanced { from: MediaId, to: MediaId },
    /// Трек не играет.
    Failed { track: MediaId, error: Error },
    /// Сломался сам движок, а не отдельный трек.
    EngineFailed(Error),
}

/// То, что издаёт звук: наш плеер или внешний процесс.
///
/// `load`, `play`, `pause`, `seek`, `set_next` не ждут сеть: команда принята, результат
/// приходит событием. `activate` и `release` ждут по-настоящему.
#[async_trait]
pub trait Engine: Send + Sync {
    /// Подготовиться к работе, например запустить процесс.
    async fn activate(&self) -> Result<()>;
    /// После успешного возврата движок молчит и не держит процессы, звук и буферы.
    async fn release(&self) -> Result<()>;

    /// Заменить текущий трек. Переданный раньше `set_next` при этом забывается.
    async fn load(&self, track: &Track, position_ms: u64, play: bool) -> Result<()>;
    /// Следующий трек для перехода без паузы. `None` отменяет.
    async fn set_next(&self, track: Option<&Track>) -> Result<()>;
    async fn play(&self) -> Result<()>;
    async fn pause(&self) -> Result<()>;
    async fn seek(&self, position_ms: u64) -> Result<()>;
    /// От 0.0 до 1.0.
    async fn set_volume(&self, volume: f32) -> Result<()>;

    fn events(&self) -> broadcast::Receiver<EngineEvent>;
}

/// Готовый к проигрыванию адрес звука.
#[derive(Clone, PartialEq, Eq)]
pub struct AudioStream {
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// Например `audio/mp4; codecs="mp4a.40.2"`.
    pub mime: String,
    pub content_length: Option<u64>,
    pub duration_ms: Option<u64>,
}

/// Адрес может содержать личные метки, в журнал он не попадает.
impl std::fmt::Debug for AudioStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioStream").field("mime", &self.mime).field("content_length", &self.content_length).finish_non_exhaustive()
    }
}

/// Даёт нашему плееру адрес звука. Нужен сервисам, которые отдают поток.
#[async_trait]
pub trait StreamResolver: Send + Sync {
    /// Адреса живут недолго: плеер зовёт это перед игрой и ещё раз, если адрес перестал работать.
    async fn resolve(&self, track: &MediaId) -> Result<AudioStream>;
}
