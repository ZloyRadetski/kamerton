//! Тонкий контроллер: состояние сессии и ответы сервисов → модель интерфейса,
//! действия пользователя → команды и вызовы сервиса. Slint здесь не нужен.

mod build;
mod downloads;
pub(crate) mod film;
pub(crate) mod listens;
mod login;
pub mod model;
mod pages;
pub(crate) mod prefs;
mod stats;
#[cfg(test)]
mod tests;

use crate::i18n::{Catalog, Language};
use crate::lyrics::{timed, word_timed};
use crate::video::Moving;
use crate::{
    covers::Registry,
    errors,
    ui::{ErrorFix, Screen, Turn},
};
use kamerton_core::{
    effects::{Group, Matcher},
    arrange::{CollectionSort, CollectionSortKey, Sort, SortKey, fold, matches},
    blocklist::{filter_autoplay, filter_shelves},
    gate::background,
    Artwork, AuthState, Capabilities, Collection, CollectionPage, Command, Error, HomeChip, HomeFeed, Kind, LibraryPage, LibrarySection,
    LoginProgress, LoginStep, Lyrics, MediaId, Page, PlayerState, Repeat, Result, SearchResults, Service, SessionHandle, Shelf, Track, Transitions,
};
use model::PositionModel;
use pages::{Body, Key, Pages, What, same_list};
pub use prefs::{CloseAction, LyricsProvider, LyricsProviderPref, Prefs};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{runtime::Handle, task::AbortHandle};

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);
const TOAST_TIME: Duration = Duration::from_millis(2200);
const ERROR_TOAST_TIME: Duration = Duration::from_secs(5);
const CONFIRM_TIME: Duration = Duration::from_secs(4);
const RECENT_LIMIT: usize = 8;
/// Полка, которую сервис отдаёт отдельно, см. `Service::late`.
const LATE_SHELF: &str = "@shelf-collaborators";
const WIDE_FROM: f32 = 720.0;
/// Разделы навигации по порядку: так они стоят сбоку и внизу. Тот же порядок в `Nav.tab-index`.
const TABS: [Screen; 5] = [Screen::Home, Screen::Search, Screen::Library, Screen::Stats, Screen::Settings];
pub(crate) const SIDE_FROM: f32 = 1080.0;
/// Тише этого громкость не запоминаем: ползунок, уводимый в ноль, проходит через неё.
const QUIETEST: f32 = 0.05;
/// Специальный идентификатор виртуального плейлиста «Любимые треки».
pub(crate) const LIKED_RAW: &str = "__kamerton_liked__";

pub(crate) fn is_liked_playlist(id: &MediaId) -> bool {
    id.kind == Kind::Playlist && id.raw == LIKED_RAW
}

/// У YouTube «Понравившиеся» ещё и обычный плейлист.
pub(crate) const LIKED_YOUTUBE: &str = "LM";

pub(crate) fn is_liked_youtube(id: &MediaId) -> bool {
    id.service == "ytmusic" && id.kind == Kind::Playlist && id.raw == LIKED_YOUTUBE
}

/// Карточка, о которой известно только то, что нужно для открытия: остальное придёт со страницей.
fn bare_card(id: MediaId, title: String, artwork: Artwork) -> Collection {
    Collection { id, title, subtitle: String::new(), track_count: None, artwork, url: None }
}

/// Открыть коллекцию или виртуальный плейлист «Любимые треки».
async fn open_collection(service: Arc<dyn Service>, card: Collection) -> Result<CollectionPage> {
    if is_liked_playlist(&card.id) {
        match service.library(LibrarySection::Tracks, None).await? {
            LibraryPage::Tracks(page) => Ok(CollectionPage { info: card, tracks: page.items, next: page.next, shelves: Vec::new(), editable: false }),
            LibraryPage::Collections(_) => Err(Error::ServiceChanged("вместо треков пришло другое".into())),
        }
    } else {
        service.open(&card.id).await
    }
}

/// Перечитанная страница приходит без нижних полок: оставляем уже показанные.
fn carry_late(old: &[Shelf], new: &mut Vec<Shelf>) {
    if !new.iter().any(|s| s.title == LATE_SHELF) {
        new.extend(old.iter().filter(|s| s.title == LATE_SHELF).cloned());
    }
}

/// Перечитать показанную страницу. Начало списка прежнее — хвост оставляем, иначе собираем его
/// заново и отдаём целиком, чтобы список на экране не укорачивался.
async fn reread_collection(service: Arc<dyn Service>, card: Collection, old: CollectionPage) -> Result<CollectionPage> {
    let mut page = open_collection(service.clone(), card).await?;
    if same_list(&old, &page) {
        page.tracks = old.tracks;
        page.next = None;
    } else if old.next.is_none() {
        while let Some(next) = page.next.take() {
            let more = more_tracks(service.clone(), source_of(&page.info.id), next).await?;
            page.tracks.extend(more.items);
            page.next = more.next;
        }
    }
    Ok(page)
}

/// Перечитывание того, что уже на экране, уступает очередь остальным запросам.
async fn when_free<T>(quiet: bool, page: impl Future<Output = T>) -> T {
    if quiet { background(page).await } else { page.await }
}

/// Чей это ответ: по нему страница ляжет в память, даже если её уже закрыли.
pub struct Fetched {
    key: Option<Key>,
    /// Часть запросов не удалась, и страница могла прийти неполной.
    partial: bool,
}

/// Дождаться страницы и заметить, не потерялось ли что-то по дороге.
async fn fetched<T>(service: &Arc<dyn Service>, key: Option<Key>, page: impl Future<Output = Result<T>>) -> (Fetched, Result<T>) {
    let before = service.failures();
    let result = page.await;
    (Fetched { key, partial: service.failures() != before }, result)
}

/// Действия пользователя.
#[derive(Debug, Clone)]
pub enum Action {
    Go(Screen),
    Back,
    OpenPlayer(bool),
    ToggleLyricsSize,
    Resized { width: f32, height: f32 },
    Fix(ErrorFix),
    Scrolled(f32),
    OpenCard(i32),
    PlayCard(i32),
    PlayTrack(i32),
    LikeTrack(i32),
    /// Меню «куда сохранить» для трека из списка (сердечко/плюс в строке).
    SaveTrack { index: i32, x: f32, y: f32 },
    Menu { index: i32, x: f32, y: f32 },
    CardMenu { key: i32, x: f32, y: f32 },
    PlayAll { shuffle: bool },
    LoadMore,
    QueueJump(i32),
    QueueMove { from: i32, to: i32 },
    QueueRemove(i32),
    QueueClear,
    Recent(String),
    ClearRecent,
    OpenShelf(i32),
    Query(String),
    QueryAccepted,
    SearchFilter(i32),
    LibraryTab(i32),
    StatsPeriod(i32),
    Toggle,
    Next,
    Previous,
    /// Прошлый трек, даже если текущий играет давно.
    PreviousTrack,
    Seek(f32),
    SeekBy(i32),
    Like,
    /// Меню «куда сохранить» для играющего трека.
    SaveCurrent { x: f32, y: f32 },
    Shuffle,
    Repeat,
    Volume(f32),
    /// Выключить звук или вернуть прежнюю громкость.
    ToggleMute,
    LyricLine(i32),
    /// Текст позже (больше нуля) или раньше на столько шагов; ноль — вернуть как было.
    ShiftLyrics(i32),
    Select(String),
    Connect(String),
    Logout(String),
    ToggleTint,
    ToggleEffects,
    ToggleEffect(String),
    /// Включить или выключить весь раздел эффектов.
    SetEffectGroup(Group, bool),
    ToggleSmooth,
    SetCrossfade(i32),
    ToggleWords,
    ToggleClips,
    ToggleMotion,
    ToggleLyricsProvider(String),
    MoveLyricsProvider { id: String, delta: i32 },
    ToggleBlockFeatured,
    ToggleAutoplay,
    Unblock(String),
    SetLanguage(i32),
    SetCloseAction(i32),
    ClosePromptOpen(bool),
    LoginSubmit(String),
    LoginBack,
    MenuClose,
    PlayNext,
    Enqueue,
    MenuRadio,
    MenuRelated,
    MenuLike,
    MenuBlockTrack,
    MenuBlockArtist,
    BlockPageArtist,
    PageRadio,
    HomeChip(String),
    ChoosePlaylist,
    FilterPlaylists(String),
    AddTo(i32),
    /// Убрать трек из плейлиста, в котором открыли меню.
    MenuRemove,
    MenuPlayCard,
    MenuTogglePin,
    MenuMovePin(i32),
    /// Закрепить открытую страницу или открепить.
    Pin,
    /// Перевести фокус в поле поиска внутри списка или библиотеки.
    FocusFind,
    /// Поиск внутри открытого списка.
    Find(String),
    /// Порядок списка; повторный выбор переворачивает, третий — сбрасывает.
    Sort(SortKey),
    SortMenuOpen { x: f32, y: f32 },
    SortMenuClose,
    ColumnsMenuOpen { x: f32, y: f32 },
    ColumnsMenuClose,
    ColumnToggle(i32),
    ColumnsSaveWidths([f32; 6]),
    ColumnsReset,
    /// Страница альбома или исполнителя трека.
    Link { place: Place, to: LinkTo },
    ToastAct(ErrorFix),
    ToastUndo,
    MenuDownload,
    MenuUndownload,
    MenuRetryDownload,
    PageDownload,
    DownloadsToggle,
    DownloadsPause,
    DownloadsRetry,
    DownloadsClear,
    DownloadsAuto,
    DownloadsCount(i32),
    DownloadsLimit(i32),
    DownloadsFolder,
    DownloadsFolderReset,
    DownloadsAnswer(bool),
    /// Удалить не до конца скачанный список.
    DownloadsDiscard,
    UpdateToggleAuto,
    UpdateCheck,
    UpdateInstall,
    UpdateCancel,
    UpdateSkip,
    UpdateRestart,
    AndroidUpdateResult { status: i32, message: String },
}

/// Чей это ответ: сервис и номер запроса.
#[derive(Debug, Clone)]
pub struct Ticket {
    service: String,
    seq: u64,
}

/// Всё, что приходит в контроллер.
pub enum Msg {
    Ui(Action),
    State(Box<PlayerState>),
    Restored(String, Result<AuthState>),
    Home(Ticket, bool, Fetched, Result<HomeFeed>),
    RelatedLoaded(Ticket, Fetched, Result<Vec<Shelf>>),
    LateShelves(Ticket, Fetched, Result<Vec<Shelf>>),
    SearchDue(Ticket),
    Found(Ticket, Fetched, Result<SearchResults>),
    Opened(Ticket, Fetched, Result<CollectionPage>),
    More(Ticket, Result<Page<Track>>),
    Fed(Ticket, Result<Page<Track>>),
    PlayNow(Ticket, Fetched, Result<CollectionPage>),
    LibraryLoaded(Ticket, usize, Result<LibraryPage>),
    Sidebar(Ticket, Result<LibraryPage>),
    Playlists(Ticket, Result<LibraryPage>),
    Liked(Ticket, MediaId, Result<bool>),
    LikesBatch(Ticket, Vec<MediaId>, Result<Vec<bool>>),
    LikeSaved(Ticket, MediaId, bool, Result<()>),
    Lyrics(Ticket, Result<Option<Lyrics>>),
    Film(Ticket, Result<Option<Moving>>),
    /// Картинка с этим номером не показалась.
    FilmFailed(u64),
    /// `false` — трек в этом плейлисте уже был.
    Added(Ticket, Collection, MediaId, Result<bool>),
    Removed(Ticket, Collection, MediaId, Result<()>),
    /// В каких плейлистах уже есть трек.
    PlaylistsWith(Ticket, MediaId, Result<Vec<MediaId>>),
    RadioLoaded(Ticket, Option<Track>, String, Result<Vec<Track>>),
    AutoplayLoaded(Ticket, Result<Vec<Track>>),
    LoginStarted(u64, Result<LoginStep>),
    LoginAnswer(u64, u64, Result<LoginProgress>),
    FilePicked(u64, Option<PathBuf>),
    LoggedOut(String, Result<()>),
    ToastExpired(u64),
    ConfirmExpired(u64),
    /// Состояние загрузок изменилось.
    Downloads,
    DownloadsTick,
    ListSized(Ticket, Collection, Result<Vec<Track>>),
    ListRefreshed(String, Collection, Result<Vec<Track>>),
    LyricsStored(Ticket, MediaId, Result<Option<Lyrics>>),
    FolderPicked(String, Option<PathBuf>),
    Relocated(bool),
    UpdateChecked(bool, std::result::Result<crate::updater::CheckOutcome, String>),
    UpdateProgress(u8),
    UpdateFinished(std::result::Result<crate::updater::InstallOutcome, String>),
}

/// Где нажали на ссылку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Строка страницы.
    Row(i32),
    /// Исполнитель в шапке альбома.
    Header,
    /// Строка очереди.
    Queue(i32),
    Player,
    Menu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkTo {
    Album,
    /// Который из исполнителей трека; `None` — первый, у кого есть страница.
    Artist(Option<usize>),
}

pub type Sink = Arc<dyn Fn(Msg) + Send + Sync>;

/// Поиск текста во внешнем провайдере (LRCLIB, SimpMusic, Karalyr, KuGou, NetEase).
pub type LyricsFinder =
    Arc<dyn Fn(Track, LyricsProvider) -> std::pin::Pin<Box<dyn Future<Output = Result<Option<Lyrics>>> + Send>> + Send + Sync>;

/// Окно выбора файла. `None` — на платформе его нет, путь вписывают руками.
pub type FilePicker = Arc<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = Option<PathBuf>> + Send>> + Send + Sync>;

#[derive(Default)]
enum UpdatePhase {
    #[default]
    Idle,
    Checking { manual: bool },
    UpToDate,
    Available(crate::updater::ReleaseInfo),
    Downloading { release: crate::updater::ReleaseInfo, progress: u8 },
    ReadyToRestart { version: String, path: PathBuf },
    AndroidPrompted(crate::updater::ReleaseInfo),
    AndroidPermissionNeeded(crate::updater::ReleaseInfo),
    Failed { message: String, release: Option<crate::updater::ReleaseInfo> },
}

#[derive(Default)]
struct UpdateState {
    phase: UpdatePhase,
    task: Option<AbortHandle>,
}

#[derive(Default)]
enum Load<T> {
    #[default]
    Idle,
    Loading,
    Ready(T),
    Failed(Error),
}

struct Slot<T> {
    seq: u64,
    load: Load<T>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self { seq: 0, load: Load::Idle }
    }
}

impl<T> Slot<T> {
    fn idle(&self) -> bool {
        matches!(self.load, Load::Idle)
    }

    /// Принять ответ, если он на последний запрос.
    fn accept(&mut self, seq: u64, result: Result<T>) -> bool {
        if self.seq != seq {
            return false;
        }
        self.load = match result {
            Ok(value) => Load::Ready(value),
            Err(error) => Load::Failed(error),
        };
        true
    }
}

/// Кэш индексов отсортированного и отфильтрованного списка, чтобы не пересортировывать на каждом обновлении UI.
struct ArrangedCache {
    len: usize,
    sort: Sort,
    query: String,
    listens_sum: u64,
    order: Vec<usize>,
    shown: Vec<usize>,
}

/// Полки в конце страницы, которые грузятся, когда до них долистали.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Late {
    #[default]
    Waiting,
    Loading(u64),
    Done,
}

struct CollectionState {
    card: Collection,
    page: Slot<CollectionPage>,
    /// Страница из памяти устарела, её перечитывают.
    refresh: Option<u64>,
    /// Начало списка из памяти: продолжение к нему могло уже не подойти.
    remembered: bool,
    more: Option<u64>,
    /// Продолжение так и не загрузилось.
    cut: bool,
    late: Late,
    /// Трек, со ссылки которого открыли альбом.
    focus: Option<MediaId>,
    /// Поиск внутри списка.
    query: String,
    sort: Sort,
    cache: Option<ArrangedCache>,
}

impl CollectionState {
    /// Обновить кэш порядка и фильтра только если изменились треки, сортировка или запрос.
    pub(crate) fn ensure_arranged(&mut self, listens: &listens::Listens) {
        let Load::Ready(page) = &self.page.load else {
            self.cache = None;
            return;
        };
        let len = page.tracks.len();
        let listens_sum = if self.sort.key == SortKey::Plays { listens.checksum() } else { 0 };
        if self
            .cache
            .as_ref()
            .is_some_and(|c| c.len == len && c.sort == self.sort && c.query == self.query && c.listens_sum == listens_sum)
        {
            return;
        }
        let order = if self.sort.key == SortKey::Plays {
            let my_plays: Vec<u32> = page.tracks.iter().map(|t| listens.count(&t.id)).collect();
            self.sort.order_with_plays(&page.tracks, &my_plays)
        } else {
            self.sort.order(&page.tracks)
        };
        let query = fold(&self.query);
        let shown: Vec<usize> = if query.is_empty() {
            (0..order.len()).collect()
        } else {
            (0..order.len()).filter(|&pos| matches(&page.tracks[order[pos]], &query)).collect()
        };
        self.cache = Some(ArrangedCache { len, sort: self.sort, query: self.query.clone(), listens_sum, order, shown });
    }

    /// Порядок всех треков и номера видимых в нём (для запуска воспроизведения).
    fn arranged(&mut self, listens: &listens::Listens) -> (Vec<Track>, Vec<usize>) {
        self.ensure_arranged(listens);
        let (Load::Ready(page), Some(cache)) = (&self.page.load, &self.cache) else { return Default::default() };
        let tracks: Vec<Track> = cache.order.iter().map(|&i| page.tracks[i].clone()).collect();
        (tracks, cache.shown.clone())
    }
}

/// Откуда брать остаток списка треков.
#[derive(Clone)]
pub(crate) enum Source {
    Collection(MediaId),
    Liked,
}

fn source_of(id: &MediaId) -> Source {
    if is_liked_playlist(id) { Source::Liked } else { Source::Collection(id.clone()) }
}

/// Остаток списка, который уже играет: догружается прямо в очередь, даже если страницу закрыли.
struct Feed {
    source: Source,
    seq: u64,
}

/// Сколько раз повторять запрос продолжения и сколько ждать между попытками, если сервис не сказал сам.
const MORE_TRIES: u32 = 8;
const MORE_WAIT: Duration = Duration::from_secs(2);

/// Текст с отмеченными проигрышами.
fn paced(mut lyrics: Lyrics) -> Lyrics {
    crate::lyrics::mark_pauses(&mut lyrics);
    lyrics
}

/// Приоритет качества текста: пословный (3) > построчный (2) > обычный (1) > нет текста (0).
fn lyrics_tier(lyrics: &Lyrics) -> u8 {
    if word_timed(lyrics) {
        3
    } else if timed(lyrics) {
        2
    } else if !lyrics.lines.is_empty() {
        1
    } else {
        0
    }
}

async fn query_lyrics_provider(
    service: Arc<dyn Service>,
    finder: Option<LyricsFinder>,
    provider: LyricsProvider,
    track: Track,
) -> Result<Option<Lyrics>> {
    match provider {
        LyricsProvider::Service => {
            if service.info().capabilities.lyrics {
                service.lyrics(&track).await
            } else {
                Ok(None)
            }
        }
        other => match finder {
            Some(find) => find(track, other).await,
            None => Ok(None),
        },
    }
}

fn spawn_lyrics_queries(
    service: Arc<dyn Service>,
    finder: Option<LyricsFinder>,
    providers: Vec<LyricsProvider>,
    track: Track,
) -> tokio::task::JoinSet<(usize, Result<Option<Lyrics>>)> {
    let mut set = tokio::task::JoinSet::new();
    for (idx, provider) in providers.into_iter().enumerate() {
        if provider == LyricsProvider::Service && !service.info().capabilities.lyrics {
            continue;
        }
        if provider != LyricsProvider::Service && finder.is_none() {
            continue;
        }
        let service = service.clone();
        let finder = finder.clone();
        let track = track.clone();
        set.spawn(async move { (idx, query_lyrics_provider(service, finder, provider, track).await) });
    }
    set
}

/// Опрашивает все включённые источники параллельно и возвращает лучший текст:
/// пословный > построчный > обычный > нет текста (при равенстве — выше в списке источников).
async fn find_lyrics(
    service: Arc<dyn Service>,
    finder: Option<LyricsFinder>,
    providers: Vec<LyricsProvider>,
    track: Track,
) -> Result<Option<Lyrics>> {
    let mut set = spawn_lyrics_queries(service, finder, providers, track);
    let mut best: Option<((u8, std::cmp::Reverse<usize>), Lyrics)> = None;
    let mut last_err: Option<Error> = None;
    let mut succeeded = false;

    while let Some(joined) = set.join_next().await {
        let Ok((idx, result)) = joined else { continue };
        match result {
            Ok(Some(lyrics)) => {
                succeeded = true;
                let tier = lyrics_tier(&lyrics);
                if tier > 0 {
                    let rank = (tier, std::cmp::Reverse(idx));
                    if best.as_ref().is_none_or(|(cur, _)| rank > *cur) {
                        best = Some((rank, lyrics));
                    }
                }
            }
            Ok(None) => succeeded = true,
            Err(err) => last_err = Some(err),
        }
    }

    if let Some((_, lyrics)) = best {
        return Ok(Some(lyrics));
    }
    if !succeeded
        && let Some(err) = last_err
    {
        return Err(err);
    }
    Ok(None)
}

/// Опрашивает все включённые источники параллельно, сразу отдавая в UI любой найденный текст
/// и подменяя его при появлении более качественного: пословный > построчный > обычный > нет текста.
/// При отмене задачи `JoinSet` дропается и немедленно останавливает все незавершённые запросы.
async fn stream_lyrics(
    service: Arc<dyn Service>,
    finder: Option<LyricsFinder>,
    providers: Vec<LyricsProvider>,
    track: Track,
    ticket: Ticket,
    sink: Sink,
) {
    let mut set = spawn_lyrics_queries(service, finder, providers, track);
    if set.is_empty() {
        sink(Msg::Lyrics(ticket, Ok(None)));
        return;
    }

    let mut best_rank: Option<(u8, std::cmp::Reverse<usize>)> = None;
    let mut last_err: Option<Error> = None;
    let mut succeeded = false;

    let mut accept = |idx: usize, result: Result<Option<Lyrics>>, pending: &mut Option<Lyrics>| match result {
        Ok(Some(lyrics)) => {
            succeeded = true;
            let tier = lyrics_tier(&lyrics);
            if tier > 0 {
                let rank = (tier, std::cmp::Reverse(idx));
                if best_rank.is_none_or(|cur| rank > cur) {
                    best_rank = Some(rank);
                    *pending = Some(lyrics);
                }
            }
        }
        Ok(None) => succeeded = true,
        Err(err) => last_err = Some(err),
    };

    while let Some(joined) = set.join_next().await {
        let mut pending: Option<Lyrics> = None;
        if let Ok((idx, result)) = joined {
            accept(idx, result, &mut pending);
        }
        // Добираем уже готовые ответы из того же тика, чтобы не мигать промежуточным вариантом.
        while let Some(joined) = set.try_join_next() {
            if let Ok((idx, result)) = joined {
                accept(idx, result, &mut pending);
            }
        }
        if let Some(better) = pending {
            sink(Msg::Lyrics(ticket.clone(), Ok(Some(better))));
        }
    }

    if best_rank.is_none() {
        let final_res = if !succeeded
            && let Some(err) = last_err
        {
            Err(err)
        } else {
            Ok(None)
        };
        sink(Msg::Lyrics(ticket, final_res));
    }
}

/// Обновляет уже показанную копию. Ответ беднее неё (или пустой, или ошибку) не берём:
/// так бывает, когда лучший источник сейчас недоступен.
async fn refresh_lyrics(
    service: Arc<dyn Service>,
    finder: Option<LyricsFinder>,
    providers: Vec<LyricsProvider>,
    track: Track,
    at_least: u8,
    ticket: Ticket,
    sink: Sink,
) {
    if let Ok(Some(lyrics)) = find_lyrics(service, finder, providers, track).await
        && lyrics_tier(&lyrics) >= at_least
    {
        sink(Msg::Lyrics(ticket, Ok(Some(lyrics))));
    }
}

/// Следующая порция треков. Обрыв сети и просьбу подождать переживаем сами.
async fn more_tracks(service: Arc<dyn Service>, source: Source, next: String) -> Result<Page<Track>> {
    let mut attempt = 1;
    loop {
        let result = match &source {
            Source::Collection(id) => service.open_more(id, &next).await,
            Source::Liked => match service.library(LibrarySection::Tracks, Some(&next)).await {
                Ok(LibraryPage::Tracks(page)) => Ok(page),
                Ok(_) => Err(Error::ServiceChanged("вместо треков пришло другое".into())),
                Err(error) => Err(error),
            },
        };
        let wait = match &result {
            Err(Error::RateLimited { retry_after_secs }) => {
                // Небольшой запас, чтобы не проснуться раньше локального таймера лимита.
                retry_after_secs.map_or(MORE_WAIT, |s| Duration::from_secs(s) + Duration::from_millis(300))
            }
            Err(Error::Offline) => MORE_WAIT,
            _ => return result,
        };
        if attempt == MORE_TRIES || wait > Duration::from_secs(120) {
            return result;
        }
        attempt += 1;
        tokio::time::sleep(wait).await;
    }
}

struct RelatedState {
    seed: Track,
    shelves: Slot<Vec<Shelf>>,
    late: Late,
    refresh: Option<u64>,
}

struct Entry {
    screen: Screen,
    scroll: f32,
    /// Открыт из плеера: «назад» вернёт в него.
    from_player: bool,
    collection: Option<Box<CollectionState>>,
    related: Option<Box<RelatedState>>,
    shelf: Option<Box<Shelf>>,
    /// Если открыли «Показать все» популярных треков артиста — читаем их живьём со страницы артиста на стеке.
    artist_tracks_of: Option<MediaId>,
}

impl Entry {
    fn new(screen: Screen) -> Self {
        Self { screen, scroll: 0.0, from_player: false, collection: None, related: None, shelf: None, artist_tracks_of: None }
    }
}

#[derive(Default)]
struct HomeState {
    shelves: Vec<Shelf>,
    next: Option<String>,
    /// Когда её прислал сервис.
    at: Option<SystemTime>,
}

enum Auth {
    Pending,
    In { account: String, premium: Option<bool> },
    Out,
    Failed(Error),
}

impl From<AuthState> for Auth {
    fn from(state: AuthState) -> Self {
        match state {
            AuthState::SignedIn { account, premium } => Auth::In { account, premium },
            AuthState::SignedOut => Auth::Out,
        }
    }
}

#[derive(Default)]
struct SearchState {
    query: String,
    filter: i32,
    found: Slot<SearchResults>,
    /// Что интерфейс должен вписать в поле.
    set_query: u32,
}

#[derive(Default)]
struct LibraryState {
    items: Vec<Collection>,
    tracks: Vec<Track>,
    next: Option<String>,
}

struct Like {
    shown: bool,
    confirmed: bool,
    sending: bool,
    touched: bool,
}

enum MenuTarget {
    Track(Track),
    Card { key: i32, card: Collection },
}

struct MenuState {
    target: MenuTarget,
    x: f32,
    y: f32,
    picking: bool,
    saving: bool,
    playlist_query: String,
    playlists: Slot<Vec<Collection>>,
    /// Свой плейлист, из которого открыли меню: трек можно оттуда убрать.
    within: Option<Collection>,
    /// Плейлисты, в которых трек уже есть.
    inside: HashSet<MediaId>,
    /// Порядок недавних плейлистов на момент открытия меню, чтобы список не прыгал при добавлении.
    recent: Vec<String>,
}

impl MenuState {
    fn track(&self) -> Option<&Track> {
        match &self.target {
            MenuTarget::Track(t) => Some(t),
            MenuTarget::Card { .. } => None,
        }
    }
}

enum UndoBlock {
    Track(MediaId),
    Artist(MediaId),
}

struct Toast {
    seq: u64,
    text: String,
    error: Option<Error>,
    undo: Option<UndoBlock>,
}

/// Коллекции, на которые ссылаются карточки, по номерам.
#[derive(Default)]
struct Cards {
    keys: HashMap<MediaId, i32>,
    list: Vec<Collection>,
}

impl Cards {
    fn key(&mut self, collection: &Collection) -> i32 {
        if let Some(&key) = self.keys.get(&collection.id) {
            self.list[key as usize] = collection.clone();
            return key;
        }
        let key = self.list.len() as i32;
        self.list.push(collection.clone());
        self.keys.insert(collection.id.clone(), key);
        key
    }

    /// То же, но уже известную карточку не заменяет: для тех, о ком знаем меньше неё.
    fn key_or_keep(&mut self, collection: &Collection) -> i32 {
        match self.keys.get(&collection.id) {
            Some(&key) => key,
            None => self.key(collection),
        }
    }

    /// Номер карточки или -1.
    fn find(&self, id: Option<&MediaId>) -> i32 {
        id.and_then(|id| self.keys.get(id)).copied().unwrap_or(-1)
    }

    fn get(&self, key: i32) -> Option<&Collection> {
        self.list.get(usize::try_from(key).ok()?)
    }
}

pub struct Controller {
    session: SessionHandle,
    runtime: Handle,
    sink: Sink,
    covers: Arc<Mutex<Registry>>,
    data: Option<PathBuf>,
    picker: Option<FilePicker>,
    finder: Option<LyricsFinder>,
    pub prefs: Prefs,
    pub catalog: Catalog,
    /// Какие слова какими эффектами отмечать.
    pub matcher: Arc<Matcher>,
    has_tray: bool,
    close_prompt: bool,
    player: PlayerState,
    auth: HashMap<&'static str, Auth>,
    active: Option<String>,
    /// К какому сервису уже попросили перейти сами.
    asked: Option<String>,
    seq: u64,

    stack: Vec<Entry>,
    player_open: bool,
    lyrics_expanded: bool,
    size: (f32, f32),
    scroll_request: i32,
    turn: (u32, Turn),
    swap: (u32, bool),
    /// Последняя слышимая громкость: к ней возвращает значок динамика.
    loudness: f32,
    search_focus: i32,
    find_focus: i32,

    home: Slot<HomeState>,
    home_chips: Vec<HomeChip>,
    home_chip: Option<String>,
    home_more: Option<u64>,
    home_refresh: Option<u64>,
    pages: Pages,
    search: SearchState,
    /// Идущий поиск: новый запрос его отменяет.
    search_task: Option<AbortHandle>,
    library: [Slot<LibraryState>; 4],
    library_more: Option<u64>,
    library_tab: usize,
    /// Выбранный период статистики; живёт до выхода из приложения.
    stats_period: listens::Period,
    library_query: [String; 4],
    library_sort: [CollectionSort; 3],
    library_tracks_sort: Sort,
    sidebar: Slot<Vec<Collection>>,
    likes: HashMap<MediaId, Like>,
    lyrics_of: Option<MediaId>,
    lyrics: Slot<Option<Lyrics>>,
    /// Идущий опрос провайдеров текста: переключение трека отменяет его сразу.
    lyrics_task: Option<AbortHandle>,
    film: film::Film,
    menu: Option<MenuState>,
    sort_menu: Option<(f32, f32)>,
    columns_menu: Option<(f32, f32)>,
    toast: Option<Toast>,
    login: Option<login::Flow>,
    cards: Cards,
    /// Треки показанного списка: по ним играют и открывают меню.
    visible: Vec<Track>,
    context: Option<(String, HashSet<MediaId>)>,
    feed: Option<Feed>,
    confirm: Option<(String, u64)>,
    notice: u64,
    /// Переход в сервис не удался, а играть больше не из чего.
    failed_switch: Option<(String, Error)>,
    /// Номер последнего «играть коллекцию».
    play_request: u64,
    /// Коллекция, которую включили, но она ещё не заиграла.
    starting: Option<MediaId>,
    /// Последние 50 прослушанных треков (чтобы автопродолжение не повторялось).
    recent_played: VecDeque<MediaId>,
    /// Активный запрос автопродолжения и трек, для которого его уже просили.
    autoplay_req: Option<u64>,
    autoplay_seed: Option<MediaId>,
    folder_picker: Option<FilePicker>,
    loads: downloads::Loads,
    pub(crate) listens: listens::Listens,
    meter: listens::Meter,
    /// Части страницы загрузок: с какого трека начинаются и как называются.
    sections: Vec<(usize, String)>,
    update: UpdateState,
}

impl Controller {
    pub fn new(
        session: SessionHandle,
        runtime: Handle,
        sink: Sink,
        covers: Arc<Mutex<Registry>>,
        data: Option<PathBuf>,
        picker: Option<FilePicker>,
        finder: Option<LyricsFinder>,
    ) -> Self {
        let player = session.state().borrow().clone();
        let auth = session.services().map(|s| (s.info().id, Auth::Pending)).collect();
        let mut prefs = data.as_deref().map(Prefs::load).unwrap_or_default();
        let catalog = Catalog::new(prefs.language.resolve());
        prefs.rename_liked(&catalog.get("library-liked-title"), &catalog.get("library-liked-subtitle"));
        let pages = data.as_deref().map(|d| Pages::saved_in(d.join("cache/pages"))).unwrap_or_default();
        let listens = data.as_deref().map(listens::Listens::load).unwrap_or_default();
        // Свои эффекты кладут файлами в папку effects рядом с настройками.
        let (matcher, errors) = Matcher::load(data.as_deref().map(|d| d.join("effects")).as_deref());
        for error in errors {
            tracing::warn!("эффект не загружен: {error}");
        }
        Self {
            session,
            runtime,
            sink,
            covers,
            data,
            picker,
            finder,
            prefs,
            catalog,
            matcher: Arc::new(matcher),
            has_tray: false,
            close_prompt: false,
            player,
            auth,
            active: None,
            asked: None,
            seq: 0,
            stack: vec![Entry::new(Screen::Home)],
            player_open: false,
            lyrics_expanded: false,
            size: (1280.0, 800.0),
            scroll_request: 0,
            turn: (0, Turn::None),
            swap: (0, false),
            loudness: 0.5,
            search_focus: 0,
            find_focus: 0,
            home: Slot::default(),
            home_chips: Vec::new(),
            home_chip: None,
            home_more: None,
            home_refresh: None,
            pages,
            search: SearchState::default(),
            search_task: None,
            library: Default::default(),
            library_more: None,
            library_tab: 0,
            stats_period: listens::Period::default(),
            library_query: Default::default(),
            library_sort: Default::default(),
            library_tracks_sort: Sort::default(),
            sidebar: Slot::default(),
            likes: HashMap::new(),
            lyrics_of: None,
            lyrics: Slot::default(),
            lyrics_task: None,
            film: film::Film::default(),
            menu: None,
            sort_menu: None,
            columns_menu: None,
            toast: None,
            login: None,
            cards: Cards::default(),
            visible: Vec::new(),
            context: None,
            feed: None,
            confirm: None,
            notice: 0,
            failed_switch: None,
            play_request: 0,
            starting: None,
            recent_played: VecDeque::new(),
            autoplay_req: None,
            autoplay_seed: None,
            folder_picker: None,
            loads: downloads::Loads::default(),
            listens,
            meter: listens::Meter::default(),
            sections: Vec::new(),
            update: UpdateState::default(),
        }
    }

    pub fn set_folder_picker(&mut self, picker: Option<FilePicker>) {
        self.folder_picker = picker;
    }

    pub fn session(&self) -> SessionHandle {
        self.session.clone()
    }

    pub fn set_tray_available(&mut self, available: bool) {
        self.has_tray = available;
    }

    #[cfg(target_os = "linux")]
    pub fn tray_snapshot(&self, window_visible: bool) -> crate::tray::TraySnapshot {
        let p = &self.player;
        let caps = self.capabilities();
        let current = p.current.as_ref();
        let liked = current.and_then(|i| self.likes.get(&i.track.id)).is_some_and(|l| l.shown);
        let upcoming = p
            .upcoming
            .iter()
            .take(5)
            .map(|i| crate::tray::TrayUpcoming {
                uid: i.uid,
                title: i.track.title.clone(),
                artist: i.track.artist_line(),
                recommended: i.auto,
            })
            .collect();
        crate::tray::TraySnapshot {
            locale: self.catalog.locale(),
            window_visible,
            playing: p.playing,
            track_title: current.map(|i| i.track.title.clone()).unwrap_or_default(),
            track_artist: current.map(|i| i.track.artist_line()).unwrap_or_default(),
            recommended: current.is_some_and(|i| i.auto),
            liked,
            can_like: caps.likes,
            shuffle: p.shuffle,
            repeat: p.repeat,
            autoplay: self.prefs.autoplay,
            can_radio: caps.radio,
            volume_pct: (p.volume.clamp(0.0, 1.0) * 100.0).round() as u8,
            upcoming,
        }
    }

    pub fn has_tray(&self) -> bool {
        self.has_tray
    }

    /// Обновить позицию прокрутки без пересборки модели интерфейса.
    pub fn set_scroll(&mut self, y: f32) {
        self.top_mut().scroll = y.max(0.0);
    }

    /// Поднять входы и начать следить за сессией.
    pub fn start(&mut self) {
        let mut state = self.session.state();
        let sink = self.sink.clone();
        self.runtime.spawn(async move {
            loop {
                let next = state.borrow_and_update().clone();
                let closed = next.closed;
                sink(Msg::State(Box::new(next)));
                if closed || state.changed().await.is_err() {
                    break;
                }
            }
        });
        self.send_transitions();
        let ids: Vec<&'static str> = self.auth.keys().copied().collect();
        for id in ids {
            self.restore(id);
        }
        self.start_downloads();
        self.maybe_auto_check_update();
    }

    fn restore(&mut self, id: &str) {
        let Some(service) = self.session.service(id) else {
            return;
        };
        let id = service.info().id;
        self.auth.insert(id, Auth::Pending);
        self.spawn(async move { Msg::Restored(id.to_owned(), service.restore().await) });
    }

    fn spawn(&self, task: impl Future<Output = Msg> + Send + 'static) -> AbortHandle {
        let sink = self.sink.clone();
        self.runtime.spawn(async move { sink(task.await) }).abort_handle()
    }

    fn after(&self, delay: Duration, msg: Msg) {
        self.spawn(async move {
            tokio::time::sleep(delay).await;
            msg
        });
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// Активный сервис, в котором есть вход.
    fn service(&self) -> Option<Arc<dyn Service>> {
        let id = self.active.as_deref()?;
        matches!(self.auth.get(id), Some(Auth::In { .. })).then(|| self.session.service(id)).flatten()
    }

    fn send_transitions(&self) {
        self.session.send(Command::SetTransitions(Transitions { smooth: self.prefs.smooth, crossfade_ms: self.prefs.crossfade * 1000 }));
    }

    fn capabilities(&self) -> Capabilities {
        self.service().map(|s| s.info().capabilities).unwrap_or_default()
    }

    /// Запрос к активному сервису с номером, по которому отсеются опоздавшие ответы.
    fn request<F, Fut>(&mut self, task: F) -> Option<u64>
    where
        F: FnOnce(Arc<dyn Service>, Ticket) -> Fut,
        Fut: Future<Output = Msg> + Send + 'static,
    {
        self.launch(task).map(|(seq, _)| seq)
    }

    /// То же, но запрос можно бросить на полпути.
    fn launch<F, Fut>(&mut self, task: F) -> Option<(u64, AbortHandle)>
    where
        F: FnOnce(Arc<dyn Service>, Ticket) -> Fut,
        Fut: Future<Output = Msg> + Send + 'static,
    {
        let service = self.service()?;
        let seq = self.next_seq();
        let ticket = Ticket { service: service.info().id.to_owned(), seq };
        Some((seq, self.spawn(task(service, ticket))))
    }

    fn current_ticket(&self, ticket: &Ticket) -> bool {
        self.active.as_deref() == Some(ticket.service.as_str())
    }

    fn top(&self) -> &Entry {
        self.stack.last().expect("стек экранов не пуст")
    }

    fn top_mut(&mut self) -> &mut Entry {
        self.stack.last_mut().expect("стек экранов не пуст")
    }

    /// Раздел библиотеки. `None` — открыта вкладка загрузок.
    fn section(&self) -> Option<LibrarySection> {
        SECTIONS.get(self.library_tab).copied()
    }

    /// Страница сменилась действием человека: интерфейс проиграет переход.
    fn turn(&mut self, turn: Turn) {
        self.turn = (self.turn.0.wrapping_add(1), turn);
    }

    fn show_from_top(&mut self) {
        self.scroll_request += 1;
    }

    /// Обработать сообщение. Возвращает `false`, если изменилась только позиция воспроизведения
    /// и полная пересборка модели интерфейса не нужна.
    pub fn handle(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Ui(Action::Scrolled(y)) => {
                self.set_scroll(y);
                return false;
            }
            Msg::State(state) => {
                let changed = self.on_state(*state);
                self.load_film();
                return changed;
            }
            Msg::Film(t, result) => {
                if self.current_ticket(&t) {
                    self.on_film(t.seq, result);
                }
            }
            Msg::FilmFailed(seq) => self.film_failed(seq),
            Msg::Ui(action) => self.act(action),
            Msg::Restored(id, result) => self.on_restored(&id, result),
            Msg::Home(t, more, from, result) => self.on_home(t, more, from, result),
            Msg::RelatedLoaded(t, from, result) => self.on_related(t, from, result),
            Msg::LateShelves(t, from, result) => self.on_late(t, from, result),
            Msg::SearchDue(t) => {
                if self.current_ticket(&t) && self.search.found.seq == t.seq {
                    self.run_search();
                }
            }
            Msg::Found(t, from, result) => {
                if let Ok(found) = &result {
                    self.keep_page(&from, || Body::Search(found.clone()));
                }
                if self.current_ticket(&t) {
                    let tracks = result.as_ref().ok().map(|r| r.tracks.clone());
                    self.search.found.accept(t.seq, result);
                    if let Some(tracks) = tracks {
                        self.check_likes(&tracks, false);
                    }
                }
            }
            Msg::Opened(t, from, result) => self.on_opened(t, from, result),
            Msg::More(t, result) => self.on_more(t, result),
            Msg::Fed(t, result) => self.on_fed(t, result),
            Msg::PlayNow(t, from, result) => {
                if let Ok(page) = &result {
                    self.keep_page(&from, || Body::Collection(page.clone()));
                }
                if self.current_ticket(&t) && self.play_request == t.seq {
                    match result {
                        Ok(page) => self.play_page(page),
                        Err(error) => {
                            self.starting = None;
                            self.toast_error(error);
                        }
                    }
                }
            }
            Msg::LibraryLoaded(t, tab, result) => self.on_library(t, tab, result),
            Msg::Sidebar(t, result) => {
                if self.current_ticket(&t) {
                    self.sidebar.accept(t.seq, result.map(collections));
                }
            }
            Msg::Playlists(t, result) => {
                if self.current_ticket(&t)
                    && let Some(menu) = &mut self.menu
                {
                    menu.playlists.accept(t.seq, result.map(collections));
                    if let Load::Failed(error) = &menu.playlists.load {
                        let error = error.clone();
                        self.menu = None;
                        self.toast_error(error);
                    }
                }
            }
            Msg::Liked(t, id, result) => {
                if self.current_ticket(&t)
                    && let Some(like) = self.likes.get_mut(&id)
                    && !like.touched
                    && let Ok(liked) = result
                {
                    like.shown = liked;
                    like.confirmed = liked;
                }
            }
            Msg::LikesBatch(t, ids, result) => {
                if self.current_ticket(&t)
                    && let Ok(flags) = result
                {
                    for (id, liked) in ids.into_iter().zip(flags) {
                        if let Some(like) = self.likes.get_mut(&id)
                            && !like.touched
                        {
                            like.shown = liked;
                            like.confirmed = liked;
                        }
                    }
                }
            }
            Msg::LikeSaved(t, id, wanted, result) => self.on_like_saved(t, id, wanted, result),
            Msg::Lyrics(t, result) => {
                if self.current_ticket(&t) && self.lyrics.accept(t.seq, result.map(|found| found.map(paced))) {
                    self.keep_lyrics();
                }
            }
            Msg::Added(t, playlist, track_id, result) => {
                if matches!(result, Ok(true)) {
                    self.pages.forget_collection(&playlist.id);
                }
                if self.current_ticket(&t) {
                    match result {
                        Ok(added) => {
                            if let Some(menu) = &mut self.menu
                                && menu.track().is_some_and(|shown| shown.id == track_id)
                            {
                                menu.inside.insert(playlist.id.clone());
                            }
                            if added {
                                self.reread_playlist(&playlist);
                            }
                            let key = if added { "toast-added-playlist" } else { "toast-already-in-playlist" };
                            let text = self.catalog.fmt(key, &[("title", &playlist.title)]);
                            self.toast(&text);
                        }
                        Err(error) => {
                            if let Some(menu) = &mut self.menu
                                && menu.track().is_some_and(|shown| shown.id == track_id)
                            {
                                menu.inside.remove(&playlist.id);
                            }
                            self.toast_error(error);
                        }
                    }
                }
            }
            Msg::Removed(t, playlist, track, result) => {
                if result.is_ok() {
                    self.pages.forget_collection(&playlist.id);
                }
                if self.current_ticket(&t) {
                    match result {
                        Ok(()) => {
                            if let Some(menu) = &mut self.menu
                                && menu.track().is_some_and(|shown| shown.id == track)
                            {
                                menu.inside.remove(&playlist.id);
                            }
                            self.drop_from_playlist(&playlist, &track);
                            let text = self.catalog.fmt("toast-removed-playlist", &[("title", &playlist.title)]);
                            self.toast(&text);
                        }
                        Err(error) => {
                            if let Some(menu) = &mut self.menu
                                && menu.track().is_some_and(|shown| shown.id == track)
                            {
                                menu.inside.insert(playlist.id.clone());
                            }
                            self.toast_error(error);
                        }
                    }
                }
            }
            Msg::PlaylistsWith(t, track, result) => {
                // Без отметок окно и так работает, об ошибке не сообщаем.
                if self.current_ticket(&t)
                    && let Some(menu) = &mut self.menu
                    && menu.track().is_some_and(|shown| shown.id == track)
                {
                    menu.inside.extend(result.unwrap_or_default());
                }
            }
            Msg::RadioLoaded(t, seed, name, result) => {
                if self.current_ticket(&t) {
                    match result {
                        Ok(candidates) => {
                            let recent: Vec<MediaId> = self.recent_played.iter().cloned().collect();
                            let mut tracks = Vec::new();
                            if let Some(seed) = seed {
                                tracks.push(seed);
                            }
                            let before = tracks.len();
                            tracks.extend(filter_autoplay(candidates, &self.prefs.blocklist, &recent));
                            if tracks.len() == before {
                                let msg = self.catalog.get("toast-radio-empty");
                                self.toast(&msg);
                            } else {
                                let title = format!("{}: {}", self.catalog.get("queue-radio-title"), name);
                                self.play_radio(title, tracks, before);
                                let msg = self.catalog.get("toast-radio-started");
                                self.toast(&msg);
                            }
                        }
                        Err(error) => self.toast_error(error),
                    }
                }
            }
            Msg::AutoplayLoaded(t, result) => {
                if self.current_ticket(&t) && self.autoplay_req == Some(t.seq) {
                    self.autoplay_req = None;
                    if let Ok(candidates) = result {
                        let mut recent: Vec<MediaId> = self.recent_played.iter().cloned().collect();
                        for item in self.player.upcoming.iter() {
                            recent.push(item.track.id.clone());
                        }
                        let filtered = filter_autoplay(candidates, &self.prefs.blocklist, &recent);
                        if !filtered.is_empty() {
                            self.session.send(Command::ExtendAuto(filtered));
                        }
                    }
                }
            }
            Msg::LoginStarted(flow, result) => self.on_login_started(flow, result),
            Msg::LoginAnswer(flow, attempt, result) => self.on_login_answer(flow, attempt, result),
            Msg::FilePicked(flow, path) => self.on_file(flow, path),
            Msg::LoggedOut(id, result) => self.on_logged_out(&id, result),
            Msg::ToastExpired(seq) => {
                if self.toast.as_ref().is_some_and(|t| t.seq == seq) {
                    self.toast = None;
                }
            }
            Msg::ConfirmExpired(seq) => {
                if self.confirm.as_ref().is_some_and(|c| c.1 == seq) {
                    self.confirm = None;
                }
            }
            Msg::Downloads => return self.refresh_downloads(),
            Msg::DownloadsTick => {
                self.on_downloads_tick();
                return false;
            }
            Msg::ListSized(t, card, result) => self.on_list_sized(t, card, result),
            Msg::ListRefreshed(id, card, result) => self.on_list_refreshed(&id, &card, result),
            Msg::LyricsStored(t, id, result) => {
                self.on_lyrics_stored(t, id, result);
                return false;
            }
            Msg::FolderPicked(id, folder) => self.on_folder(&id, folder),
            Msg::Relocated(ok) => self.on_relocated(ok),
            Msg::UpdateChecked(manual, result) => self.on_update_checked(manual, result),
            Msg::UpdateProgress(pct) => {
                if let UpdatePhase::Downloading { progress, .. } = &mut self.update.phase {
                    *progress = pct;
                }
            }
            Msg::UpdateFinished(result) => self.on_update_finished(result),
        }
        self.load_film();
        true
    }

    /// Возвращает `false`, если обновилась только позиция трека и полная пересборка модели не нужна.
    fn on_state(&mut self, state: PlayerState) -> bool {
        let counted = self.count_listening(&state);
        if state.volume >= QUIETEST {
            self.loudness = state.volume;
        }
        let same_shape = state.service == self.player.service
            && state.switching == self.player.switching
            && state.playing == self.player.playing
            && state.buffering == self.player.buffering
            && state.shuffle == self.player.shuffle
            && state.repeat == self.player.repeat
            && (state.volume - self.player.volume).abs() < 0.001
            && state.duration_ms == self.player.duration_ms
            && state.closed == self.player.closed
            && state.notice.as_ref().map(|n| n.seq) == self.player.notice.as_ref().map(|n| n.seq)
            && state.current.as_ref().map(|i| i.uid) == self.player.current.as_ref().map(|i| i.uid)
            && (Arc::ptr_eq(&state.upcoming, &self.player.upcoming)
                || (state.upcoming.len() == self.player.upcoming.len()
                    && state.upcoming.iter().zip(self.player.upcoming.iter()).all(|(a, b)| a.uid == b.uid)));
        // Настройки показывают живое состояние плеера, а статистика меняется с каждым засчитанным треком.
        let stale = match self.top().screen {
            Screen::Settings => true,
            Screen::Stats => counted,
            _ => false,
        };
        if same_shape && !stale {
            self.player = state;
            self.remember_last();
            return false;
        }
        if state.service != self.player.service {
            self.asked = None;
            self.failed_switch = None;
        }
        let notice = state.notice.clone().filter(|n| n.seq > self.notice);
        if let (Some(old), Some(new)) = (&self.player.current, &state.current)
            && old.uid != new.uid
        {
            // Назад — это когда прежний трек снова первый на очереди, а новый не был следующим.
            let was_next = self.player.upcoming.first().is_some_and(|i| i.uid == new.uid);
            let back = !was_next && state.upcoming.first().is_some_and(|i| i.uid == old.uid);
            self.swap = (self.swap.0.wrapping_add(1), back);
        }
        self.player = state;
        if self.starting.is_some() && self.playing_from() == self.starting.as_ref() {
            self.starting = None;
        }
        if let Some(notice) = notice {
            self.starting = None;
            self.notice = notice.seq;
            // Сами повторять не будем, иначе зациклимся на сломанном движке.
            if self.player.switching.is_none()
                && let Some(id) = self.asked.take()
                && self.player.service.as_ref() != Some(&id)
            {
                self.failed_switch = Some((id, notice.error.clone()));
            }
            self.toast_error(notice.error);
        }
        self.remember_last();
        self.sync_active();
        self.settle();
        self.track_changed();
        self.maybe_autoplay();
        true
    }

    fn on_restored(&mut self, id: &str, result: Result<AuthState>) {
        let Some(service) = self.session.service(id) else {
            return;
        };
        let auth = match result {
            Ok(state) => state.into(),
            Err(Error::AuthRequired) => Auth::Out,
            Err(error) => Auth::Failed(error),
        };
        self.auth.insert(service.info().id, auth);
        self.sync_active();
        self.settle();
        self.ensure_loaded();
        self.track_changed();
        self.refresh_lists();
    }

    fn sync_active(&mut self) {
        self.sync_ready();
        let target = self.player.service.clone().filter(|id| matches!(self.auth.get(id.as_str()), Some(Auth::In { .. } | Auth::Failed(_))));
        if target != self.active {
            self.active = target;
            self.reset_data();
            self.reset_downloads();
            self.refresh_lists();
            self.ensure_loaded();
        }
    }

    /// Если играть не из чего, а вход где-то есть, перейти туда.
    fn settle(&mut self) {
        if self.active.is_some()
            || self.failed_switch.is_some()
            || self.player.switching.is_some()
            || self.auth.values().any(|a| matches!(a, Auth::Pending))
        {
            return;
        }
        let Some(id) = self.signed_in().first().copied() else {
            return;
        };
        if self.asked.as_deref() != Some(id) {
            self.asked = Some(id.to_owned());
            self.session.send(Command::Switch(id.to_owned()));
        }
    }

    /// Сервисы со входом, в порядке подключения.
    fn signed_in(&self) -> Vec<&'static str> {
        self.session.services().map(|s| s.info().id).filter(|id| matches!(self.auth.get(id), Some(Auth::In { .. }))).collect()
    }

    /// Имя страницы в памяти. Без входа ничего не помним.
    fn page_key(&self, what: What) -> Option<Key> {
        let service = self.active.clone()?;
        let Some(Auth::In { account, .. }) = self.auth.get(service.as_str()) else { return None };
        Some(Key { account: account.clone(), service, what })
    }

    /// Запомнить ответ, если этот аккаунт ещё подключён. Возвращает время ответа.
    fn keep_page(&mut self, from: &Fetched, body: impl FnOnce() -> Body) -> SystemTime {
        let now = SystemTime::now();
        if let Some(key) = from.key.clone()
            && matches!(self.auth.get(key.service.as_str()), Some(Auth::In { account, .. }) if *account == key.account)
        {
            self.pages.put(key, body(), now, from.partial);
        }
        now
    }

    fn reset_data(&mut self) {
        self.stop_search();
        self.home = Slot::default();
        self.home_chips.clear();
        self.home_chip = None;
        self.home_more = None;
        self.home_refresh = None;
        self.search = SearchState { set_query: self.search.set_query + 1, ..SearchState::default() };
        self.library = Default::default();
        self.library_more = None;
        self.library_query = Default::default();
        self.library_sort = Default::default();
        self.library_tracks_sort = Sort::default();
        self.sidebar = Slot::default();
        self.likes.clear();
        self.stop_lyrics();
        self.lyrics_of = None;
        self.lyrics = Slot::default();
        self.menu = None;
        self.sort_menu = None;
        self.columns_menu = None;
        self.visible.clear();
        self.visible.shrink_to_fit();
        self.sections.clear();
        self.cards = Cards::default();
        self.context = None;
        self.feed = None;
        self.play_request = 0;
        self.starting = None;
        self.recent_played.clear();
        self.autoplay_req = None;
        self.autoplay_seed = None;
        // Смену из настроек делают, оставаясь в настройках.
        let screen = if self.top().screen == Screen::Settings { Screen::Settings } else { Screen::Home };
        self.stack = vec![Entry::new(screen)];
        self.player_open = false;
        self.lyrics_expanded = false;
        self.show_from_top();
    }

    fn ensure_loaded(&mut self) {
        if self.service().is_none() {
            return;
        }
        if self.capabilities().library && self.sidebar.idle() {
            self.sidebar.load = Load::Loading;
            self.sidebar.seq =
                self.request(|s, t| async move { Msg::Sidebar(t, s.library(LibrarySection::Playlists, None).await) }).unwrap_or_default();
        }
        match self.top().screen {
            Screen::Home | Screen::Search if self.home.idle() => self.load_home(),
            Screen::Library if self.library.get(self.library_tab).is_some_and(Slot::idle) => self.load_library(),
            _ => {}
        }
    }

    /// Показать главную: из памяти сразу, иначе запросить.
    fn load_home(&mut self) {
        self.home_more = None;
        self.home_refresh = None;
        // Ответ на прежний фильтр больше не ждём.
        self.home.seq = self.next_seq();
        let key = self.page_key(What::Home(self.home_chip.clone()));
        match key.and_then(|k| self.pages.home(&k)) {
            Some(hit) => {
                self.show_home(hit.page, hit.at);
                if hit.stale {
                    self.home_refresh = self.request_home(true);
                }
            }
            None => self.fetch_home(),
        }
    }

    fn fetch_home(&mut self) {
        self.home.load = Load::Loading;
        self.home_more = None;
        self.home_refresh = None;
        self.home.seq = self.request_home(false).unwrap_or_default();
    }

    fn request_home(&mut self, quiet: bool) -> Option<u64> {
        let chip = self.home_chip.clone();
        let key = self.page_key(What::Home(chip.clone()));
        self.request(|s, t| async move {
            let (from, result) = fetched(&s, key, when_free(quiet, s.home_feed(chip.as_deref(), None))).await;
            Msg::Home(t, false, from, result)
        })
    }

    /// На главную вернулись: взять то, что пришло, пока её листали, а старое перечитать.
    fn refresh_home(&mut self) {
        let Load::Ready(state) = &self.home.load else { return };
        let shown = state.at;
        if self.home_refresh.is_some() || self.home_more.is_some() {
            return;
        }
        let key = self.page_key(What::Home(self.home_chip.clone()));
        let hit = key.and_then(|k| self.pages.home(&k));
        let stale = hit.as_ref().is_none_or(|h| h.stale);
        if let Some(hit) = hit
            && Some(hit.at) != shown
            && self.top().scroll == 0.0
        {
            self.show_home(hit.page, hit.at);
        }
        if stale {
            self.home_refresh = self.request_home(true);
        }
    }

    fn show_home(&mut self, feed: HomeFeed, at: SystemTime) {
        if self.home_chip.is_none() && !feed.chips.is_empty() {
            self.home_chips = feed.chips;
        }
        let tracks: Vec<Track> = feed.shelves.iter().flat_map(|s| s.tracks.iter().cloned()).collect();
        self.home.load = Load::Ready(HomeState { shelves: feed.shelves, next: feed.next, at: Some(at) });
        self.check_likes(&tracks, false);
    }

    fn on_home(&mut self, t: Ticket, more: bool, from: Fetched, result: Result<HomeFeed>) {
        let at = match &result {
            Ok(feed) if !more => self.keep_page(&from, || Body::Home(feed.clone())),
            _ => SystemTime::now(),
        };
        if !self.current_ticket(&t) {
            return;
        }
        if self.home_refresh == Some(t.seq) {
            self.home_refresh = None;
            self.on_home_refreshed(result, at);
            return;
        }
        let new_tracks: Vec<Track> = result
            .as_ref()
            .ok()
            .map(|f| f.shelves.iter().flat_map(|s| s.tracks.iter().cloned()).collect())
            .unwrap_or_default();
        if more {
            if self.home_more != Some(t.seq) {
                return;
            }
            self.home_more = None;
            if let Load::Ready(state) = &mut self.home.load {
                match result {
                    Ok(feed) => {
                        state.shelves.extend(feed.shelves);
                        state.next = feed.next;
                        let chips = if self.home_chip.is_none() { self.home_chips.clone() } else { Vec::new() };
                        let whole = HomeFeed { chips, shelves: state.shelves.clone(), next: state.next.clone() };
                        let at = state.at;
                        // Нижние полки пришли не все: в следующий раз догрузим их снова.
                        if let Some(key) = self.page_key(What::Home(self.home_chip.clone())).filter(|_| !from.partial) {
                            self.pages.grow(key, Body::Home(whole), at);
                        }
                    }
                    Err(error) => {
                        state.next = None;
                        self.toast_error(error);
                    }
                }
            }
        } else if self.home.seq == t.seq {
            match result {
                Ok(feed) => {
                    self.show_home(feed, at);
                    return;
                }
                Err(error) => {
                    self.home.load = Load::Failed(error);
                }
            }
        }
        if !new_tracks.is_empty() {
            self.check_likes(&new_tracks, false);
        }
    }

    /// Свежая главная вместо показанной. Не пришла — остаётся прежняя.
    fn on_home_refreshed(&mut self, result: Result<HomeFeed>, at: SystemTime) {
        let (Ok(feed), Load::Ready(state)) = (result, &mut self.home.load) else { return };
        if state.shelves.starts_with(&feed.shelves) {
            state.at = Some(at);
            return;
        }
        // Человек уже листает: не выдёргиваем полки из-под пальцев, покажем в следующий раз.
        if self.top().screen == Screen::Home && self.top().scroll > 0.0 {
            return;
        }
        let waiting = self.home_more.take().is_some();
        self.show_home(feed, at);
        if waiting && self.top().screen == Screen::Home {
            self.load_more();
        }
    }

    fn load_library(&mut self) {
        let tab = self.library_tab;
        let Some(section) = self.section() else { return };
        self.library[tab].load = Load::Loading;
        self.library_more = None;
        self.library[tab].seq =
            self.request(|s, t| async move { Msg::LibraryLoaded(t, tab, s.library(section, None).await) }).unwrap_or_default();
    }

    fn on_library(&mut self, t: Ticket, tab: usize, result: Result<LibraryPage>) {
        if !self.current_ticket(&t) {
            return;
        }
        let new_tracks = match &result {
            Ok(LibraryPage::Tracks(p)) => p.items.clone(),
            _ => Vec::new(),
        };
        let append = |state: &mut LibraryState, page: LibraryPage| match page {
            LibraryPage::Collections(p) => {
                state.items.extend(p.items);
                state.next = p.next;
            }
            LibraryPage::Tracks(p) => {
                state.tracks.extend(p.items);
                state.next = p.next;
            }
        };
        if self.library_more == Some(t.seq) {
            self.library_more = None;
            let before = match &self.library[tab].load {
                Load::Ready(state) => state.tracks.len(),
                _ => 0,
            };
            match (&mut self.library[tab].load, result) {
                (Load::Ready(state), Ok(page)) => append(state, page),
                (Load::Ready(state), Err(error)) => {
                    state.next = None;
                    self.toast_error(error);
                }
                _ => {}
            }
            // Новых строк могло не прибавиться, тогда прокрутка сама продолжение не попросит.
            if tab == self.library_tab && !matches!(&self.library[tab].load, Load::Ready(s) if s.tracks.len() > before) {
                self.load_more();
            }
        } else {
            self.library[tab].accept(
                t.seq,
                result.map(|page| {
                    let mut state = LibraryState::default();
                    append(&mut state, page);
                    state
                }),
            );
        }
        if !new_tracks.is_empty() {
            self.check_likes(&new_tracks, SECTIONS[tab] == LibrarySection::Tracks);
        }
        // Вкладка «Треки» библиотеки догружается целиком, чтобы работали поиск и сортировка.
        if tab == self.library_tab
            && SECTIONS[tab] == LibrarySection::Tracks
            && matches!(&self.library[tab].load, Load::Ready(s) if s.next.is_some())
        {
            self.load_more();
        }
    }

    fn load_more(&mut self) {
        match self.top().screen {
            Screen::Home => {
                let Load::Ready(state) = &self.home.load else {
                    return;
                };
                let Some(next) = state.next.clone() else {
                    return;
                };
                if self.home_more.is_some() {
                    return;
                }
                let chip = self.home_chip.clone();
                self.home_more = self.request(|s, t| async move {
                    let (from, result) = fetched(&s, None, s.home_feed(chip.as_deref(), Some(&next))).await;
                    Msg::Home(t, true, from, result)
                });
            }
            Screen::Library => {
                let tab = self.library_tab;
                let Some(section) = self.section() else { return };
                let Load::Ready(state) = &self.library[tab].load else {
                    return;
                };
                let Some(next) = state.next.clone() else {
                    return;
                };
                if self.library_more.is_some() {
                    return;
                }
                self.library_more = self.request(|s, t| async move { Msg::LibraryLoaded(t, tab, s.library(section, Some(&next)).await) });
            }
            Screen::Collection => {
                self.fill_collections();
                self.load_late();
            }
            _ => {}
        }
    }

    /// Метка нижних полок открытой страницы, если их ещё нет.
    fn late_of_top(&self) -> Option<String> {
        let service = self.service()?;
        let has = |shelves: &[Shelf]| shelves.iter().any(|s| s.title == LATE_SHELF);
        if let Some(r) = &self.top().related {
            let Load::Ready(shelves) = &r.shelves.load else { return None };
            if r.late == Late::Done || has(shelves) {
                return None;
            }
            let tracks: Vec<Track> = shelves.iter().flat_map(|s| s.tracks.iter().cloned()).collect();
            return service.late(r.seed.artists.first().and_then(|a| a.id.as_ref()), &tracks);
        }
        let c = self.top().collection.as_ref()?;
        let Load::Ready(page) = &c.page.load else { return None };
        if c.late == Late::Done || page.info.id.kind != Kind::Artist || has(&page.shelves) {
            return None;
        }
        service.late(Some(&page.info.id), &page.tracks)
    }

    fn load_late(&mut self) {
        let top = self.top();
        let late = top.related.as_ref().map(|r| r.late).or(top.collection.as_ref().map(|c| c.late));
        if late != Some(Late::Waiting) {
            return;
        }
        let Some(token) = self.late_of_top() else { return };
        let started = self.request(|s, t| async move {
            let (from, result) = fetched(&s, None, s.late_shelves(&token)).await;
            Msg::LateShelves(t, from, result)
        });
        let Some(seq) = started else { return };
        let top = self.top_mut();
        if let Some(r) = &mut top.related {
            r.late = Late::Loading(seq);
        } else if let Some(c) = &mut top.collection {
            c.late = Late::Loading(seq);
        }
    }

    fn on_late(&mut self, t: Ticket, from: Fetched, result: Result<Vec<Shelf>>) {
        if !self.current_ticket(&t) {
            return;
        }
        // Без этих полок страница и так цела, об ошибке не сообщаем.
        let new = result.unwrap_or_default();
        let mut grown = None;
        for entry in &mut self.stack {
            if let Some(r) = entry.related.as_mut().filter(|r| r.late == Late::Loading(t.seq)) {
                r.late = Late::Done;
                if let Load::Ready(shelves) = &mut r.shelves.load {
                    shelves.extend(new);
                    grown = Some((What::Related(r.seed.id.clone()), Body::Related(shelves.clone())));
                }
                break;
            }
            if let Some(c) = entry.collection.as_mut().filter(|c| c.late == Late::Loading(t.seq)) {
                c.late = Late::Done;
                if let Load::Ready(page) = &mut c.page.load {
                    page.shelves.extend(new);
                    grown = Some((What::Collection(c.card.id.clone()), Body::Collection(page.clone())));
                }
                break;
            }
        }
        self.keep_carried(grown.filter(|_| !from.partial));
    }

    /// Открытые плейлисты и альбомы догружаются сами до конца, порция за порцией.
    fn fill_collections(&mut self) {
        for i in 0..self.stack.len() {
            let Some(c) = &self.stack[i].collection else {
                continue;
            };
            let Load::Ready(page) = &c.page.load else {
                continue;
            };
            // Начало перечитывают: продолжение к старому не нужно.
            let (Some(next), None, None) = (page.next.clone(), c.more, c.refresh) else {
                continue;
            };
            let source = source_of(&page.info.id);
            let seq = self.request(|s, t| async move { Msg::More(t, background(more_tracks(s, source, next)).await) });
            if let Some(c) = &mut self.stack[i].collection {
                c.more = seq;
            }
        }
    }

    fn feed(&mut self, source: Source, next: String) {
        let from = source.clone();
        let seq = self.request(|s, t| async move { Msg::Fed(t, more_tracks(s, from, next).await) });
        self.feed = seq.map(|seq| Feed { source, seq });
    }

    fn on_fed(&mut self, t: Ticket, result: Result<Page<Track>>) {
        if !self.current_ticket(&t) || self.feed.as_ref().is_none_or(|f| f.seq != t.seq) {
            return;
        }
        let Some(feed) = self.feed.take() else { return };
        match result {
            Ok(page) => {
                let items: Vec<Track> = page.items.into_iter().filter(|t| !self.prefs.blocklist.is_track_blocked(t)).collect();
                if let Some((_, ids)) = &mut self.context {
                    ids.extend(items.iter().map(|t| t.id.clone()));
                }
                if !items.is_empty() {
                    self.session.send(Command::Extend(items));
                }
                if let Some(next) = page.next {
                    self.feed(feed.source, next);
                }
            }
            Err(error) => self.toast_error(error),
        }
    }

    fn on_opened(&mut self, t: Ticket, from: Fetched, result: Result<CollectionPage>) {
        if let Ok(page) = &result {
            self.keep_page(&from, || Body::Collection(page.clone()));
        }
        if !self.current_ticket(&t) {
            return;
        }
        let waits = |c: &CollectionState| c.page.seq == t.seq || c.refresh == Some(t.seq);
        let Some(c) = self.stack.iter_mut().filter_map(|e| e.collection.as_mut()).find(|c| waits(c)) else { return };
        let liked_list = is_liked_playlist(&c.card.id);
        let refreshed = c.refresh == Some(t.seq);
        let mut carried = None;
        let tracks = result.as_ref().ok().map(|p| p.tracks.clone());
        if refreshed {
            c.refresh = None;
            // Не вышло перечитать — на экране остаётся прежняя страница.
            if let Ok(mut page) = result {
                if let Load::Ready(old) = &c.page.load {
                    carry_late(&old.shelves, &mut page.shelves);
                }
                carried = Some((What::Collection(c.card.id.clone()), Body::Collection(page.clone())));
                c.page.load = Load::Ready(page);
                c.cut = false;
                c.cache = None;
            }
        } else {
            c.page.accept(t.seq, result);
        }
        self.keep_carried(carried);
        if let Some(tracks) = tracks {
            self.check_likes(&tracks, liked_list);
        }
        self.fill_collections();
        if !refreshed && self.top().collection.as_ref().is_some_and(|c| c.page.seq == t.seq) {
            self.show_focus();
        }
    }

    /// Открытый свой плейлист, если трек лежит в нём.
    fn playlist_of(&self, track: &MediaId) -> Option<Collection> {
        let c = self.top().collection.as_ref()?;
        let Load::Ready(page) = &c.page.load else { return None };
        let ours = page.editable && c.card.id.kind == Kind::Playlist && !is_liked_playlist(&c.card.id);
        (ours && page.tracks.iter().any(|t| t.id == *track)).then(|| c.card.clone())
    }

    /// Плейлисты, про которые уже известно локально (стек и кэш), что трек в них есть.
    fn known_playlists_with(&self, track: &MediaId) -> HashSet<MediaId> {
        let mut inside = HashSet::new();
        for entry in &self.stack {
            if let Some(c) = &entry.collection
                && c.card.id.kind == Kind::Playlist
                && !is_liked_playlist(&c.card.id)
                && let Load::Ready(page) = &c.page.load
                && page.tracks.iter().any(|t| t.id == *track)
            {
                inside.insert(c.card.id.clone());
            }
        }
        if let Some(service) = self.active.as_deref()
            && let Some(Auth::In { account, .. }) = self.auth.get(service)
        {
            inside.extend(self.pages.playlists_containing(service, account, track));
        }
        inside
    }

    fn recent_playlists_snapshot(&self) -> Vec<String> {
        self.active.as_deref().and_then(|s| self.prefs.recent_playlists.get(s)).cloned().unwrap_or_default()
    }

    fn open_save_menu(&mut self, track: Track, x: f32, y: f32) {
        let caps = self.capabilities();
        if !(caps.edit_playlists && caps.library) {
            return self.toggle_like(track.id);
        }
        let within = self.playlist_of(&track.id);
        let inside = self.known_playlists_with(&track.id);
        let recent = self.recent_playlists_snapshot();
        self.menu = Some(MenuState {
            target: MenuTarget::Track(track),
            x,
            y,
            picking: true,
            saving: true,
            playlist_query: String::new(),
            playlists: Slot::default(),
            within,
            inside,
            recent,
        });
        self.act(Action::ChoosePlaylist);
    }

    /// В плейлисте прибавилось: обновить его на экране и на диске.
    fn reread_playlist(&mut self, playlist: &Collection) {
        for at in 0..self.stack.len() {
            if self.stack[at].collection.as_ref().is_some_and(|c| c.card.id == playlist.id) {
                self.refresh_collection(at);
            }
        }
        self.sync_kept(playlist);
    }

    /// Трек убрали из плейлиста: убрать его со всех открытых страниц.
    fn drop_from_playlist(&mut self, playlist: &Collection, track: &MediaId) {
        for at in 0..self.stack.len() {
            let Some(c) = self.stack[at].collection.as_mut().filter(|c| c.card.id == playlist.id) else { continue };
            let Load::Ready(page) = &mut c.page.load else { continue };
            let before = page.tracks.len();
            page.tracks.retain(|t| t.id != *track);
            let gone = u32::try_from(before - page.tracks.len()).unwrap_or(u32::MAX);
            page.info.track_count = page.info.track_count.map(|n| n.saturating_sub(gone));
            c.cache = None;
            // Хвост списка сдвинулся, и продолжение к нему уже не подходит.
            if page.next.is_some() || c.refresh.is_some() {
                c.more = None;
                self.refresh_collection(at);
            }
        }
        self.sync_kept(playlist);
    }

    /// Перечитать страницу из стека, не убирая её с экрана.
    fn refresh_collection(&mut self, at: usize) {
        let Some(CollectionState { card, page: Slot { load: Load::Ready(old), .. }, .. }) = self.stack[at].collection.as_deref() else {
            return;
        };
        let (card, old) = (card.clone(), old.clone());
        let key = self.page_key(What::Collection(card.id.clone()));
        let seq = self.request(|s, t| async move {
            let (from, result) = fetched(&s, key, background(reread_collection(s.clone(), card, old))).await;
            Msg::Opened(t, from, result)
        });
        if let Some(c) = &mut self.stack[at].collection {
            c.refresh = seq;
        }
    }

    fn on_related(&mut self, t: Ticket, from: Fetched, result: Result<Vec<Shelf>>) {
        if let Ok(shelves) = &result {
            self.keep_page(&from, || Body::Related(shelves.clone()));
        }
        if !self.current_ticket(&t) {
            return;
        }
        let waits = |r: &RelatedState| r.shelves.seq == t.seq || r.refresh == Some(t.seq);
        let Some(r) = self.stack.iter_mut().filter_map(|e| e.related.as_mut()).find(|r| waits(r)) else { return };
        let tracks: Vec<Track> =
            result.as_ref().map(|shelves| shelves.iter().flat_map(|s| s.tracks.iter().cloned()).collect()).unwrap_or_default();
        let mut carried = None;
        if r.refresh == Some(t.seq) {
            r.refresh = None;
            if let Ok(mut shelves) = result {
                if let Load::Ready(old) = &r.shelves.load {
                    carry_late(old, &mut shelves);
                }
                carried = Some((What::Related(r.seed.id.clone()), Body::Related(shelves.clone())));
                r.shelves.load = Load::Ready(shelves);
            }
        } else {
            r.shelves.accept(t.seq, result);
        }
        self.keep_carried(carried);
        self.check_likes(&tracks, false);
    }

    /// У открытой страницы появились нижние полки: пусть они будут и в памяти.
    fn keep_carried(&mut self, carried: Option<(What, Body)>) {
        if let Some((what, body)) = carried
            && let Some(key) = self.page_key(what)
        {
            self.pages.grow(key, body, None);
        }
    }

    fn request_related(&mut self, id: MediaId, quiet: bool) -> Option<u64> {
        let key = self.page_key(What::Related(id.clone()));
        self.request(|s, t| async move {
            let (from, result) = fetched(&s, key, when_free(quiet, s.related(&id))).await;
            Msg::RelatedLoaded(t, from, result)
        })
    }

    fn request_collection(&mut self, card: Collection) -> Option<u64> {
        let key = self.page_key(What::Collection(card.id.clone()));
        self.request(|s, t| async move {
            let (from, result) = fetched(&s, key, open_collection(s.clone(), card)).await;
            Msg::Opened(t, from, result)
        })
    }

    /// Включить страницу, которую просили с карточки.
    fn play_page(&mut self, page: CollectionPage) {
        let rest = page.next.map(|next| (source_of(&page.info.id), next));
        let from = self.starting.take();
        let had_any = !page.tracks.is_empty();
        let tracks: Vec<Track> = page.tracks.into_iter().filter(|t| !self.prefs.blocklist.is_track_blocked(t)).collect();
        if tracks.is_empty() && had_any {
            let msg = self.catalog.get("toast-all-blocked");
            self.toast(&msg);
        } else {
            let empty = tracks.is_empty();
            self.play(page.info.title, tracks, 0, rest, from.clone());
            // Ждём, пока сессия возьмёт этот список.
            self.starting = from.filter(|_| !empty);
        }
    }

    fn on_more(&mut self, t: Ticket, result: Result<Page<Track>>) {
        if !self.current_ticket(&t) {
            return;
        }
        let Some(at) = self.stack.iter().position(|e| e.collection.as_ref().is_some_and(|c| c.more == Some(t.seq))) else {
            return;
        };
        let Some(c) = self.stack[at].collection.as_mut() else { return };
        c.more = None;
        let liked_list = is_liked_playlist(&c.card.id);
        let Load::Ready(page) = &mut c.page.load else {
            return;
        };
        let mut added = Vec::new();
        let mut whole = None;
        match result {
            Ok(more) => {
                added = more.items.clone();
                page.tracks.extend(more.items);
                page.next = more.next;
                c.remembered = false;
                if page.next.is_none() {
                    whole = Some((c.card.id.clone(), page.clone()));
                }
            }
            // Продолжение из памяти устарело: берём список заново, прежний пока на экране.
            Err(error) if c.remembered && !matches!(error, Error::Offline | Error::RateLimited { .. }) => {
                c.remembered = false;
                self.refresh_collection(at);
                return;
            }
            Err(error) => {
                page.next = None;
                c.cut = true;
                self.toast_error(error);
            }
        }
        if let Some((id, page)) = whole
            && let Some(key) = self.page_key(What::Collection(id))
        {
            self.pages.grow(key, Body::Collection(page), None);
        }
        // На фоновых страницах больших плейлистов не тратим лимит на проверку лайков —
        // отмечаем только «Любимые треки» (без сетевых запросов).
        if liked_list && !added.is_empty() {
            self.check_likes(&added, true);
        }
        self.fill_collections();
    }

    fn follow(&mut self, place: Place, to: LinkTo) {
        let at = |i: i32| usize::try_from(i).ok();
        let track = match place {
            Place::Row(i) => at(i).and_then(|i| self.visible.get(i)),
            Place::Header => self.top().collection.as_ref().and_then(|c| match &c.page.load {
                Load::Ready(p) => p.tracks.first(),
                _ => None,
            }),
            Place::Queue(i) => at(i).and_then(|i| self.player.upcoming.get(i)).map(|item| &item.track),
            Place::Player => self.current_track(),
            Place::Menu => self.menu.as_ref().and_then(MenuState::track),
        };
        let Some(track) = track.cloned() else { return };
        self.menu = None;
        match to {
            LinkTo::Album => {
                let Some(id) = track.album_id else { return };
                self.open(bare_card(id, track.album.unwrap_or_default(), track.artwork));
                if let Some(state) = &mut self.top_mut().collection {
                    state.focus = Some(track.id);
                    // Страница могла быть в памяти, тогда ответа ждать не придётся.
                    self.show_focus();
                }
            }
            LinkTo::Artist(n) => {
                let artist = match n {
                    Some(n) => track.artists.into_iter().nth(n),
                    None => track.artists.into_iter().find(|a| a.id.is_some()),
                };
                if let Some((id, name)) = artist.and_then(|a| Some((a.id?, a.name))) {
                    self.open(bare_card(id, name, Default::default()));
                }
            }
        }
    }

    /// Прокрутить альбом к треку, с которого пришли.
    fn show_focus(&mut self) {
        // Высоты строк те же, что в `RowView`; сверху оставляем пару соседних треков.
        let header = if self.size.0 >= WIDE_FROM { 214.0 + 98.0 } else { 146.0 + 58.0 };
        let listens = &self.listens;
        let entry = self.stack.last_mut().expect("в стеке всегда есть экран");
        let Some(state) = &mut entry.collection else { return };
        let Some(focus) = state.focus.clone() else { return };
        state.ensure_arranged(listens);
        let (Load::Ready(page), Some(cache)) = (&state.page.load, &state.cache) else { return };
        let Some(at) = cache.shown.iter().position(|&pos| page.tracks[cache.order[pos]].id == focus) else { return };
        entry.scroll = if at < 3 { 0.0 } else { header + (at - 2) as f32 * 64.0 };
        self.show_from_top();
    }

    fn open(&mut self, card: Collection) {
        if self.top().screen == Screen::Collection && self.page_id().as_ref() == Some(&card.id) {
            // Мы уже здесь.
            self.player_open = false;
            self.menu = None;
            return;
        }
        let sort = self.prefs.sorts.get(&card.id.to_string()).copied().unwrap_or_default();
        let key = self.page_key(What::Collection(card.id.clone()));
        let hit = key.and_then(|k| self.pages.collection(&k));
        let mut state = CollectionState {
            card,
            page: Slot { seq: 0, load: Load::Loading },
            refresh: None,
            remembered: false,
            more: None,
            cut: false,
            late: Late::default(),
            focus: None,
            query: String::new(),
            sort,
            cache: None,
        };
        let Some(hit) = hit else {
            state.page.seq = self.request_collection(state.card.clone()).unwrap_or_default();
            self.push(Screen::Collection, Some(Box::new(state)));
            return;
        };
        let (tracks, liked_list) = (hit.page.tracks.clone(), is_liked_playlist(&state.card.id));
        state.page = Slot { seq: self.next_seq(), load: Load::Ready(hit.page) };
        state.remembered = true;
        self.push(Screen::Collection, Some(Box::new(state)));
        self.check_likes(&tracks, liked_list);
        if hit.stale {
            self.refresh_collection(self.stack.len() - 1);
        }
        self.fill_collections();
    }

    fn push(&mut self, screen: Screen, collection: Option<Box<CollectionState>>) {
        let from_player = self.player_open;
        self.player_open = false;
        self.menu = None;
        self.sort_menu = None;
        self.columns_menu = None;
        self.stack.push(Entry { screen, scroll: 0.0, from_player, collection, related: None, shelf: None, artist_tracks_of: None });
        self.show_from_top();
        self.turn(Turn::Forward);
    }

    fn open_related(&mut self, seed: Track) {
        let id = seed.id.clone();
        let key = self.page_key(What::Related(id.clone()));
        let hit = key.and_then(|k| self.pages.related(&k));
        let mut state = RelatedState { seed, shelves: Slot::default(), late: Late::default(), refresh: None };
        let mut tracks: Vec<Track> = Vec::new();
        match hit {
            Some(hit) => {
                tracks.extend(hit.page.iter().flat_map(|s| s.tracks.iter().cloned()));
                state.shelves = Slot { seq: self.next_seq(), load: Load::Ready(hit.page) };
                if hit.stale {
                    state.refresh = self.request_related(id, true);
                }
            }
            None => state.shelves = Slot { seq: self.request_related(id, false).unwrap_or_default(), load: Load::Loading },
        }
        let from_player = self.player_open;
        self.player_open = false;
        self.menu = None;
        self.sort_menu = None;
        self.columns_menu = None;
        self.stack.push(Entry {
            screen: Screen::Collection,
            scroll: 0.0,
            from_player,
            collection: None,
            related: Some(Box::new(state)),
            shelf: None,
            artist_tracks_of: None,
        });
        self.show_from_top();
        self.turn(Turn::Forward);
        self.check_likes(&tracks, false);
    }

    pub(super) fn live_artist_tracks(&self, artist_id: &MediaId) -> Option<(&[Track], bool)> {
        self.stack.iter().rev().find_map(|entry| {
            let c = entry.collection.as_ref()?;
            if &c.card.id != artist_id {
                return None;
            }
            let Load::Ready(page) = &c.page.load else { return None };
            Some((page.tracks.as_slice(), page.next.is_some()))
        })
    }

    fn open_shelf(&mut self, index: i32) {
        if index == downloads::TOP_SHELF {
            let shelf = self.top_shelf();
            self.push_shelf(shelf);
            return;
        }
        if index == build::ARTIST_TOP_SHELF {
            let found = self.top().collection.as_ref().and_then(|c| {
                let Load::Ready(page) = &c.page.load else { return None };
                (page.info.id.kind == Kind::Artist && !page.tracks.is_empty())
                    .then(|| (page.info.id.clone(), Shelf::tracks("@list-popular", page.tracks.clone())))
            });
            if let Some((artist_id, shelf)) = found {
                self.push_shelf_with(shelf, Some(artist_id));
            }
            return;
        }
        if index >= build::ARTIST_SHELF_BASE {
            let si = (index - build::ARTIST_SHELF_BASE) as usize;
            let found = self.top().collection.as_ref().and_then(|c| {
                let Load::Ready(page) = &c.page.load else { return None };
                page.shelves.get(si).cloned()
            });
            if let Some(shelf) = found {
                self.push_shelf(shelf);
            }
            return;
        }
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let Load::Ready(state) = &self.home.load else {
            return;
        };
        let shelves = filter_shelves(state.shelves.clone(), &self.prefs.blocklist);
        if let Some(shelf) = shelves.into_iter().nth(index) {
            self.push_shelf(shelf);
        }
    }

    fn push_shelf(&mut self, shelf: Shelf) {
        self.push_shelf_with(shelf, None);
    }

    fn push_shelf_with(&mut self, shelf: Shelf, artist_tracks_of: Option<MediaId>) {
        if shelf.is_empty() {
            return;
        }
        self.player_open = false;
        self.menu = None;
        self.sort_menu = None;
        self.columns_menu = None;
        self.stack.push(Entry {
            screen: Screen::Collection,
            scroll: 0.0,
            from_player: false,
            collection: None,
            related: None,
            shelf: Some(Box::new(shelf)),
            artist_tracks_of,
        });
        self.show_from_top();
        self.turn(Turn::Forward);
    }

    fn go(&mut self, screen: Screen) {
        self.menu = None;
        self.sort_menu = None;
        self.columns_menu = None;
        match screen {
            Screen::Queue | Screen::Devices | Screen::Effects => {
                if self.top().screen == screen {
                    self.player_open = false;
                } else {
                    self.push(screen, None);
                }
            }
            _ if TABS.contains(&screen) => {
                if screen == Screen::Library && self.service().is_some() && !self.capabilities().library {
                    return;
                }
                self.player_open = false;
                let was = self.top().screen;
                let order = |s| TABS.iter().position(|x| *x == s);
                match order(screen).cmp(&order(self.stack[0].screen)) {
                    Ordering::Less => self.turn(Turn::Left),
                    Ordering::Greater => self.turn(Turn::Right),
                    Ordering::Equal if self.stack.len() > 1 => self.turn(Turn::Back),
                    Ordering::Equal => {}
                }
                let scroll = if was == screen { 0.0 } else { self.stack.iter().find(|e| e.screen == screen).map_or(0.0, |e| e.scroll) };
                self.stack = vec![Entry { scroll, ..Entry::new(screen) }];
                if screen == Screen::Search && was != Screen::Search && self.size.0 >= WIDE_FROM {
                    self.search_focus += 1;
                }
                self.show_from_top();
                self.ensure_loaded();
                if screen == Screen::Home {
                    self.refresh_home();
                }
            }
            _ => {}
        }
    }

    fn back(&mut self) {
        if self.close_prompt {
            self.close_prompt = false;
        } else if self.loads.prompt.is_some() {
            self.loads.prompt = None;
        } else if self.columns_menu.is_some() {
            self.columns_menu = None;
        } else if self.sort_menu.is_some() {
            self.sort_menu = None;
        } else if self.menu.is_some() {
            self.menu = None;
        } else if self.login.is_some() {
            self.cancel_login();
        } else if self.player_open {
            if self.lyrics_expanded {
                self.lyrics_expanded = false;
            } else {
                self.player_open = false;
            }
        } else if self.top().screen == Screen::Collection
            && self.top().collection.as_ref().is_some_and(|c| !c.query.is_empty())
        {
            if let Some(c) = &mut self.top_mut().collection {
                c.query.clear();
            }
        } else if self.top().screen == Screen::Library && self.library_query.get(self.library_tab).is_some_and(|q| !q.is_empty()) {
            self.library_query[self.library_tab].clear();
        } else if self.stack.len() > 1 {
            let entry = self.stack.pop().expect("длина проверена");
            self.player_open = entry.from_player;
            self.show_from_top();
            self.turn(Turn::Back);
            self.ensure_loaded();
        } else if self.top().screen != Screen::Home {
            self.go(Screen::Home);
        } else {
            // Дальше некуда: сворачиваемся, но музыку не обрываем.
            #[cfg(target_os = "android")]
            crate::android::to_background();
        }
    }

    /// Коллекция, из которой пришёл текущий трек.
    fn playing_from(&self) -> Option<&MediaId> {
        self.player.current.as_ref()?.source.as_ref()
    }

    /// Нажали «играть» на том, что уже играет: пауза или продолжение вместо запуска заново.
    fn toggle_if_playing(&mut self, id: &MediaId) -> bool {
        if self.playing_from() != Some(id) {
            return false;
        }
        // Ждали другую коллекцию — передумали, эта просто играет дальше.
        self.play_request = 0;
        if self.starting.take().is_none() || !self.player.playing {
            self.session.send(Command::Toggle);
        }
        true
    }

    /// `from` — коллекция, которую подсветить как играющую.
    pub(crate) fn play(
        &mut self,
        title: String,
        tracks: Vec<Track>,
        start: usize,
        rest: Option<(Source, String)>,
        from: Option<MediaId>,
    ) {
        if tracks.is_empty() {
            return;
        }
        // Запоздавший ответ прошлой карточки уже не нужен.
        self.play_request = 0;
        self.starting = None;
        self.recent_played.clear();
        self.autoplay_req = None;
        self.autoplay_seed = None;
        self.context = Some((title, tracks.iter().map(|t| t.id.clone()).collect()));
        self.session.send(Command::PlayTracks { tracks, start, source: from });
        self.feed = None;
        if let Some((source, next)) = rest {
            self.feed(source, next);
        }
    }

    fn play_radio(&mut self, title: String, tracks: Vec<Track>, auto_from: usize) {
        if tracks.is_empty() {
            return;
        }
        self.play_request = 0;
        self.starting = None;
        self.recent_played.clear();
        self.autoplay_req = None;
        self.autoplay_seed = None;
        self.context = Some((title, tracks.iter().map(|t| t.id.clone()).collect()));
        self.session.send(Command::PlayRadio { tracks, auto_from });
        self.feed = None;
    }

    /// Чего ещё нет на открытой странице.
    fn page_rest(&self) -> Option<(Source, String)> {
        match self.top().screen {
            Screen::Collection => match &self.top().collection.as_ref()?.page.load {
                Load::Ready(page) => {
                    let source = if is_liked_playlist(&page.info.id) {
                        Source::Liked
                    } else {
                        Source::Collection(page.info.id.clone())
                    };
                    Some((source, page.next.clone()?))
                }
                _ => None,
            },
            Screen::Library if self.section() == Some(LibrarySection::Tracks) => match &self.library[self.library_tab].load {
                Load::Ready(state) => Some((Source::Liked, state.next.clone()?)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Карточка виртуального плейлиста «Любимые треки» для активного сервиса.
    pub(crate) fn liked_card(&self) -> Option<Collection> {
        let caps = self.capabilities();
        if !caps.library || !caps.likes {
            return None;
        }
        let service = self.active.as_deref()?;
        let track_count = match &self.library[3].load {
            Load::Ready(s) if s.next.is_none() => Some(s.tracks.len() as u32),
            _ => None,
        };
        Some(Collection {
            id: MediaId::new(service, Kind::Playlist, LIKED_RAW),
            title: self.catalog.get("library-liked-title"),
            subtitle: self.catalog.get("library-liked-subtitle"),
            track_count,
            artwork: Default::default(),
            url: None,
        })
    }

    /// Упорядоченные и отфильтрованные треки вкладки «Треки» библиотеки.
    pub(crate) fn library_tracks_arranged(&self) -> (Vec<Track>, Vec<usize>) {
        let Load::Ready(state) = &self.library[3].load else { return Default::default() };
        let order = if self.library_tracks_sort.key == SortKey::Plays {
            let my_plays: Vec<u32> = state.tracks.iter().map(|t| self.listens.count(&t.id)).collect();
            self.library_tracks_sort.order_with_plays(&state.tracks, &my_plays)
        } else {
            self.library_tracks_sort.order(&state.tracks)
        };
        let tracks: Vec<Track> = order.into_iter().map(|i| state.tracks[i].clone()).collect();
        let query = fold(&self.library_query[3]);
        let shown = (0..tracks.len()).filter(|&i| query.is_empty() || matches(&tracks[i], &query)).collect();
        (tracks, shown)
    }

    fn toggle_pin(&mut self, card: Collection) {
        if self.is_pinned(&card.id) {
            self.prefs.pins.retain(|p| p.id != card.id);
        } else {
            self.prefs.pins.insert(0, card);
        }
        self.save();
    }

    /// Сдвинуть закреплённую карточку выше (-1) или ниже (+1) в текущем сервисе.
    fn move_pin(&mut self, id: &MediaId, delta: i32) {
        let Some(service) = self.active.as_deref() else { return };
        let indices: Vec<usize> = self
            .prefs
            .pins
            .iter()
            .enumerate()
            .filter(|(_, p)| p.id.service == service)
            .map(|(i, _)| i)
            .collect();
        let Some(pos) = indices.iter().position(|&i| self.prefs.pins[i].id == *id) else { return };
        let next = pos.checked_add_signed(delta as isize);
        let Some(next) = next.filter(|&n| n < indices.len()) else { return };
        self.prefs.pins.swap(indices[pos], indices[next]);
        self.save();
    }

    /// Закреплённое в текущем сервисе.
    fn is_pinned(&self, id: &MediaId) -> bool {
        self.prefs.pins.iter().any(|p| p.id == *id)
    }

    fn pins(&self) -> Vec<Collection> {
        self.prefs.pins.iter().filter(|p| Some(p.id.service.as_str()) == self.active.as_deref()).cloned().collect()
    }

    fn page_id(&self) -> Option<MediaId> {
        self.top().collection.as_ref().map(|c| c.card.id.clone())
    }

    /// Метка для страниц без своей карточки («Похожее», вся полка): по ней кнопка
    /// узнаёт, что играет именно эта страница.
    fn loose_page_id(&self) -> Option<MediaId> {
        let top = self.top();
        if let Some(r) = top.related.as_ref() {
            return Some(r.seed.id.clone());
        }
        let shelf = top.shelf.as_ref()?;
        let service = &shelf.tracks.first()?.id.service;
        Some(MediaId::new(service.clone(), Kind::Playlist, format!("@shelf:{}", shelf.title)))
    }

    fn page_source(&self) -> Option<MediaId> {
        self.page_id().or_else(|| self.loose_page_id())
    }

    fn page_tracks(&mut self) -> Vec<Track> {
        // В статистике на экране только начало топа, а играет он весь.
        if self.top().screen == Screen::Stats {
            return self.visible.clone();
        }
        if let Some(c) = self.stack.last_mut().and_then(|e| e.collection.as_mut()) {
            return c.arranged(&self.listens).0;
        }
        if let Some(r) = self.top().related.as_ref()
            && let Load::Ready(shelves) = &r.shelves.load
        {
            return filter_shelves(shelves.clone(), &self.prefs.blocklist)
                .into_iter()
                .flat_map(|s| s.tracks)
                .collect();
        }
        if let Some(artist_id) = self.top().artist_tracks_of.as_ref()
            && let Some((tracks, _)) = self.live_artist_tracks(artist_id)
        {
            return tracks.iter().filter(|t| !self.prefs.blocklist.is_track_blocked(t)).cloned().collect();
        }
        if let Some(shelf) = self.top().shelf.as_ref() {
            return shelf.tracks.iter().filter(|t| !self.prefs.blocklist.is_track_blocked(t)).cloned().collect();
        }
        Vec::new()
    }

    fn remember_query(&mut self) {
        let query = self.search.query.trim().to_owned();
        let Some(service) = self.active.clone() else {
            return;
        };
        if query.is_empty() {
            return;
        }
        let list = self.prefs.recents.entry(service).or_default();
        list.retain(|q| q.to_lowercase() != query.to_lowercase());
        list.insert(0, query);
        list.truncate(RECENT_LIMIT);
        self.save();
    }

    fn set_query(&mut self, query: String, debounce: bool) {
        self.stop_search();
        self.search.query = query;
        self.search.filter = 0;
        self.top_mut().scroll = 0.0;
        self.show_from_top();
        if self.search.query.trim().is_empty() {
            self.search.found = Slot::default();
            return;
        }
        if self.search_from_memory() {
            return;
        }
        if debounce {
            // Старые результаты остаются на экране, пока человек печатает.
            if !matches!(self.search.found.load, Load::Ready(_)) {
                self.search.found.load = Load::Loading;
            }
            self.search.found.seq = self.next_seq();
            if let Some(service) = self.active.clone() {
                let ticket = Ticket { service, seq: self.search.found.seq };
                self.after(SEARCH_DEBOUNCE, Msg::SearchDue(ticket));
            }
        } else {
            self.run_search();
        }
    }

    /// Ответ на прежний запрос уже не нужен: не держим им очередь.
    fn stop_search(&mut self) {
        if let Some(task) = self.search_task.take() {
            task.abort();
        }
    }

    fn run_search(&mut self) {
        self.stop_search();
        let query = self.search.query.trim().to_owned();
        if !matches!(self.search.found.load, Load::Ready(_)) {
            self.search.found.load = Load::Loading;
        }
        let key = self.page_key(What::search(&query));
        let started = self.launch(|s, t| async move {
            let (from, result) = fetched(&s, key, s.search(&query)).await;
            Msg::Found(t, from, result)
        });
        let (seq, task) = started.unzip();
        self.search.found.seq = seq.unwrap_or_default();
        self.search_task = task;
    }

    /// То же самое недавно уже искали.
    fn search_from_memory(&mut self) -> bool {
        let key = self.page_key(What::search(&self.search.query));
        let Some(hit) = key.and_then(|k| self.pages.search(&k)).filter(|h| !h.stale) else { return false };
        let tracks = hit.page.tracks.clone();
        self.search.found = Slot { seq: self.next_seq(), load: Load::Ready(hit.page) };
        self.check_likes(&tracks, false);
        true
    }

    fn current_track(&self) -> Option<&Track> {
        self.player.current.as_ref().map(|i| &i.track)
    }

    /// Текущий трек активного сервиса: спросить сердечко и текст.
    fn track_changed(&mut self) {
        let Some(track) = self.current_track().cloned() else {
            self.stop_lyrics();
            self.lyrics_of = None;
            self.lyrics = Slot::default();
            return;
        };
        if self.recent_played.back() != Some(&track.id) {
            self.recent_played.push_back(track.id.clone());
            while self.recent_played.len() > 50 {
                self.recent_played.pop_front();
            }
        }
        if self.active.as_deref() != Some(track.id.service.as_str()) || self.service().is_none() {
            return;
        }
        let caps = self.capabilities();
        if caps.likes && !self.likes.contains_key(&track.id) {
            self.likes.insert(track.id.clone(), Like { shown: false, confirmed: false, sending: false, touched: false });
            let id = track.id.clone();
            self.request(|s, t| async move {
                let result = s.is_liked(&id).await;
                Msg::Liked(t, id, result)
            });
        }
        if self.lyrics_of.as_ref() != Some(&track.id) {
            self.stop_lyrics();
            self.lyrics_of = Some(track.id.clone());
            self.lyrics = Slot::default();
            self.load_lyrics();
        }
    }

    fn stop_lyrics(&mut self) {
        if let Some(task) = self.lyrics_task.take() {
            task.abort();
        }
    }

    /// У другого источника своё время строк, поэтому сдвиг помним для пары «трек и источник».
    fn lyrics_shift_key(&self) -> Option<String> {
        match (&self.lyrics_of, &self.lyrics.load) {
            (Some(track), Load::Ready(Some(lyrics))) => Some(format!("{track} {}", lyrics.source)),
            _ => None,
        }
    }

    fn lyrics_shift(&self) -> i32 {
        self.lyrics_shift_key().and_then(|key| self.prefs.lyrics_shifts.get(&key).copied()).unwrap_or(0)
    }

    fn can_lyrics(&self) -> bool {
        self.capabilities().lyrics || self.finder.is_some()
    }

    fn load_lyrics(&mut self) {
        let Some(track) = self.current_track().cloned() else {
            return;
        };
        if !self.can_lyrics() || !self.prefs.words || !self.lyrics.idle() {
            return;
        }
        // Копию скачанного трека показываем сразу, но свежий текст всё равно спрашиваем.
        let saved = self.store().and_then(|s| s.lyrics(&track.id)).flatten().map(paced);
        self.stop_lyrics();
        let Some(service) = self.service() else {
            if saved.is_some() {
                self.lyrics.load = Load::Ready(saved);
            }
            return;
        };
        let seq = self.next_seq();
        let ticket = Ticket { service: service.info().id.to_owned(), seq };
        let (finder, providers, sink) = (self.finder.clone(), self.prefs.enabled_lyrics_providers(), self.sink.clone());
        self.lyrics.seq = seq;
        let task = match saved {
            Some(saved) => {
                let at_least = lyrics_tier(&saved);
                self.lyrics.load = Load::Ready(Some(saved));
                self.runtime.spawn(refresh_lyrics(service, finder, providers, track, at_least, ticket, sink))
            }
            None => {
                self.lyrics.load = Load::Loading;
                self.runtime.spawn(stream_lyrics(service, finder, providers, track, ticket, sink))
            }
        };
        self.lyrics_task = Some(task.abort_handle());
    }

    /// Свежий текст скачанного трека остаётся и на случай без сети.
    fn keep_lyrics(&self) {
        if let (Some(id), Load::Ready(Some(lyrics)), Some(store)) = (&self.lyrics_of, &self.lyrics.load, self.store())
            && store.lyrics(id).is_some_and(|saved| saved.as_ref() != Some(lyrics))
        {
            store.save_lyrics(id, Some(lyrics));
        }
    }

    /// Проверить лайки для списка треков пачкой (или отметить сразу, если это «Любимые треки»).
    fn check_likes(&mut self, tracks: &[Track], all_liked: bool) {
        if !self.capabilities().likes || tracks.is_empty() {
            return;
        }
        if all_liked {
            for t in tracks {
                let entry = self.likes.entry(t.id.clone()).or_insert(Like {
                    shown: true,
                    confirmed: true,
                    sending: false,
                    touched: false,
                });
                if !entry.touched {
                    entry.shown = true;
                    entry.confirmed = true;
                }
            }
            return;
        }
        let mut unknown = Vec::new();
        for t in tracks {
            if !self.likes.contains_key(&t.id) {
                self.likes.insert(t.id.clone(), Like { shown: false, confirmed: false, sending: false, touched: false });
                unknown.push(t.id.clone());
                if unknown.len() == 40 {
                    break;
                }
            }
        }
        if !unknown.is_empty() {
            self.request(|s, t| async move {
                let result = s.are_liked(&unknown).await;
                Msg::LikesBatch(t, unknown, result)
            });
        }
    }

    fn like(&mut self) {
        if let Some(id) = self.current_track().map(|t| t.id.clone()) {
            self.toggle_like(id);
        }
    }

    fn toggle_like(&mut self, id: MediaId) {
        if !self.capabilities().likes {
            return;
        }
        let like = self.likes.entry(id.clone()).or_insert(Like {
            shown: false,
            confirmed: false,
            sending: false,
            touched: false,
        });
        like.shown = !like.shown;
        like.touched = true;
        let (wanted, sending) = (like.shown, like.sending);
        if wanted {
            let text = self.catalog.get("toast-liked");
            self.toast(&text);
        } else {
            let text = self.catalog.get("toast-unliked");
            self.toast(&text);
        }
        if !sending {
            self.send_like(id, wanted);
        }
    }

    fn send_like(&mut self, id: MediaId, wanted: bool) {
        if let Some(like) = self.likes.get_mut(&id) {
            like.sending = true;
        }
        self.request(|s, t| async move {
            let result = s.set_liked(&id, wanted).await;
            Msg::LikeSaved(t, id, wanted, result)
        });
    }

    fn on_like_saved(&mut self, t: Ticket, id: MediaId, wanted: bool, result: Result<()>) {
        if !self.current_ticket(&t) {
            return;
        }
        let Some(like) = self.likes.get_mut(&id) else {
            return;
        };
        like.sending = false;
        match result {
            Ok(()) => {
                self.pages.forget_liked(&t.service);
                like.confirmed = wanted;
                // Пока отправляли, могли передумать.
                if like.shown != wanted {
                    let again = like.shown;
                    self.send_like(id, again);
                }
            }
            Err(error) => {
                like.shown = like.confirmed;
                self.toast_error(error);
            }
        }
    }

    /// Автопродолжение: когда очередь почти закончилась, докидываем похожие треки.
    fn maybe_autoplay(&mut self) {
        if !self.prefs.autoplay
            || !self.capabilities().radio
            || self.player.repeat != Repeat::Off
            || self.feed.is_some()
            || self.autoplay_req.is_some()
            || self.player.upcoming.len() > 1
        {
            return;
        }
        let seed = self
            .player
            .upcoming
            .last()
            .or(self.player.current.as_deref())
            .map(|i| i.track.id.clone());
        let Some(seed) = seed else { return };
        if self.active.as_deref() != Some(seed.service.as_str()) || self.autoplay_seed.as_ref() == Some(&seed) {
            return;
        }
        self.autoplay_seed = Some(seed.clone());
        self.autoplay_req = self.request(|s, t| async move { Msg::AutoplayLoaded(t, background(s.radio(&seed)).await) });
    }

    /// Убрать заблокированные треки из текущей очереди и пропустить играющий, если он попал под блокировку.
    fn enforce_blocklist_on_queue(&mut self) {
        self.sync_top();
        let blocked_uids: Vec<u64> = self
            .player
            .upcoming
            .iter()
            .filter(|i| self.prefs.blocklist.is_track_blocked(&i.track))
            .map(|i| i.uid)
            .collect();
        let remaining_after = self.player.upcoming.len().saturating_sub(blocked_uids.len());
        for uid in blocked_uids {
            self.session.send(Command::RemoveFromQueue(uid));
        }
        if let Some(current) = self.current_track()
            && self.prefs.blocklist.is_track_blocked(current)
        {
            if remaining_after > 0 {
                self.session.send(Command::Next);
            } else {
                self.session.send(Command::Pause);
            }
        }
    }

    fn set_toast(&mut self, text: String, error: Option<Error>) {
        self.set_toast_with(text, error, None);
    }

    fn set_toast_with(&mut self, text: String, error: Option<Error>, undo: Option<UndoBlock>) {
        let seq = self.next_seq();
        let time = if error.is_some() || undo.is_some() { ERROR_TOAST_TIME } else { TOAST_TIME };
        self.toast = Some(Toast { seq, text, error, undo });
        self.after(time, Msg::ToastExpired(seq));
    }

    fn toast(&mut self, text: &str) {
        self.set_toast(text.to_owned(), None);
    }

    fn toast_error(&mut self, error: Error) {
        self.set_toast(String::new(), Some(error));
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::Go(screen) => self.go(screen),
            Action::Back => self.back(),
            Action::OpenPlayer(open) => {
                self.player_open = open && self.player.current.is_some();
                self.lyrics_expanded = false;
                self.menu = None;
            }
            Action::ToggleLyricsSize => self.lyrics_expanded = !self.lyrics_expanded,
            Action::Resized { width, height } => {
                // Раскрытый текст есть только в узкой раскладке.
                if width >= WIDE_FROM {
                    self.lyrics_expanded = false;
                }
                if (self.size.0 >= WIDE_FROM) != (width >= WIDE_FROM) {
                    self.menu = None;
                    self.sort_menu = None;
                    self.columns_menu = None;
                }
                self.size = (width, height);
                if width >= 320.0 && height >= 480.0 {
                    self.prefs.window_size = Some((width.round() as u32, height.round() as u32));
                }
            }
            Action::Fix(fix) => self.fix(fix),
            Action::Scrolled(y) => self.top_mut().scroll = y.max(0.0),
            Action::OpenCard(key) => {
                if let Some(card) = self.cards.get(key).cloned() {
                    if self.top().screen == Screen::Search {
                        self.remember_query();
                    }
                    self.open(card);
                }
            }
            Action::PlayCard(key) => {
                if let Some(card) = self.cards.get(key).cloned() {
                    let id = card.id.clone();
                    if self.starting.as_ref() == Some(&id) || self.toggle_if_playing(&id) {
                        return;
                    }
                    self.starting = self.service().map(|_| id.clone());
                    let key = self.page_key(What::Collection(id));
                    if let Some(hit) = key.as_ref().and_then(|k| self.pages.collection(k)).filter(|h| !h.stale) {
                        // Опоздавший ответ на прежнюю карточку уже не нужен.
                        self.play_request = self.next_seq();
                        self.play_page(hit.page);
                        return;
                    }
                    let seq = self.request(|s, t| async move {
                        let (from, result) = fetched(&s, key, open_collection(s.clone(), card)).await;
                        Msg::PlayNow(t, from, result)
                    });
                    self.play_request = seq.unwrap_or_default();
                }
            }
            Action::PlayTrack(index) => {
                let index = usize::try_from(index).unwrap_or(usize::MAX);
                if index < self.visible.len() {
                    let title = match self.top().screen {
                        Screen::Home => Some(self.catalog.get("nav-home")),
                        Screen::Collection => self
                            .top()
                            .collection
                            .as_ref()
                            .map(|c| c.card.title.clone())
                            .or_else(|| self.top().related.as_ref().map(|r| self.catalog.fmt("related-title", &[("title", &r.seed.title)])))
                            .or_else(|| self.top().shelf.as_ref().map(|s| self.shelf_title(&s.title))),
                        Screen::Search => {
                            self.remember_query();
                            Some(self.catalog.get("nav-search"))
                        }
                        Screen::Library if self.library_tab == downloads::TAB => {
                            self.sections.iter().rev().find(|(from, _)| *from <= index).map(|(_, title)| title.clone())
                        }
                        Screen::Library => Some(self.catalog.get("library-liked-title")),
                        Screen::Stats => Some(self.stats_queue_title()),
                        _ => None,
                    };
                    let screen = self.top().screen;
                    // Из найденного играет весь список, начиная с выбранного трека.
                    let (tracks, index) = match screen {
                        Screen::Collection if self.top().collection.is_some() => {
                            let Some(state) = self.stack.last_mut().and_then(|e| e.collection.as_mut()) else { return };
                            let (tracks, shown) = state.arranged(&self.listens);
                            let Some(&start) = shown.get(index) else { return };
                            (tracks, start)
                        }
                        Screen::Library if self.section() == Some(LibrarySection::Tracks) => {
                            let (tracks, shown) = self.library_tracks_arranged();
                            let Some(&start) = shown.get(index) else { return };
                            (tracks, start)
                        }
                        // На странице загрузок играет только та часть, где нажали.
                        Screen::Library if self.library_tab == downloads::TAB => {
                            let at = self.sections.iter().rposition(|(from, _)| *from <= index);
                            let from = at.map_or(0, |i| self.sections[i].0);
                            let to = at.and_then(|i| self.sections.get(i + 1)).map_or(self.visible.len(), |s| s.0);
                            (self.visible[from..to].to_vec(), index - from)
                        }
                        _ => (self.visible.clone(), index),
                    };
                    // Прямое нажатие на заблокированный трек всё же играет его один раз,
                    // но остальные заблокированные треки из хвоста очереди пропускаем.
                    let chosen_id = tracks.get(index).map(|t| t.id.clone());
                    let mut filtered = Vec::with_capacity(tracks.len());
                    let mut new_index = 0;
                    for (i, t) in tracks.into_iter().enumerate() {
                        if i == index || !self.prefs.blocklist.is_track_blocked(&t) {
                            if chosen_id.as_ref() == Some(&t.id) && i == index {
                                new_index = filtered.len();
                            }
                            filtered.push(t);
                        }
                    }
                    let rest = self.page_rest();
                    let from = self.page_source().or_else(|| {
                        (self.top().screen == Screen::Library && self.section() == Some(LibrarySection::Tracks))
                            .then(|| self.liked_card().map(|c| c.id))
                            .flatten()
                    });
                    self.play(title.unwrap_or_default(), filtered, new_index, rest, from);
                }
            }
            Action::LikeTrack(index) => {
                if let Some(track) = usize::try_from(index).ok().and_then(|i| self.visible.get(i)) {
                    let id = track.id.clone();
                    self.toggle_like(id);
                }
            }
            Action::SaveTrack { index, x, y } => {
                if let Some(track) = usize::try_from(index).ok().and_then(|i| self.visible.get(i)).cloned() {
                    self.open_save_menu(track, x, y);
                }
            }
            Action::Menu { index, x, y } => {
                if let Some(track) = usize::try_from(index).ok().and_then(|i| self.visible.get(i)).cloned() {
                    let within = self.playlist_of(&track.id);
                    let inside = self.known_playlists_with(&track.id);
                    let recent = self.recent_playlists_snapshot();
                    self.menu = Some(MenuState {
                        inside,
                        within,
                        recent,
                        target: MenuTarget::Track(track),
                        x,
                        y,
                        picking: false,
                        saving: false,
                        playlist_query: String::new(),
                        playlists: Slot::default(),
                    });
                }
            }
            Action::CardMenu { key, x, y } => {
                if let Some(card) = self.cards.get(key).cloned() {
                    self.menu = Some(MenuState {
                        target: MenuTarget::Card { key, card },
                        x,
                        y,
                        picking: false,
                        saving: false,
                        playlist_query: String::new(),
                        playlists: Slot::default(),
                        within: None,
                        inside: HashSet::new(),
                        recent: Vec::new(),
                    });
                }
            }
            Action::PlayAll { shuffle } => {
                let from = self.page_source();
                if !shuffle && from.as_ref().is_some_and(|id| self.toggle_if_playing(id)) {
                    return;
                }
                let all_tracks = self.page_tracks();
                if !all_tracks.is_empty() {
                    let tracks: Vec<Track> =
                        all_tracks.into_iter().filter(|t| !self.prefs.blocklist.is_track_blocked(t)).collect();
                    if tracks.is_empty() {
                        let msg = self.catalog.get("toast-all-blocked");
                        self.toast(&msg);
                        return;
                    }
                    let title = self
                        .top()
                        .collection
                        .as_ref()
                        .map(|c| c.card.title.clone())
                        .or_else(|| self.top().related.as_ref().map(|r| self.catalog.fmt("related-title", &[("title", &r.seed.title)])))
                        .or_else(|| self.top().shelf.as_ref().map(|s| self.shelf_title(&s.title)))
                        .or_else(|| (self.top().screen == Screen::Stats).then(|| self.stats_queue_title()))
                        .unwrap_or_default();
                    let start = if shuffle {
                        self.session.send(Command::SetShuffle(true));
                        // Случайное начало: хватает дробной части часов.
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.subsec_nanos() as usize % tracks.len())
                    } else {
                        0
                    };
                    let rest = self.page_rest();
                    self.play(title, tracks, start, rest, from);
                }
            }
            Action::LoadMore => self.load_more(),
            Action::QueueJump(i) => {
                if let Some(uid) = self.upcoming_uid(i) {
                    self.session.send(Command::JumpTo(uid));
                }
            }
            Action::QueueMove { from, to } => {
                if from != to
                    && let Some(uid) = self.upcoming_uid(from)
                    && let Ok(to) = usize::try_from(to)
                {
                    let to = to.min(self.player.upcoming.len().saturating_sub(1));
                    self.session.send(Command::MoveInQueue { uid, to });
                }
            }
            Action::QueueRemove(i) => {
                if let Some(uid) = self.upcoming_uid(i) {
                    self.session.send(Command::RemoveFromQueue(uid));
                }
            }
            Action::QueueClear => {
                self.feed = None;
                self.autoplay_req = None;
                self.autoplay_seed = self.player.current.as_ref().map(|i| i.track.id.clone());
                self.session.send(Command::ClearUpcoming);
            }
            Action::Recent(query) => {
                self.search.set_query += 1;
                self.set_query(query, false);
                self.remember_query();
            }
            Action::ClearRecent => {
                if let Some(service) = &self.active {
                    self.prefs.recents.remove(service);
                    self.save();
                }
            }
            Action::OpenShelf(index) => self.open_shelf(index),
            Action::Query(query) => {
                if query != self.search.query {
                    self.set_query(query, true);
                }
            }
            Action::QueryAccepted => {
                if !self.search.query.trim().is_empty() {
                    if !self.search_from_memory() {
                        self.run_search();
                    }
                    self.remember_query();
                }
            }
            Action::SearchFilter(filter) => {
                match filter.cmp(&self.search.filter) {
                    Ordering::Less => self.turn(Turn::InnerLeft),
                    Ordering::Greater => self.turn(Turn::InnerRight),
                    Ordering::Equal => {}
                }
                self.search.filter = filter;
                self.top_mut().scroll = 0.0;
                self.show_from_top();
            }
            Action::StatsPeriod(index) => self.set_stats_period(index),
            Action::LibraryTab(tab) => {
                let last = if self.has_downloads_tab() { downloads::TAB } else { SECTIONS.len() - 1 };
                let tab = usize::try_from(tab).unwrap_or(0).min(last);
                match tab.cmp(&self.library_tab) {
                    Ordering::Less => self.turn(Turn::InnerLeft),
                    Ordering::Greater => self.turn(Turn::InnerRight),
                    Ordering::Equal => {}
                }
                self.library_tab = tab;
                self.library_more = None;
                self.sort_menu = None;
                self.columns_menu = None;
                self.top_mut().scroll = 0.0;
                self.show_from_top();
                self.ensure_loaded();
            }
            Action::Toggle => {
                if self.player.current.is_some() {
                    self.session.send(Command::Toggle);
                }
            }
            Action::Next => self.session.send(Command::Next),
            Action::Previous => self.session.send(Command::Previous),
            Action::PreviousTrack => self.session.send(Command::PreviousTrack),
            Action::Seek(fraction) => {
                if let Some(duration) = self.duration() {
                    self.session.send(Command::Seek((duration as f64 * fraction.clamp(0.0, 1.0) as f64) as u64));
                }
            }
            Action::SeekBy(seconds) => {
                if self.player.current.is_some() {
                    let to = self.player.position_now().saturating_add_signed(seconds as i64 * 1000);
                    self.session.send(Command::Seek(self.duration().map_or(to, |d| to.min(d))));
                }
            }
            Action::Like => self.like(),
            Action::SaveCurrent { x, y } => {
                if let Some(track) = self.current_track().cloned() {
                    self.open_save_menu(track, x, y);
                }
            }
            Action::Shuffle => self.session.send(Command::SetShuffle(!self.player.shuffle)),
            Action::Repeat => self.session.send(Command::SetRepeat(match self.player.repeat {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            })),
            Action::Volume(volume) => self.session.send(Command::SetVolume(volume.clamp(0.0, 1.0))),
            Action::ToggleMute => {
                let volume = if self.player.volume > 0.0 { 0.0 } else { self.loudness };
                self.session.send(Command::SetVolume(volume));
            }
            Action::LyricLine(i) => {
                if let Load::Ready(Some(lyrics)) = &self.lyrics.load
                    && let Some(at) = usize::try_from(i).ok().and_then(|i| lyrics.lines.get(i)).and_then(|l| l.at_ms)
                {
                    self.session.send(Command::Seek(at.saturating_add_signed(self.lyrics_shift().into())));
                }
            }
            Action::ShiftLyrics(steps) => {
                if let Some(key) = self.lyrics_shift_key() {
                    self.prefs.shift_lyrics(key, steps);
                    self.save();
                }
            }
            Action::Select(id) => {
                if self.active.as_deref() != Some(id.as_str()) {
                    self.failed_switch = None;
                    self.asked = Some(id.clone());
                    self.session.send(Command::Switch(id));
                }
            }
            Action::Connect(id) => self.connect(&id),
            Action::Logout(id) => self.logout(id),
            Action::ToggleSmooth => {
                self.prefs.smooth = !self.prefs.smooth;
                self.save();
                self.send_transitions();
            }
            Action::SetCrossfade(seconds) => {
                let seconds = seconds.clamp(0, prefs::CROSSFADE_MAX as i32) as u32;
                // Ползунок шлёт каждое движение, а целых секунд немного.
                if seconds != self.prefs.crossfade {
                    self.prefs.crossfade = seconds;
                    self.save();
                    self.send_transitions();
                }
            }
            Action::ToggleEffects => {
                self.prefs.effects = !self.prefs.effects;
                self.save();
            }
            Action::ToggleEffect(id) => {
                let before = self.prefs.effects_off.len();
                self.prefs.effects_off.retain(|off| *off != id);
                if self.prefs.effects_off.len() == before {
                    self.prefs.effects_off.push(id);
                }
                self.save();
            }
            Action::SetEffectGroup(group, on) => {
                let ids = self.matcher.effects().iter().filter(|e| e.group == group).map(|e| &e.id);
                for id in ids {
                    self.prefs.effects_off.retain(|off| off != id);
                    if !on {
                        self.prefs.effects_off.push(id.clone());
                    }
                }
                self.save();
            }
            Action::ToggleTint => {
                self.prefs.tint = !self.prefs.tint;
                self.save();
            }
            Action::ToggleWords => {
                self.prefs.words = !self.prefs.words;
                self.save();
                if self.prefs.words {
                    self.load_lyrics();
                } else {
                    self.stop_lyrics();
                    if matches!(self.lyrics.load, Load::Loading) {
                        self.lyrics = Slot::default();
                    }
                }
            }
            Action::ToggleClips => {
                self.prefs.clips = !self.prefs.clips;
                self.save();
                self.film.reset();
            }
            Action::ToggleMotion => {
                self.prefs.motion = !self.prefs.motion;
                self.save();
                self.film.reset();
            }
            Action::ToggleLyricsProvider(id) => {
                if let Some(provider) = LyricsProvider::parse(&id)
                    && self.prefs.toggle_lyrics_provider(provider)
                {
                    self.save();
                    self.stop_lyrics();
                    self.lyrics = Slot::default();
                    self.load_lyrics();
                }
            }
            Action::MoveLyricsProvider { id, delta } => {
                if let Some(provider) = LyricsProvider::parse(&id)
                    && self.prefs.move_lyrics_provider(provider, delta)
                {
                    self.save();
                    self.stop_lyrics();
                    self.lyrics = Slot::default();
                    self.load_lyrics();
                }
            }
            Action::ToggleBlockFeatured => {
                self.prefs.blocklist.block_featured = !self.prefs.blocklist.block_featured;
                self.save();
                self.enforce_blocklist_on_queue();
            }
            Action::ToggleAutoplay => {
                self.prefs.autoplay = !self.prefs.autoplay;
                self.save();
                if self.prefs.autoplay {
                    self.autoplay_seed = None;
                    self.maybe_autoplay();
                }
            }
            Action::Unblock(raw_id) => {
                if let Ok(id) = raw_id.parse::<MediaId>() {
                    let removed = match id.kind {
                        Kind::Artist => self.prefs.blocklist.unblock_artist(&id),
                        _ => self.prefs.blocklist.unblock_track(&id),
                    };
                    if removed {
                        self.save();
                        let msg = self.catalog.get("toast-unblocked");
                        self.toast(&msg);
                    }
                }
            }
            Action::SetLanguage(index) => {
                let lang = Language::from_index(index);
                if self.prefs.language != lang {
                    self.prefs.language = lang;
                    self.catalog = Catalog::new(lang.resolve());
                    self.prefs.rename_liked(&self.catalog.get("library-liked-title"), &self.catalog.get("library-liked-subtitle"));
                    self.save();
                }
            }
            Action::SetCloseAction(index) => {
                let action = CloseAction::from_index(index);
                if self.prefs.close_action != action {
                    self.prefs.close_action = action;
                    self.save();
                }
            }
            Action::ClosePromptOpen(open) => {
                self.close_prompt = open;
            }
            Action::UpdateToggleAuto => {
                self.prefs.auto_update = !self.prefs.auto_update;
                self.save();
            }
            Action::UpdateCheck => self.start_update_check(true),
            Action::UpdateInstall => self.start_update_install(),
            Action::UpdateCancel => self.cancel_update_download(),
            Action::UpdateSkip => self.skip_update(),
            Action::UpdateRestart => self.restart_for_update(),
            Action::AndroidUpdateResult { status, message } => self.on_android_update_result(status, message),
            Action::LoginSubmit(value) => self.submit(value),
            Action::LoginBack => self.cancel_login(),
            Action::MenuClose => self.menu = None,
            Action::PlayNext => {
                if let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take() {
                    self.session.send(Command::PlayNext(track));
                    let text = self.catalog.get("toast-play-next");
                    self.toast(&text);
                }
            }
            Action::Enqueue => {
                if let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take() {
                    self.session.send(Command::Append(track));
                    let text = self.catalog.get("toast-enqueued");
                    self.toast(&text);
                }
            }
            Action::MenuLike => {
                if self.menu.as_ref().is_some_and(|m| m.saving) {
                    if let Some(id) = self.menu.as_ref().and_then(MenuState::track).map(|t| t.id.clone()) {
                        self.toggle_like(id);
                    }
                } else if let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take() {
                    self.toggle_like(track.id);
                }
            }
            Action::MenuRadio => {
                if self.capabilities().radio
                    && let Some(menu) = self.menu.take()
                {
                    match menu.target {
                        MenuTarget::Track(track) => {
                            let seed = track.id.clone();
                            let name = track.title.clone();
                            self.request(|s, t| async move { Msg::RadioLoaded(t, Some(track), name, s.radio(&seed).await) });
                        }
                        MenuTarget::Card { card, .. } if !is_liked_playlist(&card.id) => {
                            let seed = card.id.clone();
                            let name = card.title.clone();
                            self.request(|s, t| async move { Msg::RadioLoaded(t, None, name, s.radio(&seed).await) });
                        }
                        _ => {}
                    }
                }
            }
            Action::MenuRelated => {
                if self.capabilities().related
                    && let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take()
                {
                    self.open_related(track);
                }
            }
            Action::PageRadio => {
                if !self.capabilities().radio {
                    return;
                }
                if let Some(r) = self.top().related.as_ref() {
                    let track = r.seed.clone();
                    let seed = track.id.clone();
                    let name = track.title.clone();
                    self.request(|s, t| async move { Msg::RadioLoaded(t, Some(track), name, s.radio(&seed).await) });
                } else if let Some(c) = self.top().collection.as_ref()
                    && !is_liked_playlist(&c.card.id)
                {
                    let seed = c.card.id.clone();
                    let name = match &c.page.load {
                        Load::Ready(p) if !p.info.title.is_empty() => p.info.title.clone(),
                        _ => c.card.title.clone(),
                    };
                    self.request(|s, t| async move { Msg::RadioLoaded(t, None, name, s.radio(&seed).await) });
                }
            }
            Action::HomeChip(token) => {
                let next = if self.home_chip.as_deref() == Some(token.as_str()) { None } else { Some(token) };
                self.home_chip = next;
                self.turn(Turn::Inner);
                self.top_mut().scroll = 0.0;
                self.show_from_top();
                self.load_home();
            }
            Action::MenuBlockTrack => {
                if let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take() {
                    if self.prefs.blocklist.is_track_id_blocked(&track.id) {
                        self.prefs.blocklist.unblock_track(&track.id);
                        self.save();
                        let msg = self.catalog.get("toast-unblocked");
                        self.toast(&msg);
                    } else if self.prefs.blocklist.block_track(&track) {
                        self.save();
                        self.enforce_blocklist_on_queue();
                        let msg = self.catalog.get("toast-track-blocked");
                        self.set_toast_with(msg, None, Some(UndoBlock::Track(track.id)));
                    }
                }
            }
            Action::MenuBlockArtist => {
                if let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take()
                    && let Some(artist) = track.artists.into_iter().find(|a| a.id.is_some())
                    && let Some(id) = artist.id
                {
                    if self.prefs.blocklist.is_artist_blocked(&id) {
                        self.prefs.blocklist.unblock_artist(&id);
                        self.save();
                        let msg = self.catalog.get("toast-unblocked");
                        self.toast(&msg);
                    } else if self.prefs.blocklist.block_artist(id.clone(), artist.name) {
                        self.save();
                        self.enforce_blocklist_on_queue();
                        let msg = self.catalog.get("toast-artist-blocked");
                        self.set_toast_with(msg, None, Some(UndoBlock::Artist(id)));
                    }
                }
            }
            Action::BlockPageArtist => {
                let info = self.top().collection.as_ref().and_then(|c| {
                    (c.card.id.kind == Kind::Artist).then(|| {
                        let name = match &c.page.load {
                            Load::Ready(p) if !p.info.title.is_empty() => p.info.title.clone(),
                            _ => c.card.title.clone(),
                        };
                        (c.card.id.clone(), name)
                    })
                });
                if let Some((id, name)) = info {
                    if self.prefs.blocklist.is_artist_blocked(&id) {
                        self.prefs.blocklist.unblock_artist(&id);
                        self.save();
                        let msg = self.catalog.get("toast-unblocked");
                        self.toast(&msg);
                    } else if self.prefs.blocklist.block_artist(id.clone(), name) {
                        self.save();
                        self.enforce_blocklist_on_queue();
                        let msg = self.catalog.get("toast-artist-blocked");
                        self.set_toast_with(msg, None, Some(UndoBlock::Artist(id)));
                    }
                }
            }
            Action::ChoosePlaylist => {
                if self.capabilities().edit_playlists {
                    let seq = self.request(|s, t| async move { Msg::Playlists(t, s.library(LibrarySection::Playlists, None).await) });
                    if let (Some(menu), Some(seq)) = (&mut self.menu, seq) {
                        menu.picking = true;
                        menu.playlist_query.clear();
                        menu.playlists = Slot { seq, load: Load::Loading };
                    }
                    if let Some(track) = self.menu.as_ref().and_then(MenuState::track).map(|t| t.id.clone()) {
                        self.request(|s, t| async move {
                            let result = s.playlists_with(&track).await;
                            Msg::PlaylistsWith(t, track, result)
                        });
                    }
                }
            }
            Action::FilterPlaylists(query) => {
                if let Some(menu) = &mut self.menu {
                    menu.playlist_query = query;
                }
            }
            Action::AddTo(key) => {
                if let Some(card) = self.cards.get(key).cloned() {
                    let action = self.menu.as_mut().and_then(|menu| {
                        let MenuTarget::Track(track) = &menu.target else { return None };
                        // Меню не закрываем: повторное нажатие убирает трек из плейлиста, новое — добавляет.
                        let removed = menu.inside.remove(&card.id);
                        if !removed {
                            menu.inside.insert(card.id.clone());
                        }
                        Some((track.id.clone(), removed))
                    });
                    if let Some((track, removed)) = action {
                        if removed {
                            self.request(|s, t| async move {
                                let result = s.remove_from_playlist(&card.id, &track).await;
                                Msg::Removed(t, card, track, result)
                            });
                        } else {
                            if let Some(service) = self.active.clone() {
                                let list = self.prefs.recent_playlists.entry(service).or_default();
                                let id_str = card.id.to_string();
                                list.retain(|x| x != &id_str);
                                list.insert(0, id_str);
                                list.truncate(10);
                                self.save();
                            }
                            self.request(|s, t| async move {
                                let result = s.add_to_playlist(&card.id, &track).await;
                                Msg::Added(t, card, track, result)
                            });
                        }
                    }
                }
            }
            Action::MenuRemove => {
                if let Some(MenuState { target: MenuTarget::Track(track), within: Some(playlist), .. }) = self.menu.take() {
                    self.request(|s, t| async move {
                        let result = s.remove_from_playlist(&playlist.id, &track.id).await;
                        Msg::Removed(t, playlist, track.id, result)
                    });
                }
            }
            Action::MenuPlayCard => {
                if let Some(MenuState { target: MenuTarget::Card { key, .. }, .. }) = self.menu.take() {
                    self.act(Action::PlayCard(key));
                }
            }
            Action::MenuTogglePin => {
                if let Some(MenuState { target: MenuTarget::Card { card, .. }, .. }) = self.menu.take() {
                    self.toggle_pin(card);
                }
            }
            Action::MenuMovePin(delta) => {
                if let Some(MenuState { target: MenuTarget::Card { card, .. }, .. }) = self.menu.take() {
                    self.move_pin(&card.id, delta);
                }
            }
            Action::Pin => {
                let Some(CollectionState { card, page: Slot { load: Load::Ready(page), .. }, .. }) = self.top().collection.as_deref() else {
                    return;
                };
                // Со страницы название точнее, но обложка есть не всегда.
                let mut pin = Collection { id: card.id.clone(), ..page.info.clone() };
                if pin.artwork.0.is_empty() {
                    pin.artwork = card.artwork.clone();
                }
                self.toggle_pin(pin);
            }
            Action::FocusFind => {
                self.find_focus += 1;
            }
            Action::Find(query) => match self.top().screen {
                Screen::Collection => {
                    if let Some(state) = &mut self.top_mut().collection {
                        state.query = query;
                    }
                }
                Screen::Library => {
                    if let Some(q) = self.library_query.get_mut(self.library_tab) {
                        *q = query;
                    }
                }
                _ => {}
            },
            Action::SortMenuOpen { x, y } => {
                self.menu = None;
                self.columns_menu = None;
                self.sort_menu = if self.sort_menu.is_some() { None } else { Some((x, y)) };
            }
            Action::SortMenuClose => {
                self.sort_menu = None;
            }
            Action::ColumnsMenuOpen { x, y } => {
                self.menu = None;
                self.sort_menu = None;
                self.columns_menu = if self.columns_menu.is_some() { None } else { Some((x, y)) };
            }
            Action::ColumnsMenuClose => {
                self.columns_menu = None;
            }
            Action::ColumnToggle(col) => {
                if self.prefs.track_columns.toggle(col) {
                    self.save();
                }
            }
            Action::ColumnsSaveWidths(widths) => {
                self.prefs.track_columns.set_widths(widths);
                self.save();
            }
            Action::ColumnsReset => {
                self.prefs.track_columns = prefs::TrackColumnsPref::default();
                self.columns_menu = None;
                self.save();
            }
            Action::Sort(key) => {
                self.sort_menu = None;
                self.columns_menu = None;
                let next_track_sort = |cur: Sort, key: SortKey| -> Sort {
                    if key == SortKey::Listed {
                        Sort { key, reversed: cur.key == SortKey::Listed && !cur.reversed }
                    } else if cur.key != key {
                        Sort { key, reversed: false }
                    } else if !cur.reversed {
                        Sort { key, reversed: true }
                    } else {
                        Sort::default()
                    }
                };
                match self.top().screen {
                    Screen::Collection => {
                        let Some(state) = &mut self.top_mut().collection else { return };
                        state.sort = next_track_sort(state.sort, key);
                        let (id, sort) = (state.card.id.to_string(), state.sort);
                        if sort == Sort::default() {
                            self.prefs.sorts.remove(&id);
                        } else {
                            self.prefs.sorts.insert(id, sort);
                        }
                        self.save();
                    }
                    Screen::Library => {
                        let tab = self.library_tab;
                        if tab == 3 {
                            self.library_tracks_sort = next_track_sort(self.library_tracks_sort, key);
                        } else if tab < 3 {
                            let ckey = match key {
                                SortKey::Title => CollectionSortKey::Title,
                                SortKey::Artist => CollectionSortKey::Subtitle,
                                _ => CollectionSortKey::Listed,
                            };
                            let cur = self.library_sort[tab];
                            self.library_sort[tab] = CollectionSort { key: ckey, reversed: cur.key == ckey && !cur.reversed };
                        }
                    }
                    _ => {}
                }
            }
            Action::Link { place, to } => self.follow(place, to),
            Action::ToastAct(fix) => {
                self.toast = None;
                match fix {
                    ErrorFix::Retry => self.session.send(Command::Play),
                    _ => self.fix(fix),
                }
            }
            Action::ToastUndo => {
                if let Some(undo) = self.toast.take().and_then(|t| t.undo) {
                    match undo {
                        UndoBlock::Track(id) => {
                            self.prefs.blocklist.unblock_track(&id);
                        }
                        UndoBlock::Artist(id) => {
                            self.prefs.blocklist.unblock_artist(&id);
                        }
                    }
                    self.save();
                    self.sync_top();
                }
            }
            action => self.act_downloads(action),
        }
    }

    fn upcoming_uid(&self, index: i32) -> Option<u64> {
        self.player.upcoming.get(usize::try_from(index).ok()?).map(|i| i.uid)
    }

    fn duration(&self) -> Option<u64> {
        self.player.duration_ms.or_else(|| self.current_track()?.duration_ms)
    }

    fn fix(&mut self, fix: ErrorFix) {
        match fix {
            ErrorFix::Retry => self.retry(),
            ErrorFix::Login | ErrorFix::Update => {
                if let Some(id) = self.active.clone().or_else(|| self.failed_switch.as_ref().map(|f| f.0.clone())) {
                    self.start_login(&id);
                }
            }
            ErrorFix::Settings => self.go(Screen::Settings),
            ErrorFix::Back => self.back(),
            ErrorFix::None => {}
        }
    }

    /// Повторить то, что не получилось на текущем экране.
    fn retry(&mut self) {
        if self.active.is_none()
            && let Some((id, _)) = self.failed_switch.take()
        {
            self.asked = Some(id.clone());
            self.session.send(Command::Switch(id));
            return;
        }
        if let Some(id) = self.active.clone()
            && matches!(self.auth.get(id.as_str()), Some(Auth::Failed(_)))
        {
            self.restore(&id);
            self.sync_active();
            return;
        }
        match self.top().screen {
            Screen::Home => self.fetch_home(),
            Screen::Search => self.run_search(),
            Screen::Library => self.load_library(),
            Screen::Collection => {
                if let Some(seed) = self.top().related.as_ref().map(|r| r.seed.id.clone()) {
                    let seq = self.request_related(seed, false);
                    if let (Some(r), Some(seq)) = (&mut self.top_mut().related, seq) {
                        r.shelves = Slot { seq, load: Load::Loading };
                        (r.refresh, r.late) = (None, Late::default());
                    }
                    return;
                }
                let Some(card) = self.top().collection.as_ref().map(|c| c.card.clone()) else {
                    return;
                };
                let seq = self.request_collection(card);
                if let (Some(c), Some(seq)) = (&mut self.top_mut().collection, seq) {
                    c.page = Slot { seq, load: Load::Loading };
                    (c.refresh, c.more, c.remembered, c.late) = (None, None, false, Late::default());
                }
            }
            _ => {}
        }
    }

    fn remember_last(&mut self) {
        if let (Some(service), Some(item)) = (&self.player.service, &self.player.current) {
            self.prefs.last.insert(service.clone(), (item.track.title.clone(), self.player.position_now()));
        }
    }

    pub fn save(&self) {
        if let Some(dir) = &self.data {
            let (dir, prefs) = (dir.clone(), self.prefs.clone());
            self.runtime.spawn_blocking(move || prefs.save(&dir));
        }
    }

    /// Только то, что меняется по ходу игры: зовётся по таймеру.
    pub fn position(&self) -> PositionModel {
        let position = if self.player.current.is_some() { self.player.position_now() } else { 0 };
        let progress = self.duration().filter(|&d| d > 0).map_or(0.0, |d| (position as f64 / d as f64) as f32);
        let shift = i64::from(self.lyrics_shift());
        let lyrics_time_ms = (position as i64 - shift).clamp(0, i32::MAX as i64) as i32;
        let line = match &self.lyrics.load {
            Load::Ready(Some(lyrics)) if !lyrics.lines.is_empty() && lyrics.lines.iter().all(|l| l.at_ms.is_some()) => {
                let target = position as i64 - shift;
                if target < 0 {
                    -1
                } else {
                    let target = target as u64;
                    let idx = lyrics.lines.partition_point(|l| l.at_ms.unwrap_or(u64::MAX) <= target);
                    idx.checked_sub(1).map_or(-1, |i| i as i32)
                }
            }
            _ => -1,
        };
        PositionModel { progress: progress.min(1.0), position: crate::text::clock(position), line, lyrics_time_ms }
    }

    /// Нужен ли таймер позиции.
    pub fn moving(&self) -> bool {
        self.player.playing && !self.player.buffering && self.player.current.is_some()
    }

    fn failure(error: &Error) -> model::Failure {
        model::Failure { kind: errors::kind(error), fix: errors::fix(error), detail: errors::detail(error) }
    }

    fn maybe_auto_check_update(&mut self) {
        if self.data.is_none() {
            return;
        }
        let now = crate::updater::unix_now();
        if !crate::updater::should_auto_check(self.prefs.auto_update, self.prefs.last_update_check, now) {
            return;
        }
        self.update.phase = UpdatePhase::Checking { manual: false };
        let handle = self.spawn(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            Msg::UpdateChecked(false, crate::updater::check_latest().await)
        });
        self.update.task = Some(handle);
    }

    fn start_update_check(&mut self, manual: bool) {
        if matches!(self.update.phase, UpdatePhase::Checking { .. } | UpdatePhase::Downloading { .. } | UpdatePhase::ReadyToRestart { .. }) {
            return;
        }
        if let Some(prev) = self.update.task.take() {
            prev.abort();
        }
        self.update.phase = UpdatePhase::Checking { manual };
        let handle = self.spawn(async move { Msg::UpdateChecked(manual, crate::updater::check_latest().await) });
        self.update.task = Some(handle);
    }

    fn on_update_checked(&mut self, manual: bool, result: std::result::Result<crate::updater::CheckOutcome, String>) {
        self.update.task = None;
        match result {
            Ok(crate::updater::CheckOutcome::UpToDate) => {
                self.prefs.last_update_check = crate::updater::unix_now();
                self.save();
                self.update.phase = if manual { UpdatePhase::UpToDate } else { UpdatePhase::Idle };
            }
            Ok(crate::updater::CheckOutcome::Available(release)) => {
                self.prefs.last_update_check = crate::updater::unix_now();
                self.save();
                self.update.phase = UpdatePhase::Available(release);
            }
            Err(message) => {
                if manual {
                    self.update.phase = UpdatePhase::Failed { message, release: None };
                } else {
                    tracing::debug!("фоновая проверка обновлений не удалась: {message}");
                    self.update.phase = UpdatePhase::Idle;
                }
            }
        }
    }

    fn update_release(&self) -> Option<crate::updater::ReleaseInfo> {
        match &self.update.phase {
            UpdatePhase::Available(r)
            | UpdatePhase::AndroidPrompted(r)
            | UpdatePhase::AndroidPermissionNeeded(r) => Some(r.clone()),
            UpdatePhase::Failed { release: Some(r), .. } => Some(r.clone()),
            _ => None,
        }
    }

    fn start_update_install(&mut self) {
        if matches!(self.update.phase, UpdatePhase::Downloading { .. } | UpdatePhase::ReadyToRestart { .. }) {
            return;
        }
        let Some(release) = self.update_release() else { return };
        if let Some(prev) = self.update.task.take() {
            prev.abort();
        }
        self.update.phase = UpdatePhase::Downloading { release: release.clone(), progress: 0 };
        let sink = self.sink.clone();
        let data = self.data.clone();
        let handle = self.runtime.spawn(async move {
            let progress_sink = sink.clone();
            let result = crate::updater::download_and_install(release, data, move |pct| {
                progress_sink(Msg::UpdateProgress(pct));
            })
            .await;
            sink(Msg::UpdateFinished(result));
        });
        self.update.task = Some(handle.abort_handle());
    }

    fn cancel_update_download(&mut self) {
        if let Some(handle) = self.update.task.take() {
            handle.abort();
        }
        if let UpdatePhase::Downloading { release, .. } = std::mem::take(&mut self.update.phase) {
            self.update.phase = UpdatePhase::Available(release);
        }
    }

    fn on_update_finished(&mut self, result: std::result::Result<crate::updater::InstallOutcome, String>) {
        self.update.task = None;
        let current = match std::mem::take(&mut self.update.phase) {
            UpdatePhase::Downloading { release, .. } => Some(release),
            other => {
                self.update.phase = other;
                return;
            }
        };
        match result {
            Ok(crate::updater::InstallOutcome::ReadyToRestart(path)) => {
                let version = current.map(|r| r.version).unwrap_or_default();
                self.update.phase = UpdatePhase::ReadyToRestart { version, path };
            }
            Ok(crate::updater::InstallOutcome::AndroidPrompted) => {
                if let Some(release) = current {
                    self.update.phase = UpdatePhase::AndroidPrompted(release);
                }
            }
            Ok(crate::updater::InstallOutcome::AndroidPermissionNeeded) => {
                if let Some(release) = current {
                    self.update.phase = UpdatePhase::AndroidPermissionNeeded(release);
                }
            }
            Err(message) => {
                self.update.phase = UpdatePhase::Failed { message, release: current };
            }
        }
    }

    fn skip_update(&mut self) {
        if let Some(release) = self.update_release() {
            self.prefs.skipped_version = Some(release.version);
            self.save();
        }
    }

    fn restart_for_update(&mut self) {
        if let UpdatePhase::ReadyToRestart { path, .. } = &self.update.phase {
            crate::updater::schedule_relaunch(path.clone());
            crate::bind::quit_app();
        }
    }

    fn on_android_update_result(&mut self, status: i32, message: String) {
        let release = self.update_release();
        match status {
            0 => {
                self.update.phase = UpdatePhase::UpToDate;
            }
            1 => {
                if let Some(r) = release {
                    self.update.phase = UpdatePhase::Available(r);
                }
            }
            _ => {
                self.update.phase = UpdatePhase::Failed { message, release };
            }
        }
    }
}

const SECTIONS: [LibrarySection; 4] = [LibrarySection::Playlists, LibrarySection::Albums, LibrarySection::Artists, LibrarySection::Tracks];

fn collections(page: LibraryPage) -> Vec<Collection> {
    match page {
        LibraryPage::Collections(p) => p.items,
        LibraryPage::Tracks(_) => Vec::new(),
    }
}
