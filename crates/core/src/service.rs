use crate::{Collection, CollectionPage, Error, HomeFeed, Lyrics, MediaId, Page, Result, SearchResults, Shelf, Track};
use async_trait::async_trait;
use std::time::SystemTime;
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
    /// Треки можно держать на диске и слушать без сети.
    pub download: bool,
    /// У треков бывают клипы: `Service::clip`.
    pub clips: bool,
    /// Звук играем мы сами, поэтому можем плавно приглушать его и накладывать треки.
    pub transitions: bool,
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

    /// Сколько запросов к каталогу не удалось из-за сети или лимита. Страницу из нескольких запросов
    /// сервис отдаёт и без части полок; по росту числа видно, что она неполная.
    fn failures(&self) -> u64 {
        0
    }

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
    /// `false` — трек там уже был, второй раз не добавляем.
    async fn add_to_playlist(&self, _playlist: &MediaId, _track: &MediaId) -> Result<bool> {
        Err(Error::Unsupported)
    }
    /// Убрать трек из своего плейлиста, все его повторы сразу.
    async fn remove_from_playlist(&self, _playlist: &MediaId, _track: &MediaId) -> Result<()> {
        Err(Error::Unsupported)
    }
    /// В каких своих плейлистах трек уже есть. Пусто и тогда, когда сервис этого не говорит.
    async fn playlists_with(&self, _track: &MediaId) -> Result<Vec<MediaId>> {
        Ok(Vec::new())
    }
    async fn lyrics(&self, _track: &Track) -> Result<Option<Lyrics>> {
        Ok(None)
    }
    /// Картинка клипа без звука: звук остаётся за движком. `None` — клипа нет или он не совпадает с записью.
    /// `size` — желаемая меньшая сторона в точках.
    async fn clip(&self, _track: &Track, _size: u32) -> Result<Option<Clip>> {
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
    /// Полки в конце страницы, которые стоят отдельных запросов и нужны, только если до них долистали.
    /// Здесь лишь метка для `late_shelves`, в сеть ходить нельзя. `owner` — исполнитель самой страницы.
    fn late(&self, _owner: Option<&MediaId>, _tracks: &[Track]) -> Option<String> {
        None
    }
    async fn late_shelves(&self, _late: &str) -> Result<Vec<Shelf>> {
        Err(Error::Unsupported)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EngineEvent {
    /// Состояние трека. Приходит при каждой смене и примерно раз в секунду при игре.
    Status { track: MediaId, playing: bool, buffering: bool, position_ms: u64, duration_ms: Option<u64> },
    /// Трек доиграл, следующий движку не передавали.
    Ended { track: MediaId },
    /// Трек доиграл, движок сам начал тот, что получил через `set_next`.
    Advanced { from: MediaId, to: MediaId },
    /// Громкость изменилась снаружи (системный микшер, таскбар), `0.0..=1.0`.
    VolumeChanged(f32),
    /// Трек не играет.
    Failed { track: MediaId, error: Error },
    /// Сломался сам движок, а не отдельный трек.
    EngineFailed(Error),
}

/// То, что издаёт звук: наш плеер или внешний процесс.
///
/// `load`, `play`, `pause`, `seek`, `set_next` не ждут сеть: команда принята, результат
/// приходит событием. `activate` и `release` ждут по-настоящему.
/// Как звук начинается, замолкает и переходит от трека к треку.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Transitions {
    /// Пауза, продолжение и смена трека вручную — с коротким затуханием.
    pub smooth: bool,
    /// Сколько конец трека звучит вместе с началом следующего. 0 — встык.
    pub crossfade_ms: u32,
}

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
    /// Можно звать и до `activate`. Движок без такой возможности ничего не делает.
    async fn set_transitions(&self, _wanted: Transitions) -> Result<()> {
        Ok(())
    }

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
    /// До какого времени адрес можно брать повторно. `None` — неизвестно.
    pub expires: Option<SystemTime>,
}

/// Адрес может содержать личные метки, в журнал он не попадает.
impl std::fmt::Debug for AudioStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioStream").field("mime", &self.mime).field("content_length", &self.content_length).finish_non_exhaustive()
    }
}

/// Картинка клипа, которую показывают под звук трека.
#[derive(Clone, PartialEq, Eq)]
pub struct Clip {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Какие куски клипа каким местам трека соответствуют. Пусто — клип идёт секунда в секунду.
    pub segments: Vec<Segment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub track_ms: u64,
    pub clip_ms: u64,
    pub length_ms: u64,
}

impl Clip {
    /// Какое место клипа показывать на этой секунде трека. `None` — здесь клип с записью расходится.
    pub fn at(&self, track_ms: u64) -> Option<u64> {
        if self.segments.is_empty() {
            return Some(track_ms);
        }
        let s = self.segments.iter().find(|s| (s.track_ms..s.track_ms.saturating_add(s.length_ms)).contains(&track_ms))?;
        Some(s.clip_ms + (track_ms - s.track_ms))
    }
}

/// Адрес, как и у звука, в журнал не попадает.
impl std::fmt::Debug for Clip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Clip({}x{}, {} к/с)", self.width, self.height, self.fps)
    }
}

/// Даёт нашему плееру адрес звука. Нужен сервисам, которые отдают поток.
#[async_trait]
pub trait StreamResolver: Send + Sync {
    /// Адреса живут недолго: плеер зовёт это перед игрой и ещё раз, если адрес перестал работать.
    async fn resolve(&self, track: &MediaId) -> Result<AudioStream>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_follows_the_map_of_the_track() {
        let mut clip = Clip { url: String::new(), headers: Vec::new(), width: 640, height: 360, fps: 25, segments: Vec::new() };
        assert_eq!(clip.at(5_000), Some(5_000), "без карты время общее");
        // У клипа длинное вступление, а в середине вставка, которой в песне нет.
        clip.segments = vec![
            Segment { track_ms: 0, clip_ms: 12_000, length_ms: 60_000 },
            Segment { track_ms: 61_000, clip_ms: 90_000, length_ms: 30_000 },
        ];
        assert_eq!((clip.at(0), clip.at(59_999)), (Some(12_000), Some(71_999)));
        assert_eq!((clip.at(60_000), clip.at(61_500), clip.at(91_000)), (None, Some(90_500), None));
    }
}
