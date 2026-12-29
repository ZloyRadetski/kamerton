//! Тонкий контроллер: состояние сессии и ответы сервисов → модель интерфейса,
//! действия пользователя → команды и вызовы сервиса. Slint здесь не нужен.

mod build;
mod login;
pub mod model;
mod prefs;
#[cfg(test)]
mod tests;

use crate::i18n::{Catalog, Language};
use crate::lyrics::timed;
use crate::{
    covers::Registry,
    errors,
    ui::{ErrorFix, Screen},
};
use kamerton_core::{
    arrange::{CollectionSort, CollectionSortKey, Sort, SortKey, fold, matches},
    blocklist::{filter_autoplay, filter_shelves},
    AuthState, Capabilities, Collection, CollectionPage, Command, Error, HomeChip, HomeFeed, Kind, LibraryPage, LibrarySection,
    LoginProgress, LoginStep, Lyrics, MediaId, Page, PlayerState, Repeat, Result, SearchResults, Service, SessionHandle, Shelf, Track,
};
use model::PositionModel;
pub use prefs::{CloseAction, Prefs};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{runtime::Handle, task::AbortHandle};

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);
const TOAST_TIME: Duration = Duration::from_millis(2200);
const ERROR_TOAST_TIME: Duration = Duration::from_secs(5);
const CONFIRM_TIME: Duration = Duration::from_secs(4);
const RECENT_LIMIT: usize = 8;
const WIDE_FROM: f32 = 720.0;
const SIDE_FROM: f32 = 1080.0;
/// Специальный идентификатор виртуального плейлиста «Любимые треки».
pub(crate) const LIKED_RAW: &str = "__kamerton_liked__";

pub(crate) fn is_liked_playlist(id: &MediaId) -> bool {
    id.kind == Kind::Playlist && id.raw == LIKED_RAW
}

/// Открыть коллекцию или виртуальный плейлист «Любимые треки».
async fn open_collection(service: Arc<dyn Service>, card: Collection) -> Result<CollectionPage> {
    if is_liked_playlist(&card.id) {
        match service.library(LibrarySection::Tracks, None).await? {
            LibraryPage::Tracks(page) => Ok(CollectionPage { info: card, tracks: page.items, next: page.next, shelves: Vec::new() }),
            LibraryPage::Collections(_) => Err(Error::ServiceChanged("вместо треков пришло другое".into())),
        }
    } else {
        service.open(&card.id).await
    }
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
    Toggle,
    Next,
    Previous,
    Seek(f32),
    SeekBy(i32),
    Like,
    Shuffle,
    Repeat,
    Volume(f32),
    LyricLine(i32),
    Select(String),
    Connect(String),
    Logout(String),
    ToggleTint,
    ToggleWords,
    ToggleNetease,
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
    MenuPlayCard,
    MenuTogglePin,
    MenuMovePin(i32),
    /// Закрепить открытую страницу или открепить.
    Pin,
    /// Перевести фокус в поле поиска внутри списка или библиотеки.
    FocusFind,
    /// Поиск внутри открытого списка.
    Find(String),
    /// Порядок списка; повторный выбор переворачивает.
    Sort(SortKey),
    SortMenuOpen { x: f32, y: f32 },
    SortMenuClose,
    /// Страница альбома или исполнителя трека.
    Link { place: Place, to: LinkTo },
    ToastAct(ErrorFix),
    ToastUndo,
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
    Home(Ticket, bool, Result<HomeFeed>),
    RelatedLoaded(Ticket, Result<Vec<Shelf>>),
    SearchDue(Ticket),
    Found(Ticket, Result<SearchResults>),
    Opened(Ticket, Result<CollectionPage>),
    More(Ticket, Result<Page<Track>>),
    Fed(Ticket, Result<Page<Track>>),
    PlayNow(Ticket, Result<CollectionPage>),
    LibraryLoaded(Ticket, usize, Result<LibraryPage>),
    Sidebar(Ticket, Result<LibraryPage>),
    Playlists(Ticket, Result<LibraryPage>),
    Liked(Ticket, MediaId, Result<bool>),
    LikesBatch(Ticket, Vec<MediaId>, Result<Vec<bool>>),
    LikeSaved(Ticket, MediaId, bool, Result<()>),
    Lyrics(Ticket, Result<Option<Lyrics>>),
    Added(Ticket, String, Result<()>),
    RadioLoaded(Ticket, Option<Track>, String, Result<Vec<Track>>),
    AutoplayLoaded(Ticket, Result<Vec<Track>>),
    LoginStarted(u64, Result<LoginStep>),
    LoginAnswer(u64, u64, Result<LoginProgress>),
    FilePicked(u64, Option<PathBuf>),
    LoggedOut(String, Result<()>),
    ToastExpired(u64),
    ConfirmExpired(u64),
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

/// Где искать текст, если сам сервис его не дал. Второе — можно ли спрашивать NetEase.
pub type LyricsFinder = Arc<dyn Fn(Track, bool) -> std::pin::Pin<Box<dyn Future<Output = Result<Option<Lyrics>>> + Send>> + Send + Sync>;

/// Окно выбора файла. `None` — на платформе его нет, путь вписывают руками.
pub type FilePicker = Arc<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = Option<PathBuf>> + Send>> + Send + Sync>;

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
    order: Vec<usize>,
    shown: Vec<usize>,
}

struct CollectionState {
    card: Collection,
    page: Slot<CollectionPage>,
    more: Option<u64>,
    /// Продолжение так и не загрузилось.
    cut: bool,
    /// Трек, со ссылки которого открыли альбом.
    focus: Option<MediaId>,
    /// Поиск внутри списка.
    query: String,
    sort: Sort,
    cache: Option<ArrangedCache>,
}

impl CollectionState {
    /// Обновить кэш порядка и фильтра только если изменились треки, сортировка или запрос.
    pub(crate) fn ensure_arranged(&mut self) {
        let Load::Ready(page) = &self.page.load else {
            self.cache = None;
            return;
        };
        let len = page.tracks.len();
        if self.cache.as_ref().is_some_and(|c| c.len == len && c.sort == self.sort && c.query == self.query) {
            return;
        }
        let order = self.sort.order(&page.tracks);
        let query = fold(&self.query);
        let shown: Vec<usize> = if query.is_empty() {
            (0..order.len()).collect()
        } else {
            (0..order.len()).filter(|&pos| matches(&page.tracks[order[pos]], &query)).collect()
        };
        self.cache = Some(ArrangedCache { len, sort: self.sort, query: self.query.clone(), order, shown });
    }

    /// Порядок всех треков и номера видимых в нём (для запуска воспроизведения).
    fn arranged(&mut self) -> (Vec<Track>, Vec<usize>) {
        self.ensure_arranged();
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

/// Остаток списка, который уже играет: догружается прямо в очередь, даже если страницу закрыли.
struct Feed {
    source: Source,
    seq: u64,
}

/// Сколько раз повторять запрос продолжения и сколько ждать между попытками, если сервис не сказал сам.
const MORE_TRIES: u32 = 8;
const MORE_WAIT: Duration = Duration::from_secs(2);

/// Сначала спрашиваем сам сервис. Нет текста или он без времени строк — ищем в общей базе.
async fn find_lyrics(service: Arc<dyn Service>, finder: Option<LyricsFinder>, netease: bool, track: Track) -> Result<Option<Lyrics>> {
    let own = if service.info().capabilities.lyrics { service.lyrics(&track).await } else { Ok(None) };
    match (&own, finder) {
        (Ok(Some(lyrics)), _) if timed(lyrics) => own,
        (_, None) => own,
        (Ok(Some(plain)), Some(find)) if !plain.lines.is_empty() => match find(track, netease).await {
            Ok(Some(better)) if timed(&better) => Ok(Some(better)),
            _ => own,
        },
        (_, Some(find)) => find(track, netease).await,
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
}

struct Entry {
    screen: Screen,
    scroll: f32,
    /// Открыт из плеера: «назад» вернёт в него.
    from_player: bool,
    collection: Option<Box<CollectionState>>,
    related: Option<Box<RelatedState>>,
    shelf: Option<Box<Shelf>>,
}

impl Entry {
    fn new(screen: Screen) -> Self {
        Self { screen, scroll: 0.0, from_player: false, collection: None, related: None, shelf: None }
    }
}

#[derive(Default)]
struct HomeState {
    shelves: Vec<Shelf>,
    next: Option<String>,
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
    playlist_query: String,
    playlists: Slot<Vec<Collection>>,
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
    search_focus: i32,
    find_focus: i32,

    home: Slot<HomeState>,
    home_chips: Vec<HomeChip>,
    home_chip: Option<String>,
    home_more: Option<u64>,
    search: SearchState,
    library: [Slot<LibraryState>; 4],
    library_more: Option<u64>,
    library_tab: usize,
    library_query: [String; 4],
    library_sort: [CollectionSort; 3],
    library_tracks_sort: Sort,
    sidebar: Slot<Vec<Collection>>,
    likes: HashMap<MediaId, Like>,
    lyrics_of: Option<MediaId>,
    lyrics: Slot<Option<Lyrics>>,
    menu: Option<MenuState>,
    sort_menu: Option<(f32, f32)>,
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
        let prefs = data.as_deref().map(Prefs::load).unwrap_or_default();
        let catalog = Catalog::new(prefs.language.resolve());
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
            search_focus: 0,
            find_focus: 0,
            home: Slot::default(),
            home_chips: Vec::new(),
            home_chip: None,
            home_more: None,
            search: SearchState::default(),
            library: Default::default(),
            library_more: None,
            library_tab: 0,
            library_query: Default::default(),
            library_sort: Default::default(),
            library_tracks_sort: Sort::default(),
            sidebar: Slot::default(),
            likes: HashMap::new(),
            lyrics_of: None,
            lyrics: Slot::default(),
            menu: None,
            sort_menu: None,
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
        }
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
        let ids: Vec<&'static str> = self.auth.keys().copied().collect();
        for id in ids {
            self.restore(id);
        }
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

    fn capabilities(&self) -> Capabilities {
        self.service().map(|s| s.info().capabilities).unwrap_or_default()
    }

    /// Запрос к активному сервису с номером, по которому отсеются опоздавшие ответы.
    fn request<F, Fut>(&mut self, task: F) -> Option<u64>
    where
        F: FnOnce(Arc<dyn Service>, Ticket) -> Fut,
        Fut: Future<Output = Msg> + Send + 'static,
    {
        let service = self.service()?;
        let seq = self.next_seq();
        let ticket = Ticket { service: service.info().id.to_owned(), seq };
        self.spawn(task(service, ticket));
        Some(seq)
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
            Msg::State(state) => return self.on_state(*state),
            Msg::Ui(action) => self.act(action),
            Msg::Restored(id, result) => self.on_restored(&id, result),
            Msg::Home(t, more, result) => self.on_home(t, more, result),
            Msg::RelatedLoaded(t, result) => {
                if self.current_ticket(&t)
                    && let Some(r) = self.stack.iter_mut().filter_map(|e| e.related.as_mut()).find(|r| r.shelves.seq == t.seq)
                {
                    let tracks: Vec<Track> = result
                        .as_ref()
                        .ok()
                        .map(|shelves| shelves.iter().flat_map(|s| s.tracks.iter().cloned()).collect())
                        .unwrap_or_default();
                    r.shelves.accept(t.seq, result);
                    if !tracks.is_empty() {
                        self.check_likes(&tracks, false);
                    }
                }
            }
            Msg::SearchDue(t) => {
                if self.current_ticket(&t) && self.search.found.seq == t.seq {
                    self.run_search();
                }
            }
            Msg::Found(t, result) => {
                if self.current_ticket(&t) {
                    let tracks = result.as_ref().ok().map(|r| r.tracks.clone());
                    self.search.found.accept(t.seq, result);
                    if let Some(tracks) = tracks {
                        self.check_likes(&tracks, false);
                    }
                }
            }
            Msg::Opened(t, result) => {
                if self.current_ticket(&t)
                    && let Some(c) = self.stack.iter_mut().filter_map(|e| e.collection.as_mut()).find(|c| c.page.seq == t.seq)
                {
                    let liked_list = is_liked_playlist(&c.card.id);
                    let tracks = result.as_ref().ok().map(|p| p.tracks.clone());
                    c.page.accept(t.seq, result);
                    if let Some(tracks) = tracks {
                        self.check_likes(&tracks, liked_list);
                    }
                    self.fill_collections();
                    if self.top().collection.as_ref().is_some_and(|c| c.page.seq == t.seq) {
                        self.show_focus();
                    }
                }
            }
            Msg::More(t, result) => self.on_more(t, result),
            Msg::Fed(t, result) => self.on_fed(t, result),
            Msg::PlayNow(t, result) => {
                if self.current_ticket(&t) && self.play_request == t.seq {
                    match result {
                        Ok(page) => {
                            let source = if is_liked_playlist(&page.info.id) {
                                Source::Liked
                            } else {
                                Source::Collection(page.info.id)
                            };
                            let rest = page.next.map(|next| (source, next));
                            let from = self.starting.take();
                            let had_any = !page.tracks.is_empty();
                            let tracks: Vec<Track> =
                                page.tracks.into_iter().filter(|t| !self.prefs.blocklist.is_track_blocked(t)).collect();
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
                if self.current_ticket(&t) {
                    self.lyrics.accept(t.seq, result);
                }
            }
            Msg::Added(t, title, result) => {
                if self.current_ticket(&t) {
                    match result {
                        Ok(()) => {
                            let text = self.catalog.fmt("toast-added-playlist", &[("title", &title)]);
                            self.toast(&text);
                        }
                        Err(error) => self.toast_error(error),
                    }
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
                                let title = format!("{}: {}", self.catalog.get("action-radio"), name);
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
                        for item in &self.player.upcoming {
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
        }
        true
    }

    /// Возвращает `false`, если обновилась только позиция трека и полная пересборка модели не нужна.
    fn on_state(&mut self, state: PlayerState) -> bool {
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
            && state.upcoming.len() == self.player.upcoming.len()
            && state.upcoming.iter().zip(&self.player.upcoming).all(|(a, b)| a.uid == b.uid);
        if same_shape && self.top().screen != Screen::Settings {
            self.player = state;
            self.remember_last();
            return false;
        }
        if state.service != self.player.service {
            self.asked = None;
            self.failed_switch = None;
        }
        let notice = state.notice.clone().filter(|n| n.seq > self.notice);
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
    }

    fn sync_active(&mut self) {
        let target = self.player.service.clone().filter(|id| matches!(self.auth.get(id.as_str()), Some(Auth::In { .. } | Auth::Failed(_))));
        if target != self.active {
            self.active = target;
            self.reset_data();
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

    fn reset_data(&mut self) {
        self.home = Slot::default();
        self.home_chips.clear();
        self.home_chip = None;
        self.home_more = None;
        self.search = SearchState { set_query: self.search.set_query + 1, ..SearchState::default() };
        self.library = Default::default();
        self.library_more = None;
        self.library_query = Default::default();
        self.library_sort = Default::default();
        self.library_tracks_sort = Sort::default();
        self.sidebar = Slot::default();
        self.likes.clear();
        self.lyrics_of = None;
        self.lyrics = Slot::default();
        self.menu = None;
        self.sort_menu = None;
        self.visible.clear();
        self.visible.shrink_to_fit();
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
            Screen::Library if self.library[self.library_tab].idle() => self.load_library(),
            _ => {}
        }
    }

    fn load_home(&mut self) {
        self.home.load = Load::Loading;
        self.home_more = None;
        let chip = self.home_chip.clone();
        self.home.seq = self
            .request(|s, t| async move { Msg::Home(t, false, s.home_feed(chip.as_deref(), None).await) })
            .unwrap_or_default();
    }

    fn on_home(&mut self, t: Ticket, more: bool, result: Result<HomeFeed>) {
        if !self.current_ticket(&t) {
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
                    if self.home_chip.is_none() && !feed.chips.is_empty() {
                        self.home_chips = feed.chips;
                    }
                    self.home.load = Load::Ready(HomeState { shelves: feed.shelves, next: feed.next });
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

    fn load_library(&mut self) {
        let tab = self.library_tab;
        let section = SECTIONS[tab];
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
                self.home_more = self.request(|s, t| async move { Msg::Home(t, true, s.home_feed(chip.as_deref(), Some(&next)).await) });
            }
            Screen::Library => {
                let tab = self.library_tab;
                let Load::Ready(state) = &self.library[tab].load else {
                    return;
                };
                let Some(next) = state.next.clone() else {
                    return;
                };
                if self.library_more.is_some() {
                    return;
                }
                let section = SECTIONS[tab];
                self.library_more = self.request(|s, t| async move { Msg::LibraryLoaded(t, tab, s.library(section, Some(&next)).await) });
            }
            Screen::Collection => {
                self.fill_collections();
            }
            _ => {}
        }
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
            let (Some(next), None) = (page.next.clone(), c.more) else {
                continue;
            };
            let source = if is_liked_playlist(&page.info.id) { Source::Liked } else { Source::Collection(page.info.id.clone()) };
            let seq = self.request(|s, t| async move { Msg::More(t, more_tracks(s, source, next).await) });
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

    fn on_more(&mut self, t: Ticket, result: Result<Page<Track>>) {
        if !self.current_ticket(&t) {
            return;
        }
        let Some(c) = self.stack.iter_mut().filter_map(|e| e.collection.as_mut()).find(|c| c.more == Some(t.seq)) else {
            return;
        };
        c.more = None;
        let liked_list = is_liked_playlist(&c.card.id);
        let Load::Ready(page) = &mut c.page.load else {
            return;
        };
        let mut added = Vec::new();
        match result {
            Ok(more) => {
                added = more.items.clone();
                page.tracks.extend(more.items);
                page.next = more.next;
            }
            Err(error) => {
                page.next = None;
                c.cut = true;
                self.toast_error(error);
            }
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
        let card = |id, title, artwork| Collection { id, title, subtitle: String::new(), track_count: None, artwork, url: None };
        match to {
            LinkTo::Album => {
                let Some(id) = track.album_id else { return };
                self.open(card(id, track.album.unwrap_or_default(), track.artwork));
                if let Some(state) = &mut self.top_mut().collection {
                    state.focus = Some(track.id);
                }
            }
            LinkTo::Artist(n) => {
                let artist = match n {
                    Some(n) => track.artists.into_iter().nth(n),
                    None => track.artists.into_iter().find(|a| a.id.is_some()),
                };
                if let Some((id, name)) = artist.and_then(|a| Some((a.id?, a.name))) {
                    self.open(card(id, name, Default::default()));
                }
            }
        }
    }

    /// Прокрутить альбом к треку, с которого пришли.
    fn show_focus(&mut self) {
        // Высоты строк те же, что в `RowView`; сверху оставляем пару соседних треков.
        let header = if self.size.0 >= WIDE_FROM { 214.0 + 58.0 } else { 146.0 + 58.0 };
        let entry = self.top_mut();
        let Some(state) = &mut entry.collection else { return };
        let Some(focus) = state.focus.clone() else { return };
        state.ensure_arranged();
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
        let id = card.id.clone();
        let req_card = card.clone();
        let sort = self.prefs.sorts.get(&id.to_string()).copied().unwrap_or_default();
        let mut state = CollectionState {
            card,
            page: Slot { seq: 0, load: Load::Loading },
            more: None,
            cut: false,
            focus: None,
            query: String::new(),
            sort,
            cache: None,
        };
        state.page.seq = self.request(|s, t| async move { Msg::Opened(t, open_collection(s, req_card).await) }).unwrap_or_default();
        self.push(Screen::Collection, Some(Box::new(state)));
    }

    fn push(&mut self, screen: Screen, collection: Option<Box<CollectionState>>) {
        let from_player = self.player_open;
        self.player_open = false;
        self.menu = None;
        self.sort_menu = None;
        self.stack.push(Entry { screen, scroll: 0.0, from_player, collection, related: None, shelf: None });
        self.show_from_top();
    }

    fn open_related(&mut self, seed: Track) {
        let id = seed.id.clone();
        let seq = self.request(|s, t| async move { Msg::RelatedLoaded(t, s.related(&id).await) }).unwrap_or_default();
        let from_player = self.player_open;
        self.player_open = false;
        self.menu = None;
        self.sort_menu = None;
        self.stack.push(Entry {
            screen: Screen::Collection,
            scroll: 0.0,
            from_player,
            collection: None,
            related: Some(Box::new(RelatedState { seed, shelves: Slot { seq, load: Load::Loading } })),
            shelf: None,
        });
        self.show_from_top();
    }

    fn open_shelf(&mut self, index: i32) {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let Load::Ready(state) = &self.home.load else {
            return;
        };
        let shelves = filter_shelves(state.shelves.clone(), &self.prefs.blocklist);
        let Some(shelf) = shelves.into_iter().nth(index) else {
            return;
        };
        if shelf.is_empty() {
            return;
        }
        self.player_open = false;
        self.menu = None;
        self.sort_menu = None;
        self.stack.push(Entry {
            screen: Screen::Collection,
            scroll: 0.0,
            from_player: false,
            collection: None,
            related: None,
            shelf: Some(Box::new(shelf)),
        });
        self.show_from_top();
    }

    fn go(&mut self, screen: Screen) {
        self.menu = None;
        self.sort_menu = None;
        match screen {
            Screen::Queue | Screen::Devices => {
                if self.top().screen == screen {
                    self.player_open = false;
                } else {
                    self.push(screen, None);
                }
            }
            Screen::Home | Screen::Search | Screen::Library | Screen::Settings => {
                if screen == Screen::Library && self.service().is_some() && !self.capabilities().library {
                    return;
                }
                self.player_open = false;
                let was = self.top().screen;
                let scroll = if was == screen { 0.0 } else { self.stack.iter().find(|e| e.screen == screen).map_or(0.0, |e| e.scroll) };
                self.stack = vec![Entry { scroll, ..Entry::new(screen) }];
                if screen == Screen::Search && was != Screen::Search && self.size.0 >= WIDE_FROM {
                    self.search_focus += 1;
                }
                self.show_from_top();
                self.ensure_loaded();
            }
            _ => {}
        }
    }

    fn back(&mut self) {
        if self.close_prompt {
            self.close_prompt = false;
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
        } else if self.top().screen == Screen::Library && !self.library_query[self.library_tab].is_empty() {
            self.library_query[self.library_tab].clear();
        } else if self.stack.len() > 1 {
            let entry = self.stack.pop().expect("длина проверена");
            self.player_open = entry.from_player;
            self.show_from_top();
            self.ensure_loaded();
        } else if self.top().screen != Screen::Home {
            self.go(Screen::Home);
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
            Screen::Library if SECTIONS[self.library_tab] == LibrarySection::Tracks => match &self.library[self.library_tab].load {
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
        let tracks: Vec<Track> = self.library_tracks_sort.order(&state.tracks).into_iter().map(|i| state.tracks[i].clone()).collect();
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

    fn page_tracks(&mut self) -> Vec<Track> {
        if let Some(c) = self.top_mut().collection.as_mut() {
            return c.arranged().0;
        }
        if let Some(r) = self.top().related.as_ref()
            && let Load::Ready(shelves) = &r.shelves.load
        {
            return filter_shelves(shelves.clone(), &self.prefs.blocklist)
                .into_iter()
                .flat_map(|s| s.tracks)
                .collect();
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
        self.search.query = query;
        self.search.filter = 0;
        self.top_mut().scroll = 0.0;
        self.show_from_top();
        if self.search.query.trim().is_empty() {
            self.search.found = Slot::default();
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

    fn run_search(&mut self) {
        let query = self.search.query.trim().to_owned();
        if !matches!(self.search.found.load, Load::Ready(_)) {
            self.search.found.load = Load::Loading;
        }
        self.search.found.seq = self.request(|s, t| async move { Msg::Found(t, s.search(&query).await) }).unwrap_or_default();
    }

    fn current_track(&self) -> Option<&Track> {
        self.player.current.as_ref().map(|i| &i.track)
    }

    /// Текущий трек активного сервиса: спросить сердечко и текст.
    fn track_changed(&mut self) {
        let Some(track) = self.current_track().cloned() else {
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
            self.lyrics_of = Some(track.id.clone());
            self.lyrics = Slot::default();
            self.load_lyrics();
        }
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
        self.lyrics.load = Load::Loading;
        let (finder, netease) = (self.finder.clone(), self.prefs.netease);
        self.lyrics.seq = self.request(|s, t| async move { Msg::Lyrics(t, find_lyrics(s, finder, netease, track).await) }).unwrap_or_default();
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
            .or(self.player.current.as_ref())
            .map(|i| i.track.id.clone());
        let Some(seed) = seed else { return };
        if self.active.as_deref() != Some(seed.service.as_str()) || self.autoplay_seed.as_ref() == Some(&seed) {
            return;
        }
        self.autoplay_seed = Some(seed.clone());
        self.autoplay_req = self.request(|s, t| async move { Msg::AutoplayLoaded(t, s.radio(&seed).await) });
    }

    /// Убрать заблокированные треки из текущей очереди и пропустить играющий, если он попал под блокировку.
    fn enforce_blocklist_on_queue(&mut self) {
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
                    self.starting = self.service().map(|_| id);
                    self.play_request = self.request(|s, t| async move { Msg::PlayNow(t, open_collection(s, card).await) }).unwrap_or_default();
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
                        Screen::Library => Some(self.catalog.get("library-liked-title")),
                        _ => None,
                    };
                    let screen = self.top().screen;
                    // Из найденного играет весь список, начиная с выбранного трека.
                    let (tracks, index) = match screen {
                        Screen::Collection if self.top().collection.is_some() => {
                            let Some(state) = self.top_mut().collection.as_mut() else { return };
                            let (tracks, shown) = state.arranged();
                            let Some(&start) = shown.get(index) else { return };
                            (tracks, start)
                        }
                        Screen::Library if SECTIONS[self.library_tab] == LibrarySection::Tracks => {
                            let (tracks, shown) = self.library_tracks_arranged();
                            let Some(&start) = shown.get(index) else { return };
                            (tracks, start)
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
                    let from = self.page_id().or_else(|| {
                        (self.top().screen == Screen::Library && SECTIONS[self.library_tab] == LibrarySection::Tracks)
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
            Action::Menu { index, x, y } => {
                if let Some(track) = usize::try_from(index).ok().and_then(|i| self.visible.get(i)) {
                    self.menu = Some(MenuState {
                        target: MenuTarget::Track(track.clone()),
                        x,
                        y,
                        picking: false,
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
                        playlist_query: String::new(),
                        playlists: Slot::default(),
                    });
                }
            }
            Action::PlayAll { shuffle } => {
                let from = self.page_id();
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
                    self.run_search();
                    self.remember_query();
                }
            }
            Action::SearchFilter(filter) => {
                self.search.filter = filter;
                self.top_mut().scroll = 0.0;
                self.show_from_top();
            }
            Action::LibraryTab(tab) => {
                self.library_tab = usize::try_from(tab).unwrap_or(0).min(SECTIONS.len() - 1);
                self.library_more = None;
                self.sort_menu = None;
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
            Action::Shuffle => self.session.send(Command::SetShuffle(!self.player.shuffle)),
            Action::Repeat => self.session.send(Command::SetRepeat(match self.player.repeat {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            })),
            Action::Volume(volume) => self.session.send(Command::SetVolume(volume.clamp(0.0, 1.0))),
            Action::LyricLine(i) => {
                if let Load::Ready(Some(lyrics)) = &self.lyrics.load
                    && let Some(at) = usize::try_from(i).ok().and_then(|i| lyrics.lines.get(i)).and_then(|l| l.at_ms)
                {
                    self.session.send(Command::Seek(at));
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
            Action::ToggleTint => {
                self.prefs.tint = !self.prefs.tint;
                self.save();
            }
            Action::ToggleWords => {
                self.prefs.words = !self.prefs.words;
                self.save();
                self.load_lyrics();
            }
            Action::ToggleNetease => {
                self.prefs.netease = !self.prefs.netease;
                self.save();
                self.lyrics = Slot::default();
                self.load_lyrics();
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
                if let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take() {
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
                }
            }
            Action::FilterPlaylists(query) => {
                if let Some(menu) = &mut self.menu {
                    menu.playlist_query = query;
                }
            }
            Action::AddTo(key) => {
                if let Some(card) = self.cards.get(key).cloned()
                    && let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take()
                {
                    let playlist = card.id;
                    let title = card.title;
                    if let Some(service) = self.active.clone() {
                        let list = self.prefs.recent_playlists.entry(service).or_default();
                        let id_str = playlist.to_string();
                        list.retain(|x| x != &id_str);
                        list.insert(0, id_str);
                        list.truncate(10);
                        self.save();
                    }
                    let track = track.id;
                    self.request(|s, t| async move { Msg::Added(t, title, s.add_to_playlist(&playlist, &track).await) });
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
                    self.library_query[self.library_tab] = query;
                }
                _ => {}
            },
            Action::SortMenuOpen { x, y } => {
                self.menu = None;
                self.sort_menu = if self.sort_menu.is_some() { None } else { Some((x, y)) };
            }
            Action::SortMenuClose => {
                self.sort_menu = None;
            }
            Action::Sort(key) => {
                self.sort_menu = None;
                match self.top().screen {
                    Screen::Collection => {
                        let Some(state) = &mut self.top_mut().collection else { return };
                        state.sort = Sort { key, reversed: state.sort.key == key && !state.sort.reversed };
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
                            self.library_tracks_sort =
                                Sort { key, reversed: self.library_tracks_sort.key == key && !self.library_tracks_sort.reversed };
                        } else {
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
                }
            }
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
            Screen::Home => self.load_home(),
            Screen::Search => self.run_search(),
            Screen::Library => self.load_library(),
            Screen::Collection => {
                if let Some(seed) = self.top().related.as_ref().map(|r| r.seed.id.clone()) {
                    let seq = self.request(|s, t| async move { Msg::RelatedLoaded(t, s.related(&seed).await) });
                    if let (Some(r), Some(seq)) = (&mut self.top_mut().related, seq) {
                        r.shelves = Slot { seq, load: Load::Loading };
                    }
                    return;
                }
                let Some(card) = self.top().collection.as_ref().map(|c| c.card.clone()) else {
                    return;
                };
                let seq = self.request(|s, t| async move { Msg::Opened(t, open_collection(s, card).await) });
                if let (Some(c), Some(seq)) = (&mut self.top_mut().collection, seq) {
                    c.page = Slot { seq, load: Load::Loading };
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
        let line = match &self.lyrics.load {
            Load::Ready(Some(lyrics)) if lyrics.lines.iter().all(|l| l.at_ms.is_some()) => {
                lyrics.lines.iter().rposition(|l| l.at_ms.is_some_and(|at| at <= position)).map_or(-1, |i| i as i32)
            }
            _ => -1,
        };
        PositionModel { progress: progress.min(1.0), position: crate::text::clock(position), line }
    }

    /// Нужен ли таймер позиции.
    pub fn moving(&self) -> bool {
        self.player.playing && !self.player.buffering && self.player.current.is_some()
    }

    fn failure(error: &Error) -> model::Failure {
        model::Failure { kind: errors::kind(error), fix: errors::fix(error), detail: errors::detail(error) }
    }
}

const SECTIONS: [LibrarySection; 4] = [LibrarySection::Playlists, LibrarySection::Albums, LibrarySection::Artists, LibrarySection::Tracks];

fn collections(page: LibraryPage) -> Vec<Collection> {
    match page {
        LibraryPage::Collections(p) => p.items,
        LibraryPage::Tracks(_) => Vec::new(),
    }
}
