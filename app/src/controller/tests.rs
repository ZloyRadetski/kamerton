//! Контроллер с настоящей сессией и выдуманными сервисами.
//! Задержки заданы воротами: тест сам решает, когда придёт ответ.

use super::{
    downloads::TAB,
    model::{Model, StatsModel},
    *,
};
use crate::ui::LoadState;
use crate::ui::{ErrorKind, LyricsState, PageStatus, RowKind};
use async_trait::async_trait;
use kamerton_core::{effects::Group, *};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::Instant,
};
use tokio::{
    runtime::Runtime,
    sync::{Semaphore, broadcast},
};

/// Вызов ждёт, пока тест не откроет ворота.
struct Gate(Semaphore);

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self(Semaphore::new(0)))
    }

    async fn pass(&self) {
        self.0.acquire().await.expect("ворота не закрываются").forget();
    }

    fn open(&self) {
        self.0.add_permits(1);
    }
}

struct Fake {
    info: ServiceInfo,
    signed_in: AtomicBool,
    hold_home: AtomicBool,
    home_gate: Arc<Gate>,
    search_gate: Arc<Gate>,
    wait_gate: Arc<Gate>,
    like_fails: AtomicBool,
    logouts: AtomicUsize,
    engine_broken: AtomicBool,
    /// Плейлист из шести треков, порциями по два. Шестой сервис не показывает.
    has_playlist: AtomicBool,
    /// Внизу страниц есть полка, которую надо догрузить.
    has_late: AtomicBool,
    more_gate: Arc<Gate>,
    more_fails: AtomicUsize,
    /// Есть только у сервиса, который умеет скачивать.
    store: std::sync::OnceLock<Arc<kamerton_core::downloads::Store>>,
    offline: AtomicBool,
    /// Что ответить на вопрос о клипе.
    clip: std::sync::Mutex<Result<Option<Clip>>>,
    /// В библиотеке есть плейлисты «Мой» и «Другой».
    has_library: AtomicBool,
    /// Что добавляли в плейлисты и что из них убирали.
    added: std::sync::Mutex<Vec<(String, String)>>,
    removed: std::sync::Mutex<Vec<(String, String)>>,
    /// Какие размеры клипа спрашивали.
    clip_sizes: std::sync::Mutex<Vec<u32>>,
    calls: Calls,
}

/// Сколько раз спрашивали сервис.
#[derive(Default)]
struct Calls {
    home: AtomicUsize,
    search: AtomicUsize,
    open: AtomicUsize,
    more: AtomicUsize,
    related: AtomicUsize,
    late: AtomicUsize,
    /// Медленные поиски, которые дошли до конца.
    slow_done: AtomicUsize,
    failures: AtomicUsize,
}

fn count(n: &AtomicUsize) -> usize {
    n.load(Ordering::SeqCst)
}

impl Fake {
    fn new(id: &'static str, name: &'static str, signed_in: bool) -> Arc<Self> {
        Arc::new(Self {
            info: ServiceInfo {
                id,
                name,
                login_hint: "",
                capabilities: Capabilities { library: true, likes: true, edit_playlists: true, lyrics: false, radio: true, related: true, download: false, clips: false, transitions: false },
            },
            signed_in: AtomicBool::new(signed_in),
            hold_home: AtomicBool::new(false),
            home_gate: Gate::new(),
            search_gate: Gate::new(),
            wait_gate: Gate::new(),
            like_fails: AtomicBool::new(false),
            logouts: AtomicUsize::new(0),
            engine_broken: AtomicBool::new(false),
            has_playlist: AtomicBool::new(false),
            has_late: AtomicBool::new(false),
            more_gate: Gate::new(),
            more_fails: AtomicUsize::new(0),
            store: std::sync::OnceLock::new(),
            offline: AtomicBool::new(false),
            clip: std::sync::Mutex::new(Ok(None)),
            has_library: AtomicBool::new(false),
            added: Default::default(),
            removed: Default::default(),
            clip_sizes: Default::default(),
            calls: Calls::default(),
        })
    }

    fn state(&self) -> AuthState {
        if self.signed_in.load(Ordering::SeqCst) {
            AuthState::SignedIn { account: "test".into(), premium: None }
        } else {
            AuthState::SignedOut
        }
    }

    fn track(&self, title: &str) -> Track {
        Track {
            id: MediaId::new(self.info.id, Kind::Track, title),
            title: title.into(),
            artists: Vec::new(),
            album: None,
            album_id: None,
            duration_ms: Some(200_000),
            added_at: None,
            plays: None,
            artwork: Artwork::default(),
            url: None,
        }
    }
}

fn step(id: &'static str, number: u8, waits: bool) -> LoginStep {
    LoginStep {
        id,
        number,
        total: 2,
        title: format!("Шаг {id}"),
        text: String::new(),
        instructions: Vec::new(),
        link: None,
        code: None,
        field: (!waits).then(|| LoginField::Text { label: "Ключ".into(), placeholder: String::new() }),
        note: None,
        action: "Дальше".into(),
        waits,
    }
}

#[async_trait]
impl Service for Fake {
    fn info(&self) -> &ServiceInfo {
        &self.info
    }

    fn auth(&self) -> AuthState {
        self.state()
    }

    async fn restore(&self) -> Result<AuthState> {
        if self.offline.load(Ordering::SeqCst) { Err(Error::Offline) } else { Ok(self.state()) }
    }

    async fn login_start(&self) -> Result<LoginStep> {
        Ok(step("key", 1, false))
    }

    async fn login_submit(&self, id: &str, input: LoginInput) -> Result<LoginProgress> {
        match (id, input) {
            ("key", LoginInput::Value(v)) if v == "good" => Ok(LoginProgress::Next(Box::new(step("wait", 2, true)))),
            ("key", _) => Err(Error::InvalidInput("Ключ не подошёл".into())),
            ("wait", LoginInput::Wait) => {
                self.wait_gate.pass().await;
                self.signed_in.store(true, Ordering::SeqCst);
                Ok(LoginProgress::Done(self.state()))
            }
            _ => Err(Error::Unsupported),
        }
    }

    async fn logout(&self) -> Result<()> {
        self.logouts.fetch_add(1, Ordering::SeqCst);
        self.signed_in.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn failures(&self) -> u64 {
        count(&self.calls.failures) as u64
    }

    async fn home(&self) -> Result<Vec<Shelf>> {
        self.calls.home.fetch_add(1, Ordering::SeqCst);
        if self.hold_home.load(Ordering::SeqCst) {
            self.home_gate.pass().await;
        }
        let item = Collection {
            id: MediaId::new(self.info.id, Kind::Playlist, "p"),
            title: format!("Главная {}", self.info.name),
            subtitle: String::new(),
            track_count: Some(1),
            artwork: Artwork::default(),
            url: None,
        };
        Ok(vec![Shelf::collections("Полка", vec![item])])
    }

    async fn home_feed(&self, chip: Option<&str>, next: Option<&str>) -> Result<HomeFeed> {
        if next == Some("p2") {
            return Ok(HomeFeed {
                chips: Vec::new(),
                shelves: vec![Shelf::tracks("Ещё рекомендации", vec![self.track("more1")])],
                next: None,
            });
        }
        let mut shelves = self.home().await?;
        if chip == Some("p:relax") {
            shelves = vec![Shelf::tracks("Релакс", vec![self.track("calm1")])];
        } else {
            shelves.push(Shelf::tracks("@shelf-mix", vec![self.track("mix1"), self.track("mix2")]));
        }
        Ok(HomeFeed {
            chips: vec![
                HomeChip { title: String::new(), token: "explore".into() },
                HomeChip { title: "Релакс".into(), token: "p:relax".into() },
            ],
            shelves,
            next: (chip.is_none()).then(|| "p2".into()),
        })
    }

    async fn clip(&self, _track: &Track, size: u32) -> Result<Option<Clip>> {
        self.clip_sizes.lock().unwrap().push(size);
        self.clip.lock().unwrap().clone()
    }

    async fn related(&self, _track: &MediaId) -> Result<Vec<Shelf>> {
        self.calls.related.fetch_add(1, Ordering::SeqCst);
        Ok(vec![Shelf::tracks("@shelf-similar-tracks", vec![self.track("sim1"), self.track("sim2")])])
    }

    fn late(&self, _owner: Option<&MediaId>, tracks: &[Track]) -> Option<String> {
        self.has_late.load(Ordering::SeqCst).then(|| tracks.len().to_string())
    }

    async fn late_shelves(&self, _late: &str) -> Result<Vec<Shelf>> {
        self.calls.late.fetch_add(1, Ordering::SeqCst);
        let artist = Collection {
            id: MediaId::new(self.info.id, Kind::Artist, "друг"),
            title: "Друг".into(),
            subtitle: String::new(),
            track_count: None,
            artwork: Artwork::default(),
            url: None,
        };
        Ok(vec![Shelf::collections("@shelf-collaborators", vec![artist])])
    }

    async fn search(&self, query: &str) -> Result<SearchResults> {
        self.calls.search.fetch_add(1, Ordering::SeqCst);
        if query.starts_with("медленно") {
            self.search_gate.pass().await;
            self.calls.slow_done.fetch_add(1, Ordering::SeqCst);
        }
        Ok(SearchResults { tracks: vec![self.track(query)], collections: Vec::new() })
    }

    async fn open(&self, id: &MediaId) -> Result<CollectionPage> {
        self.calls.open.fetch_add(1, Ordering::SeqCst);
        if !self.has_playlist.load(Ordering::SeqCst) {
            return Err(Error::Offline);
        }
        if id.kind == Kind::Artist && id.raw == "rich_artist" {
            let info = Collection {
                id: id.clone(),
                title: "Богатый артист".into(),
                subtitle: String::new(),
                track_count: None,
                artwork: Artwork::default(),
                url: None,
            };
            let tracks = (1..=15).map(|n| self.track(&format!("хит {n}"))).collect();
            let card = |raw: &str, title: &str| Collection {
                id: MediaId::new(self.info.id, Kind::Album, raw),
                title: title.into(),
                subtitle: "2024".into(),
                track_count: Some(10),
                artwork: Artwork::default(),
                url: None,
            };
            let albums = (1..=6).map(|n| card(&format!("al{n}"), &format!("Альбом {n}"))).collect();
            let singles = (1..=2).map(|n| card(&format!("sg{n}"), &format!("Сингл {n}"))).collect();
            return Ok(CollectionPage {
                info,
                tracks,
                next: None,
                shelves: vec![
                    Shelf::collections("Альбомы", albums),
                    Shelf::collections("Синглы и мини-альбомы", singles),
                ],
                editable: false,
            });
        }
        let info = Collection {
            id: id.clone(),
            title: "Список".into(),
            subtitle: String::new(),
            track_count: Some(6),
            artwork: Artwork::default(),
            url: None,
        };
        let mut tracks = vec![self.track("1"), self.track("2")];
        tracks.retain(|t| !self.removed.lock().unwrap().iter().any(|(_, raw)| *raw == t.id.raw));
        Ok(CollectionPage { info, tracks, next: Some("2".into()), shelves: Vec::new(), editable: true })
    }

    async fn open_more(&self, _id: &MediaId, next: &str) -> Result<Page<Track>> {
        self.calls.more.fetch_add(1, Ordering::SeqCst);
        self.more_gate.pass().await;
        if self.more_fails.load(Ordering::SeqCst) > 0 {
            self.more_fails.fetch_sub(1, Ordering::SeqCst);
            return Err(Error::RateLimited { retry_after_secs: Some(0) });
        }
        match next {
            "2" => Ok(Page { items: vec![self.track("3"), self.track("4")], next: Some("4".into()) }),
            _ => Ok(Page { items: vec![self.track("5")], next: None }),
        }
    }

    async fn library(&self, section: LibrarySection, _next: Option<&str>) -> Result<LibraryPage> {
        match section {
            LibrarySection::Tracks => Ok(LibraryPage::Tracks(Page { items: vec![self.track("1")], next: None })),
            LibrarySection::Playlists if self.has_library.load(Ordering::SeqCst) => {
                let items = [("my", "Мой"), ("other", "Другой")].map(|(raw, title)| Collection {
                    id: MediaId::new(self.info.id, Kind::Playlist, raw),
                    title: title.into(),
                    subtitle: String::new(),
                    track_count: None,
                    artwork: Artwork::default(),
                    url: None,
                });
                Ok(LibraryPage::Collections(Page { items: items.into(), next: None }))
            }
            _ => Ok(LibraryPage::Collections(Page { items: Vec::new(), next: None })),
        }
    }

    /// Песня «2» есть в обоих плейлистах, но сервис заранее говорит только про «Мой».
    async fn add_to_playlist(&self, playlist: &MediaId, track: &MediaId) -> Result<bool> {
        self.added.lock().unwrap().push((playlist.raw.clone(), track.raw.clone()));
        Ok(track.raw != "2")
    }

    async fn remove_from_playlist(&self, playlist: &MediaId, track: &MediaId) -> Result<()> {
        if self.like_fails.load(Ordering::SeqCst) {
            return Err(Error::Offline);
        }
        self.removed.lock().unwrap().push((playlist.raw.clone(), track.raw.clone()));
        Ok(())
    }

    async fn playlists_with(&self, track: &MediaId) -> Result<Vec<MediaId>> {
        Ok(if track.raw == "2" { vec![MediaId::new(self.info.id, Kind::Playlist, "my")] } else { Vec::new() })
    }

    async fn is_liked(&self, _track: &MediaId) -> Result<bool> {
        Ok(false)
    }

    async fn set_liked(&self, _track: &MediaId, _liked: bool) -> Result<()> {
        if self.like_fails.load(Ordering::SeqCst) { Err(Error::Offline) } else { Ok(()) }
    }

    async fn radio(&self, _seed: &MediaId) -> Result<Vec<Track>> {
        Ok(vec![self.track("r1"), self.track("r2"), self.track("r3")])
    }
}

struct Quiet {
    service: Arc<Fake>,
    events: broadcast::Sender<EngineEvent>,
}

#[async_trait]
impl Engine for Quiet {
    async fn activate(&self) -> Result<()> {
        if self.service.engine_broken.load(Ordering::SeqCst) { Err(Error::PlayerOutdated("старый".into())) } else { Ok(()) }
    }
    async fn release(&self) -> Result<()> {
        Ok(())
    }
    async fn load(&self, track: &Track, position_ms: u64, play: bool) -> Result<()> {
        // Звук пошёл: видео его ждёт.
        if self.service.info.capabilities.clips {
            let track = track.id.clone();
            let _ = self.events.send(EngineEvent::Status { track, playing: play, buffering: false, position_ms, duration_ms: None });
        }
        Ok(())
    }
    async fn set_next(&self, _track: Option<&Track>) -> Result<()> {
        Ok(())
    }
    async fn play(&self) -> Result<()> {
        Ok(())
    }
    async fn pause(&self) -> Result<()> {
        Ok(())
    }
    async fn seek(&self, _position_ms: u64) -> Result<()> {
        Ok(())
    }
    async fn set_volume(&self, _volume: f32) -> Result<()> {
        Ok(())
    }
    fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }
}

struct Rig {
    controller: Controller,
    inbox: mpsc::Receiver<Msg>,
    _runtime: Runtime,
}

impl Rig {
    fn new(services: &[&Arc<Fake>]) -> Self {
        Self::with_finder(services, None)
    }

    fn with_finder(services: &[&Arc<Fake>], finder: Option<LyricsFinder>) -> Self {
        Self::with_data(services, finder, None, None)
    }

    fn with_data(services: &[&Arc<Fake>], finder: Option<LyricsFinder>, saved: Option<PathBuf>, data: Option<PathBuf>) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let backends = services
            .iter()
            .map(|s| Backend { service: (*s).clone(), engine: Arc::new(Quiet { service: (*s).clone(), events: broadcast::channel(8).0 }), downloads: s.store.get().cloned() })
            .collect();
        let session = {
            let _guard = runtime.enter();
            Session::start(backends, saved)
        };
        let (tx, inbox) = mpsc::channel();
        let sink: Sink = Arc::new(move |msg| {
            let _ = tx.send(msg);
        });
        let mut controller = Controller::new(session, runtime.handle().clone(), sink, Arc::default(), data, None, finder);
        controller.start();
        Self { controller, inbox, _runtime: runtime }
    }

    fn ui(&mut self, action: Action) {
        self.controller.handle(Msg::Ui(action));
    }

    /// Разбирать сообщения, пока модель не станет такой, как ждём.
    fn until(&mut self, what: &str, done: impl Fn(&Model) -> bool) -> Model {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let model = self.controller.model();
            if done(&model) {
                return model;
            }
            assert!(Instant::now() < deadline, "не дождались: {what}\n{model:#?}");
            if let Ok(msg) = self.inbox.recv_timeout(Duration::from_millis(20)) {
                self.controller.handle(msg);
            }
        }
    }

    /// Разобрать всё, что придёт за это время: для проверки, что ничего не изменилось.
    fn settle(&mut self, time: Duration) -> Model {
        let deadline = Instant::now() + time;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            if let Ok(msg) = self.inbox.recv_timeout(left) {
                self.controller.handle(msg);
            }
        }
        self.controller.model()
    }
}

const PAUSE: Duration = Duration::from_millis(150);

fn hero(model: &Model) -> Option<&str> {
    model.page.rows.iter().find(|r| r.kind == RowKind::Hero).map(|r| r.title.as_str())
}

fn found(model: &Model) -> Option<&str> {
    model.page.rows.iter().find(|r| r.kind == RowKind::Track).map(|r| r.track.title.as_str())
}

#[test]
fn late_answer_of_previous_service_is_dropped() {
    let (a, b) = (Fake::new("a", "A", true), Fake::new("b", "B", true));
    a.hold_home.store(true, Ordering::SeqCst);
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("переход в A", |m| m.service_name == "A" && m.page.status == PageStatus::Loading);

    rig.ui(Action::Select("b".into()));
    rig.until("главная B", |m| hero(m) == Some("Главная B"));

    a.home_gate.open();
    let model = rig.settle(PAUSE);
    assert_eq!(model.service_name, "B");
    assert_eq!(hero(&model), Some("Главная B"));
}

#[test]
fn late_search_answer_is_dropped() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    rig.ui(Action::Go(Screen::Search));

    rig.ui(Action::Query("медленно".into()));
    rig.ui(Action::QueryAccepted);
    rig.ui(Action::Query("быстро".into()));
    rig.ui(Action::QueryAccepted);
    rig.until("свежий ответ", |m| found(m) == Some("быстро"));

    a.search_gate.open();
    assert_eq!(found(&rig.settle(PAUSE)), Some("быстро"));
}

#[test]
fn like_is_shown_at_once_and_rolled_back_on_error() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| m.service_name == "A");
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);
    rig.until("трек", |m| m.player.has_track && m.player.can_like);
    rig.settle(PAUSE);

    a.like_fails.store(true, Ordering::SeqCst);
    rig.ui(Action::Like);
    assert!(rig.controller.model().player.liked, "сердечко ставится сразу");
    let model = rig.until("откат", |m| !m.player.liked);
    assert_eq!(model.toast.error, Some(ErrorKind::Offline));

    a.like_fails.store(false, Ordering::SeqCst);
    rig.ui(Action::Like);
    assert!(rig.settle(PAUSE).player.liked);
}

#[test]
fn mute_brings_back_the_previous_volume() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| m.service_name == "A");
    rig.ui(Action::Volume(0.8));
    rig.until("громко", |m| m.player.volume == 0.8);

    rig.ui(Action::ToggleMute);
    rig.until("тишина", |m| m.player.volume == 0.0);
    rig.ui(Action::ToggleMute);
    rig.until("прежняя громкость", |m| m.player.volume == 0.8);

    // Ползунок увели в ноль: по дороге он был почти на нуле, возвращаться туда незачем.
    rig.ui(Action::Volume(0.01));
    rig.ui(Action::Volume(0.0));
    rig.until("увели в ноль", |m| m.player.volume == 0.0);
    rig.ui(Action::ToggleMute);
    rig.until("слышно", |m| m.player.volume == 0.8);
}

#[test]
fn save_button_offers_likes_and_playlists() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| m.service_name == "A");
    rig.ui(Action::SaveCurrent { x: 0.0, y: 0.0 });
    assert!(!rig.controller.model().menu.open, "без трека сохранять нечего");
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);
    rig.until("трек", |m| m.player.has_track && m.player.can_save);

    rig.ui(Action::SaveCurrent { x: 0.0, y: 0.0 });
    let menu = rig.until("плейлисты", |m| m.menu.open && !m.menu.loading).menu;
    assert!(menu.saving && menu.picking && menu.can_like && !menu.liked);
    rig.ui(Action::MenuLike);
    let model = rig.settle(PAUSE);
    // В режиме сохранения меню не закрывается, чтобы можно было добавить трек ещё и в плейлисты.
    assert!(model.player.liked && model.menu.open && model.menu.liked);
}

#[test]
fn login_goes_through_steps_and_switches() {
    let (a, b) = (Fake::new("a", "A", true), Fake::new("b", "B", false));
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("вход", |m| m.service_name == "A");

    rig.ui(Action::Connect("b".into()));
    rig.until("первый шаг", |m| m.login.number == 1);
    rig.ui(Action::LoginSubmit("bad".into()));
    let model = rig.until("отказ", |m| m.login.failure.is_some());
    assert_eq!((model.login.number, model.login.busy), (1, false));

    rig.ui(Action::LoginSubmit("good".into()));
    let model = rig.until("ожидание", |m| m.login.number == 2);
    assert!(model.login.busy && model.login.failure.is_none());

    b.wait_gate.open();
    rig.until("переход в B", |m| m.service_name == "B" && m.login.title.is_empty() && hero(m) == Some("Главная B"));
}

#[test]
fn cancelled_login_ignores_late_success() {
    let (a, b) = (Fake::new("a", "A", true), Fake::new("b", "B", false));
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("вход", |m| m.service_name == "A");
    rig.ui(Action::Connect("b".into()));
    rig.until("первый шаг", |m| m.login.number == 1);
    rig.ui(Action::LoginSubmit("good".into()));
    rig.until("ожидание", |m| m.login.number == 2);

    rig.ui(Action::LoginBack);
    b.wait_gate.open();
    let model = rig.settle(PAUSE);
    assert_eq!(model.service_name, "A");
    assert!(model.login.title.is_empty());
}

#[test]
fn failed_switch_stays_and_does_not_repeat() {
    let (a, b) = (Fake::new("a", "A", true), Fake::new("b", "B", true));
    b.engine_broken.store(true, Ordering::SeqCst);
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("вход", |m| hero(m) == Some("Главная A"));

    rig.ui(Action::Select("b".into()));
    rig.until("сообщение", |m| m.toast.error == Some(ErrorKind::Outdated));
    let model = rig.settle(PAUSE);
    assert_eq!(model.service_name, "A");
    assert_eq!(hero(&model), Some("Главная A"));
}

#[test]
fn logout_needs_second_press_then_moves_to_other_service() {
    let (a, b) = (Fake::new("a", "A", true), Fake::new("b", "B", true));
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("вход", |m| m.service_name == "A");

    rig.ui(Action::Logout("a".into()));
    let model = rig.settle(PAUSE);
    assert_eq!(model.settings.confirm_logout, "a");
    assert_eq!(a.logouts.load(Ordering::SeqCst), 0);

    rig.ui(Action::Logout("a".into()));
    rig.until("переход в B", |m| m.service_name == "B");
    assert_eq!(a.logouts.load(Ordering::SeqCst), 1);
}

fn titles(model: &Model) -> Vec<&str> {
    let mut out = Vec::new();
    for r in &model.page.rows {
        match r.kind {
            RowKind::Track => out.push(r.track.title.as_str()),
            RowKind::TrackCarousel => out.extend(r.tracks.iter().map(|t| t.title.as_str())),
            _ => {}
        }
    }
    out
}

fn queue(rig: &Rig) -> Vec<String> {
    let p = &rig.controller.player;
    p.current.as_deref().into_iter().chain(p.upcoming.iter()).map(|i| i.track.title.clone()).collect()
}

/// Главная, на ней плейлист, он открыт.
fn open_playlist(a: &Arc<Fake>) -> Rig {
    a.has_playlist.store(true, Ordering::SeqCst);
    let mut rig = Rig::new(&[a]);
    let model = rig.until("главная", |m| hero(m).is_some());
    let key = model.page.rows[0].index;
    rig.ui(Action::OpenCard(key));
    rig.until("плейлист", |m| titles(m) == ["1", "2"]);
    rig
}

#[test]
fn playlist_loads_to_the_end_by_itself() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    // Просьбу подождать переживаем молча.
    a.more_fails.store(2, Ordering::SeqCst);
    (0..4).for_each(|_| a.more_gate.open());
    let model = rig.until("все треки", |m| titles(m) == ["1", "2", "3", "4", "5"]);
    assert!(model.toast.error.is_none());
    assert!(model.page.rows.last().unwrap().title.contains("Скрыто"), "про недостающий трек сказано");
}

#[test]
fn rest_of_playlist_reaches_the_queue() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    rig.ui(Action::PlayTrack(1));
    rig.until("играет", |m| m.player.has_track);
    rig.ui(Action::Back);
    (0..8).for_each(|_| a.more_gate.open());
    rig.settle(PAUSE);
    assert_eq!(queue(&rig), ["2", "3", "4", "5"]);
}

/// Карточка, с которой включили, выделена, и её кнопка ставит паузу, а не запускает заново.
#[test]
fn playing_card_is_marked_and_toggles() {
    let a = Fake::new("a", "A", true);
    a.has_playlist.store(true, Ordering::SeqCst);
    let mut rig = Rig::new(&[&a]);
    let model = rig.until("главная", |m| hero(m).is_some());
    let key = model.page.rows[0].index;
    rig.ui(Action::PlayCard(key));
    assert_eq!(rig.controller.model().player.starting, key, "видно сразу после нажатия");
    let model = rig.until("играет", |m| m.player.source == key && m.player.playing);
    assert_eq!(model.player.starting, -1);
    rig.ui(Action::PlayCard(key));
    rig.until("пауза", |m| m.player.source == key && !m.player.playing);
    rig.ui(Action::OpenCard(key));
    rig.until("плейлист", |m| !titles(m).is_empty());
    rig.ui(Action::PlayAll { shuffle: false });
    rig.until("снова играет", |m| m.player.playing);
    // Тот же трек, но включён не из карточки.
    let track = a.track("1");
    rig.controller.play("Тест".into(), vec![track], 0, None, None);
    rig.until("без выделения", |m| m.player.source == -1);
}

/// У «Похожего» и полки нет карточки, но их кнопка тоже ставит паузу, а не запускает заново.
#[test]
fn pages_without_card_toggle_too() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    // Играет что-то постороннее: на странице «Слушать», а не «Пауза».
    rig.controller.play("Тест".into(), vec![a.track("solo")], 0, None, None);
    rig.until("постороннее", |m| m.player.title == "solo" && m.player.playing);
    rig.ui(Action::Menu { index: 0, x: 0.0, y: 0.0 });
    rig.ui(Action::MenuRelated);
    let model = rig.until("похожее", |m| titles(m) == ["sim1", "sim2"]);
    assert_ne!(model.page.rows[0].index, model.player.source);
    toggles(&mut rig, "sim1", "sim2");

    rig.ui(Action::Go(Screen::Home));
    let tracks = (1..=6).map(|n| a.track(&format!("t{n}"))).collect();
    rig.controller.home.load =
        Load::Ready(HomeState { shelves: vec![Shelf { title: "Полка".into(), items: Vec::new(), tracks }], next: None, at: None });
    rig.ui(Action::OpenShelf(0));
    let model = rig.controller.model();
    assert_ne!(model.page.rows[0].index, model.player.source, "играет другая страница");
    toggles(&mut rig, "t1", "t2");
}

/// Включить страницу, перейти на второй трек, поставить паузу и продолжить с него же.
fn toggles(rig: &mut Rig, first: &str, second: &str) {
    rig.ui(Action::PlayAll { shuffle: false });
    rig.until("играет", |m| m.player.title == first && m.player.playing && m.player.source == m.page.rows[0].index);
    rig.ui(Action::PlayTrack(1));
    rig.until("второй", |m| m.player.title == second && m.player.playing && m.player.source == m.page.rows[0].index);
    rig.ui(Action::PlayAll { shuffle: false });
    rig.until("пауза", |m| m.player.title == second && !m.player.playing);
    rig.ui(Action::PlayAll { shuffle: false });
    rig.until("дальше", |m| m.player.title == second && m.player.playing);
}

#[test]
fn failed_card_stops_waiting() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    let model = rig.until("главная", |m| hero(m).is_some());
    let key = model.page.rows[0].index;
    rig.ui(Action::PlayCard(key));
    rig.until("ошибка", |m| m.toast.error.is_some() && m.player.starting == -1);
}

#[test]
fn links_lead_to_album_and_each_artist() {
    let a = Fake::new("a", "A", true);
    a.has_playlist.store(true, Ordering::SeqCst);
    let mut rig = Rig::new(&[&a]);
    rig.until("главная", |m| hero(m).is_some());
    let artist = |name: &str, id: bool| ArtistRef { name: name.into(), id: id.then(|| MediaId::new("a", Kind::Artist, name)) };
    let track = Track {
        artists: vec![artist("Без страницы", false), artist("Второй", true)],
        album: Some("Альбом".into()),
        album_id: Some(MediaId::new("a", Kind::Album, "al")),
        ..a.track("2")
    };
    rig.controller.play("Тест".into(), vec![track], 0, None, None);
    let model = rig.until("играет", |m| m.player.has_track);
    assert_eq!(model.player.artists, [("Без страницы".to_owned(), false), ("Второй".to_owned(), true)]);
    let follow = |to| Action::Link { place: Place::Player, to };
    rig.ui(follow(LinkTo::Artist(Some(0))));
    assert!(rig.controller.page_id().is_none(), "идти некуда");
    rig.ui(follow(LinkTo::Artist(Some(1))));
    assert_eq!(rig.controller.page_id(), Some(MediaId::new("a", Kind::Artist, "Второй")));
    rig.ui(follow(LinkTo::Album));
    assert_eq!(rig.controller.page_id(), Some(MediaId::new("a", Kind::Album, "al")));
    let model = rig.until("альбом", |m| !titles(m).is_empty());
    let marked: Vec<_> = model.page.rows.iter().filter(|r| r.kind == RowKind::Track && r.flag).map(|r| r.track.title.as_str()).collect();
    assert_eq!(marked, ["2"]);
    let depth = rig.controller.stack.len();
    rig.ui(follow(LinkTo::Album));
    assert_eq!(rig.controller.stack.len(), depth, "второй раз ту же страницу не открываем");
}

#[test]
fn found_track_plays_inside_the_sorted_list() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    (0..8).for_each(|_| a.more_gate.open());
    rig.until("весь список", |m| titles(m).len() == 5);
    rig.ui(Action::Sort(SortKey::Title));
    rig.ui(Action::Sort(SortKey::Title));
    assert_eq!(titles(&rig.controller.model()), ["5", "4", "3", "2", "1"]);
    rig.ui(Action::Find("3".into()));
    assert_eq!(titles(&rig.controller.model()), ["3"]);
    rig.ui(Action::PlayTrack(0));
    rig.until("играет", |m| m.player.title == "3");
    assert_eq!(queue(&rig), ["3", "2", "1"]);
    rig.ui(Action::Find("нет такого".into()));
    assert!(titles(&rig.controller.model()).is_empty());
}

#[test]
fn pin_goes_first_and_is_not_repeated() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    let before = rig.controller.model().sidebar;
    rig.ui(Action::Pin);
    let model = rig.controller.model();
    assert!(model.page.rows[0].boxed);
    assert_eq!(model.sidebar_pins.len(), 1);
    assert!(model.sidebar_pins[0].pinned);
    assert!(!model.sidebar.iter().any(|c| c.key == model.sidebar_pins[0].key));
    rig.ui(Action::Pin);
    let after = rig.controller.model();
    assert!(after.sidebar_pins.is_empty());
    assert_eq!(after.sidebar, before);
}

#[test]
fn esc_clears_list_search_before_going_back() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    rig.ui(Action::Find("1".into()));
    assert_eq!(titles(&rig.controller.model()), ["1"]);
    // Первый Esc очищает поиск, оставаясь на странице.
    rig.ui(Action::Back);
    assert_eq!(rig.controller.model().screen, Screen::Collection);
    assert!(titles(&rig.controller.model()).len() >= 2);
    // Второй Esc уходит назад.
    rig.ui(Action::Back);
    assert_eq!(rig.controller.model().screen, Screen::Home);
}

#[test]
fn liked_playlist_appears_first_in_sidebar_and_opens() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    let model = rig.until("главная", |m| hero(m).is_some());
    let liked = model.sidebar.first().expect("в боковом меню есть Любимые треки");
    assert_eq!(liked.title, "Любимые треки");
    assert_eq!(liked.cover, -1);
    let key = liked.key;
    rig.ui(Action::OpenCard(key));
    let model = rig.until("любимые", |m| m.screen == Screen::Collection && m.page.status == PageStatus::Ready);
    assert_eq!(model.page.rows[0].title, "Любимые треки");
}

#[test]
fn inline_track_like_toggles_state() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    let first_liked = |m: &Model| {
        m.page.rows.iter().find(|r| r.kind == RowKind::Track).map(|r| r.track.liked)
    };
    assert_eq!(first_liked(&rig.controller.model()), Some(false));
    rig.ui(Action::LikeTrack(0));
    assert_eq!(first_liked(&rig.controller.model()), Some(true));
    rig.ui(Action::LikeTrack(0));
    assert_eq!(first_liked(&rig.controller.model()), Some(false));
}

#[test]
fn language_switches_live_between_ru_and_en() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("главная", |m| hero(m).is_some());
    rig.ui(Action::SetLanguage(2));
    let en = rig.controller.model();
    assert_eq!(en.locale, Some(crate::i18n::Locale::En));
    assert_eq!(en.devices_playing, "Nothing playing");
    assert_eq!(en.sidebar[0].title, "Liked Songs");
    rig.ui(Action::SetLanguage(1));
    let ru = rig.controller.model();
    assert_eq!(ru.locale, Some(crate::i18n::Locale::Ru));
    assert_eq!(ru.devices_playing, "Ничего не играет");
    assert_eq!(ru.sidebar[0].title, "Любимые треки");
}

#[test]
fn queue_drag_moves_item_to_target_position() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("главная", |m| hero(m).is_some());
    let tracks = ["1", "2", "3", "4"].map(|t| a.track(t)).to_vec();
    rig.controller.play("Тест".into(), tracks, 0, None, None);
    rig.until("играет", |m| m.player.has_track);
    assert_eq!(queue(&rig), ["1", "2", "3", "4"]);
    rig.ui(Action::Go(Screen::Queue));
    // Перетаскиваем «4» (индекс 2 в upcoming) на место «2» (индекс 0 в upcoming).
    rig.ui(Action::QueueMove { from: 2, to: 0 });
    rig.until("переставили", |m| {
        let upcoming: Vec<_> = m.page.rows.iter().filter(|r| r.kind == RowKind::QueueItem).map(|r| r.track.title.as_str()).collect();
        upcoming == ["4", "2", "3"]
    });
    assert_eq!(queue(&rig), ["1", "4", "2", "3"]);
}

#[test]
fn cleared_queue_is_not_refilled() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    rig.ui(Action::PlayTrack(0));
    rig.until("играет", |m| m.player.has_track);
    rig.ui(Action::QueueClear);
    (0..8).for_each(|_| a.more_gate.open());
    rig.settle(PAUSE);
    assert_eq!(queue(&rig), ["1"]);
}

#[test]
fn lyrics_come_from_shared_base_when_service_has_none() {
    let a = Fake::new("a", "A", true);
    let finder: LyricsFinder = Arc::new(|track, _| {
        Box::pin(async move {
            let lines = vec![LyricLine::timed(0, format!("слова {}", track.title))];
            Ok(Some(Lyrics { lines, source: "база".into() }))
        })
    });
    let mut rig = Rig::with_finder(&[&a], Some(finder));
    rig.until("вход", |m| hero(m).is_some());
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);
    let model = rig.until("текст", |m| m.player.lyrics_state == LyricsState::Synced);
    let texts: Vec<_> = model.player.lyrics_lines.iter().map(|l| l.text.clone()).collect();
    assert_eq!((texts, model.player.lyrics_source), (vec!["слова песня".to_owned()], "база".into()));
}

#[test]
fn lyrics_shift_moves_lines_and_is_kept_per_source() {
    let a = Fake::new("a", "A", true);
    let finder: LyricsFinder = Arc::new(|_, provider| {
        Box::pin(async move {
            let source = provider.as_str().to_owned();
            let line = |at_ms, text: &str| LyricLine::timed(at_ms, text);
            let found = matches!(provider, LyricsProvider::Kugou | LyricsProvider::Netease);
            Ok(found.then(|| Lyrics { lines: vec![line(0, "раз"), line(600_000, "два")], source }))
        })
    });
    let mut rig = Rig::with_finder(&[&a], Some(finder));
    rig.until("вход", |m| hero(m).is_some());
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);
    let model = rig.until("текст", |m| m.player.lyrics_source == "kugou");
    let zero = model.player.lyrics_shift;
    assert_eq!(rig.controller.position().line, 0);

    // Текст обгонял музыку: сдвигаем позже, и первая строка ещё не наступила.
    rig.ui(Action::ShiftLyrics(60));
    assert_eq!(rig.controller.position().line, -1);
    assert!(rig.controller.model().player.lyrics_shift.starts_with("+15"));
    rig.ui(Action::ShiftLyrics(1));
    assert_eq!(rig.controller.lyrics_shift(), prefs::LYRICS_SHIFT_MAX, "дальше предела не едет");

    // У другого источника своё время, а вернувшись, находим прежний сдвиг.
    rig.ui(Action::MoveLyricsProvider { id: "netease".into(), delta: -1 });
    rig.until("другой источник", |m| m.player.lyrics_source == "netease" && m.player.lyrics_shift == zero);
    rig.ui(Action::MoveLyricsProvider { id: "netease".into(), delta: 1 });
    rig.until("прежний источник", |m| m.player.lyrics_source == "kugou" && m.player.lyrics_shift != zero);

    rig.ui(Action::ShiftLyrics(0));
    assert_eq!(rig.controller.position().line, 0);
    rig.ui(Action::ShiftLyrics(-2));
    assert!(rig.controller.model().player.lyrics_shift.starts_with('−'));
    assert_eq!(rig.controller.lyrics_shift(), -2 * prefs::LYRICS_SHIFT_STEP);
}

#[test]
fn lyrics_priority_live_over_plain_and_configurable_order() {
    let a = Fake::new("a", "A", true);
    let finder: LyricsFinder = Arc::new(|_track, provider| {
        Box::pin(async move {
            match provider {
                LyricsProvider::Lrclib => {
                    Ok(Some(Lyrics { lines: vec![LyricLine::plain("plain lrc")], source: "LRCLIB".into() }))
                }
                LyricsProvider::Simpmusic => Ok(None),
                LyricsProvider::Karalyr => Ok(None),
                LyricsProvider::Kugou => {
                    Ok(Some(Lyrics { lines: vec![LyricLine::timed(1500, "live kugou")], source: "KuGou".into() }))
                }
                LyricsProvider::Netease => {
                    Ok(Some(Lyrics { lines: vec![LyricLine::timed(2000, "live netease")], source: "NetEase".into() }))
                }
                LyricsProvider::Service => Ok(None),
            }
        })
    });
    let mut rig = Rig::with_finder(&[&a], Some(finder));
    rig.until("вход", |m| hero(m).is_some());
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);

    // LRCLIB выше KuGou, но у него только обычный текст → побеждает Live из KuGou.
    let model = rig.until("live из kugou", |m| m.player.lyrics_source == "KuGou");
    assert_eq!(model.player.lyrics_state, LyricsState::Synced);

    // Поднимаем NetEase выше KuGou → побеждает Live из NetEase.
    rig.ui(Action::MoveLyricsProvider { id: "netease".into(), delta: -1 });
    let model = rig.until("live из netease", |m| m.player.lyrics_source == "NetEase");
    assert_eq!(model.player.lyrics_state, LyricsState::Synced);

    // Выключаем обоих с Live → откатываемся на обычный текст LRCLIB.
    rig.ui(Action::ToggleLyricsProvider("kugou".into()));
    rig.ui(Action::ToggleLyricsProvider("netease".into()));
    let model = rig.until("обычный из lrclib", |m| m.player.lyrics_state == LyricsState::Plain);
    assert_eq!(model.player.lyrics_source, "LRCLIB");

    // Выключаем и LRCLIB → текста нет.
    rig.ui(Action::ToggleLyricsProvider("lrclib".into()));
    let model = rig.until("нет текста", |m| m.player.lyrics_state == LyricsState::Missing);
    assert!(model.player.lyrics_lines.is_empty());
}

#[test]
fn lyrics_queries_all_providers_and_upgrades_plain_to_synced_to_word() {
    use kamerton_core::LyricWord;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    let a = Fake::new("a", "A", true);
    let allow_synced = Arc::new(Notify::new());
    let allow_word = Arc::new(Notify::new());
    let called = Arc::new(AtomicUsize::new(0));

    let (s1, w1, c1) = (allow_synced.clone(), allow_word.clone(), called.clone());
    let finder: LyricsFinder = Arc::new(move |_track, provider| {
        let (s, w, c) = (s1.clone(), w1.clone(), c1.clone());
        Box::pin(async move {
            c.fetch_add(1, Ordering::SeqCst);
            match provider {
                LyricsProvider::Lrclib => {
                    Ok(Some(Lyrics { lines: vec![LyricLine::plain("обычный текст")], source: "LRCLIB".into() }))
                }
                LyricsProvider::Kugou => {
                    s.notified().await;
                    Ok(Some(Lyrics { lines: vec![LyricLine::timed(1_000, "построчный")], source: "KuGou".into() }))
                }
                LyricsProvider::Simpmusic => {
                    w.notified().await;
                    Ok(Some(Lyrics {
                        lines: vec![LyricLine {
                            at_ms: Some(1_000),
                            text: "пословный текст".into(),
                            words: vec![
                                LyricWord { at_ms: 1_000, end_ms: Some(1_400), text: "пословный".into(), join_next: false },
                                LyricWord { at_ms: 1_400, end_ms: Some(1_900), text: "текст".into(), join_next: false },
                            ],
                        }],
                        source: "SimpMusic".into(),
                    }))
                }
                _ => Ok(None),
            }
        })
    });

    let mut rig = Rig::with_finder(&[&a], Some(finder));
    rig.until("вход", |m| hero(m).is_some());
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);

    // 1. Сначала сразу отдаётся обычный текст из LRCLIB.
    let model = rig.until("обычный текст", |m| m.player.lyrics_state == LyricsState::Plain);
    assert_eq!(model.player.lyrics_source, "LRCLIB");

    // 2. В процессе поиска приходит построчный текст — подменяет обычный.
    allow_synced.notify_one();
    let model = rig.until("построчный текст", |m| m.player.lyrics_state == LyricsState::Synced && m.player.lyrics_source == "KuGou");
    assert!(model.player.lyrics_lines[0].words.is_empty());

    // 3. Приходит пословный текст — подменяет построчный.
    allow_word.notify_one();
    let model = rig.until("пословный текст", |m| m.player.lyrics_source == "SimpMusic");
    assert_eq!(model.player.lyrics_state, LyricsState::Synced);
    assert_eq!(model.player.lyrics_lines[0].words.len(), 2);
    // Опрошены все 5 внешних провайдеров (Service пропускается, т.к. у Fake нет capabilities.lyrics).
    assert_eq!(called.load(Ordering::SeqCst), 5);
}

#[test]
fn lyrics_search_aborts_pending_providers_when_track_changes() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct CancelGuard(Arc<AtomicBool>);
    impl Drop for CancelGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let a = Fake::new("a", "A", true);
    let started = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicBool::new(false));

    let (st, cn) = (started.clone(), cancelled.clone());
    let finder: LyricsFinder = Arc::new(move |track, provider| {
        let (st, cn) = (st.clone(), cn.clone());
        Box::pin(async move {
            if track.title == "первый" && provider == LyricsProvider::Simpmusic {
                let _guard = CancelGuard(cn);
                st.store(true, Ordering::SeqCst);
                std::future::pending::<()>().await;
            }
            if track.title == "второй" && provider == LyricsProvider::Lrclib {
                return Ok(Some(Lyrics { lines: vec![LyricLine::timed(0, "второй текст")], source: "LRCLIB".into() }));
            }
            Ok(None)
        })
    });

    let mut rig = Rig::with_finder(&[&a], Some(finder));
    rig.until("вход", |m| hero(m).is_some());
    rig.controller.play("Тест".into(), vec![a.track("первый"), a.track("второй")], 0, None, None);
    rig.until("первый трек играет", |m| m.player.title == "первый");

    // Ждём, пока зависший провайдер для первого трека реально стартует.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !started.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "провайдер не запустился");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!cancelled.load(Ordering::SeqCst));

    // Пользователь перелистывает трек — незавершённый опрос первого трека должен остановиться.
    rig.ui(Action::Next);
    let model = rig.until("текст второго", |m| {
        m.player.title == "второй" && m.player.lyrics_lines.len() == 1 && m.player.lyrics_lines[0].text == "второй текст"
    });
    assert_eq!(model.player.lyrics_source, "LRCLIB");

    let deadline = Instant::now() + Duration::from_secs(2);
    while !cancelled.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "запрос первого трека не был отменён при перелистывании");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn autoplay_in_settings_and_track_play_counts_exposed() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    assert!(rig.controller.model().settings.autoplay);
    rig.ui(Action::ToggleAutoplay);
    assert!(!rig.controller.model().settings.autoplay);

    let mut t = a.track("хит");
    t.plays = Some("56 млн".into());
    let day = listens::today();
    rig.controller.listens.add(&t, day);
    rig.controller.listens.add(&t, day);
    rig.controller.play("Тест".into(), vec![t], 0, None, None);
    rig.until("играет", |m| m.player.has_track);
    rig.ui(Action::Go(Screen::Queue));
    let model = rig.controller.model();
    let now_row = model.page.rows.iter().find(|r| r.kind == RowKind::NowPlaying).unwrap();
    assert_eq!(now_row.track.plays, "56 млн");
    assert_eq!(now_row.track.my_plays, 2);
}

#[test]
fn artist_profile_shows_top_ten_with_show_all_and_carousel_shelves() {
    let a = Fake::new("a", "A", true);
    a.has_playlist.store(true, Ordering::SeqCst);
    let mut rig = Rig::new(&[&a]);
    rig.until("главная", |m| hero(m).is_some());

    let artist = Collection {
        id: MediaId::new("a", Kind::Artist, "rich_artist"),
        title: "Богатый артист".into(),
        subtitle: String::new(),
        track_count: None,
        artwork: Artwork::default(),
        url: None,
    };
    rig.controller.open(artist);
    let model = rig.until("профиль артиста", |m| !titles(m).is_empty());

    // В профиле артиста показываем только 10 популярных треков из 15.
    assert_eq!(titles(&model).len(), 10);

    // У секции «Популярное» есть кнопка «Показать все».
    let popular = model.page.rows.iter().find(|r| r.kind == RowKind::Section && r.index == build::ARTIST_TOP_SHELF).unwrap();
    assert!(!popular.info.is_empty());

    // Альбомы и синглы рендерятся каруселями, а не сеткой карточек.
    let carousels: Vec<_> = model.page.rows.iter().filter(|r| r.kind == RowKind::CardCarousel).collect();
    assert_eq!(carousels.len(), 2);
    assert_eq!(carousels[0].cards.len(), 6);
    assert_eq!(carousels[1].cards.len(), 2);
    assert!(!model.page.rows.iter().any(|r| r.kind == RowKind::Cards));

    // Нажимаем «Показать все» у «Популярного» → открываются все 15 треков.
    rig.ui(Action::OpenShelf(popular.index));
    let all_tracks = rig.controller.model();
    assert_eq!(titles(&all_tracks).len(), 15);

    // Возвращаемся и открываем «Показать все» у «Альбомов» → открывается сетка всех 6 альбомов.
    rig.ui(Action::Back);
    let albums_sec = model.page.rows.iter().find(|r| r.kind == RowKind::Section && r.title == "Альбомы").unwrap();
    assert_eq!(albums_sec.index, build::ARTIST_SHELF_BASE);
    rig.ui(Action::OpenShelf(albums_sec.index));
    let all_albums = rig.controller.model();
    let shown: usize = all_albums.page.rows.iter().filter(|r| r.kind == RowKind::Cards).map(|r| r.cards.len()).sum();
    assert_eq!(shown, 6);
}

#[test]
fn block_track_skips_in_list_plays_directly_and_can_undo() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    (0..8).for_each(|_| a.more_gate.open());
    rig.until("весь список", |m| titles(m).len() == 5);

    // Выключаем автопродолжение, чтобы проверить чистую очередь списка.
    rig.ui(Action::ToggleAutoplay);

    // Блокируем трек «2» через меню.
    rig.ui(Action::Menu { index: 1, x: 0.0, y: 0.0 });
    rig.ui(Action::MenuBlockTrack);
    let model = rig.controller.model();
    let blocked: Vec<_> = model.page.rows.iter().filter(|r| r.kind == RowKind::Track && r.track.blocked).map(|r| r.track.title.as_str()).collect();
    assert_eq!(blocked, ["2"]);
    assert!(model.toast.can_undo);
    assert_eq!(model.settings.blocked_items.len(), 1);

    // Запуск всего списка пропускает «2».
    rig.ui(Action::PlayAll { shuffle: false });
    rig.until("играет", |m| m.player.title == "1");
    assert_eq!(queue(&rig), ["1", "3", "4", "5"]);

    // Прямое нажатие на «2» всё же играет его один раз.
    rig.ui(Action::PlayTrack(1));
    rig.until("прямой запуск", |m| m.player.title == "2");
    assert_eq!(queue(&rig), ["2", "3", "4", "5"]);

    // Отмена через тост возвращает трек в строй.
    rig.ui(Action::ToastUndo);
    let after = rig.controller.model();
    assert!(after.settings.blocked_items.is_empty());
    assert!(after.page.rows.iter().filter(|r| r.kind == RowKind::Track).all(|r| !r.track.blocked));
}

#[test]
fn blocking_current_track_advances_to_next() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    rig.ui(Action::ToggleAutoplay);
    rig.ui(Action::PlayTrack(0));
    rig.until("играет первый", |m| m.player.title == "1");

    rig.ui(Action::Menu { index: 0, x: 0.0, y: 0.0 });
    rig.ui(Action::MenuBlockTrack);
    rig.until("перешёл на второй", |m| m.player.title == "2");
}

#[test]
fn radio_and_autoplay_extend_queue_filtering_blocked() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    rig.controller.prefs.blocklist.block_track(&a.track("r2"));

    // Радио по треку «1» отфильтровывает заблокированный «r2» и помечает подобранные треки.
    rig.ui(Action::Menu { index: 0, x: 0.0, y: 0.0 });
    rig.ui(Action::MenuRadio);
    rig.ui(Action::Go(Screen::Queue));
    let radio_model = rig.until("радио", |m| m.player.title == "1" && queue_titles(m) == ["r1", "r3"]);
    assert!(!radio_model.player.recommended, "исходный трек радио не помечен");
    assert!(
        radio_model.page.rows.iter().filter(|r| r.kind == RowKind::QueueItem).all(|r| r.track.recommended),
        "подобранные треки радио должны иметь отметку recommended"
    );
    // Переходим к подобранному треку «r1» — плеер и строка «Сейчас играет» получают отметку.
    rig.ui(Action::Next);
    let playing_rec = rig.until("играет рекомендация", |m| m.player.title == "r1");
    assert!(playing_rec.player.recommended);
    assert!(playing_rec.page.rows.iter().any(|r| r.kind == RowKind::NowPlaying && r.track.recommended));

    // Автопродолжение (включено по умолчанию) догружает очередь при одиночном треке.
    rig.controller.play("Тест".into(), vec![a.track("solo")], 0, None, None);
    rig.until("автопродолжение", |m| m.player.title == "solo" && queue_titles(m) == ["r1", "r3"]);

    // Выключаем автопродолжение — одиночный трек остаётся один.
    rig.ui(Action::ToggleAutoplay);
    rig.controller.play("Тест".into(), vec![a.track("only")], 0, None, None);
    rig.until("один трек", |m| m.player.title == "only");
    rig.settle(PAUSE);
    assert_eq!(queue(&rig), ["only"]);
}

fn queue_titles(model: &Model) -> Vec<&str> {
    model.page.rows.iter().filter(|r| r.kind == RowKind::QueueItem).map(|r| r.track.title.as_str()).collect()
}

#[test]
fn home_chips_continuations_and_blocklist_filtering() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    let model = rig.until("главная", |m| hero(m).is_some());
    assert_eq!(model.home_chips.len(), 2);
    assert_eq!(model.home_chips[0].title, "Обзор");
    assert_eq!(model.home_chips[1].title, "Релакс");
    assert_eq!(titles(&model), ["mix1", "mix2"]);
    assert!(model.page.rows.iter().any(|r| r.kind == RowKind::More), "есть догрузка вниз");

    // Блокируем «mix1» — на главной он сразу скрывается.
    rig.controller.prefs.blocklist.block_track(&a.track("mix1"));
    assert_eq!(titles(&rig.controller.model()), ["mix2"]);

    // Догрузка главной при прокрутке добавляет следующую полку.
    rig.ui(Action::LoadMore);
    rig.until("догрузка главной", |m| titles(m) == ["mix2", "more1"]);

    // Выбор фильтра настроения перегружает главную; повторное нажатие сбрасывает фильтр.
    rig.ui(Action::HomeChip("p:relax".into()));
    let relax = rig.until("релакс", |m| titles(m) == ["calm1"]);
    assert!(relax.home_chips[1].active);
    rig.ui(Action::HomeChip("p:relax".into()));
    let back = rig.until("назад к главной", |m| hero(m).is_some());
    assert!(!back.home_chips[1].active);
}

#[test]
fn related_page_opens_and_queue_marks_autoplay_section() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    rig.ui(Action::Menu { index: 0, x: 0.0, y: 0.0 });
    assert!(rig.controller.model().menu.can_related);
    rig.ui(Action::MenuRelated);
    let rel = rig.until("похожее", |m| m.screen == Screen::Collection && titles(m) == ["sim1", "sim2"]);
    assert!(rel.page.rows[0].title.contains("1"));
    assert!(rel.page.can_radio);

    // Запускаем один трек — автопродолжение помечается заголовком «Дальше похожее».
    rig.controller.play("Тест".into(), vec![a.track("solo")], 0, None, None);
    rig.ui(Action::Go(Screen::Queue));
    let q = rig.until("автопродолжение в очереди", |m| queue_titles(m).contains(&"r1"));
    assert!(
        q.page.rows.iter().any(|r| r.kind == RowKind::Section && r.title == "Дальше похожее"),
        "в очереди должен быть заголовок автопродолжения"
    );
}

#[test]
fn home_hero_always_first_and_carousels_open_shelf() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    let _ = rig.until("главная", |m| hero(m).is_some());

    // Первая полка — только треки (6 штук), вторая — только коллекции (6 штук).
    // Широкая плашка (Hero) всё равно обязана стоять самой первой (rows[0]).
    let tracks: Vec<_> = (1..=6).map(|n| a.track(&format!("t{n}"))).collect();
    let cards: Vec<_> = (1..=6)
        .map(|n| Collection {
            id: MediaId::new("a", Kind::Playlist, format!("p{n}")),
            title: format!("Плейлист {n}"),
            subtitle: format!("Описание {n}"),
            artwork: Artwork::default(),
            track_count: Some(10),
            url: None,
        })
        .collect();
    rig.controller.home.load = Load::Ready(HomeState {
        shelves: vec![
            Shelf { title: "Быстрые подборки".into(), items: Vec::new(), tracks },
            Shelf { title: "Новые релизы".into(), items: cards, tracks: Vec::new() },
        ],
        next: None,
        at: None,
    });
    let model = rig.controller.model();
    assert_eq!(model.page.rows[0].kind, RowKind::Hero, "Hero всегда строго наверху");
    assert_eq!(model.page.rows[0].title, "Плейлист 1");

    // Треки на главной — каруселью колонок, коллекции — каруселью карточек, у обеих есть «Показать все».
    let track_section = model.page.rows.iter().find(|r| r.kind == RowKind::Section && r.title == "Быстрые подборки").unwrap();
    assert_eq!(track_section.index, 0);
    assert!(!track_section.info.is_empty());
    assert!(model.page.rows.iter().any(|r| r.kind == RowKind::TrackCarousel && r.tracks.len() == 6));

    let card_section = model.page.rows.iter().find(|r| r.kind == RowKind::Section && r.title == "Новые релизы").unwrap();
    assert_eq!(card_section.index, 1);
    assert!(!card_section.info.is_empty());
    assert!(model.page.rows.iter().any(|r| r.kind == RowKind::CardCarousel && r.cards.len() == 5));

    // «Показать все» для полки треков открывает полный список, «Назад» возвращает на главную.
    rig.ui(Action::OpenShelf(0));
    let opened = rig.controller.model();
    assert_eq!(opened.screen, Screen::Collection);
    assert_eq!(opened.section, Screen::Collection, "внутри полки «Главная» не должна гореть активной");
    assert_eq!(opened.opened_card, -1);
    assert_eq!(opened.page.rows.iter().filter(|r| r.kind == RowKind::Track).count(), 6);
    rig.ui(Action::Back);
    let back = rig.controller.model();
    assert_eq!(back.screen, Screen::Home);
    assert_eq!(back.section, Screen::Home);

    // Открытие плейлиста снимает подсветку с «Главной» и выставляет opened_card.
    let card_key = model.page.rows[0].index;
    rig.ui(Action::OpenCard(card_key));
    let pl = rig.controller.model();
    assert_eq!(pl.screen, Screen::Collection);
    assert_eq!(pl.section, Screen::Collection);
    assert_eq!(pl.opened_card, card_key);
    rig.ui(Action::Back);

    // «Показать все» для полки коллекций открывает полную сетку карточек.
    rig.ui(Action::OpenShelf(1));
    let opened_cards = rig.controller.model();
    assert_eq!(opened_cards.screen, Screen::Collection);
    let shown: usize = opened_cards.page.rows.iter().filter(|r| r.kind == RowKind::Cards).map(|r| r.cards.len()).sum();
    assert_eq!(shown, 6);
}

/// Папка с загрузками для одного теста.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("kamerton-app-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Сервис `a` умеет скачивать, `b` нет.
fn with_store(dir: &Dir) -> (Arc<Fake>, Arc<Fake>, Arc<kamerton_core::downloads::Store>) {
    let (a, b) = (Fake::new("a", "A", true), Fake::new("b", "B", true));
    a.has_playlist.store(true, Ordering::SeqCst);
    let store = kamerton_core::downloads::Store::open(&dir.0);
    let _ = a.store.set(store.clone());
    (a, b, store)
}

/// Докачать всё, что стоит в очереди.
fn finish(store: &kamerton_core::downloads::Store) {
    while let Some(job) = store.claim() {
        std::fs::write(&job.part, [1; 1000]).unwrap();
        store.progress(&job.track.id, 1000, Some(1000));
        store.release(&job.track.id, kamerton_core::downloads::Outcome::Done, "audio/mp4", None);
    }
}

fn liked_menu(rig: &mut Rig) {
    rig.ui(Action::Go(Screen::Library));
    rig.ui(Action::LibraryTab(3));
    rig.until("любимые треки", |m| found(m) == Some("1"));
    rig.ui(Action::Menu { index: 0, x: 0.0, y: 0.0 });
}

fn sections(model: &Model) -> Vec<&str> {
    model.page.rows.iter().filter(|r| r.kind == RowKind::Section).map(|r| r.title.as_str()).collect()
}

#[test]
fn first_download_warns_then_shows_progress() {
    let dir = Dir::new("track");
    let (a, b, store) = with_store(&dir);
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("вход", |m| hero(m).is_some());
    let model = rig.controller.model();
    assert!(model.downloads.available && !model.downloads.tab, "до включения вкладки нет");

    liked_menu(&mut rig);
    assert!(rig.controller.model().menu.can_download);
    rig.ui(Action::MenuDownload);
    assert!(rig.controller.model().downloads.prompt, "сначала предупреждение");
    rig.ui(Action::DownloadsAnswer(false));
    let model = rig.controller.model();
    assert!(!model.downloads.prompt && !model.downloads.enabled);
    assert!(store.view().items.is_empty(), "отказ ничего не качает");

    liked_menu(&mut rig);
    rig.ui(Action::MenuDownload);
    rig.ui(Action::DownloadsAnswer(true));
    let model = rig.controller.model();
    assert!(model.downloads.enabled && model.downloads.tab);
    let load = |m: &Model| m.page.rows.iter().find(|r| r.kind == RowKind::Track).map(|r| r.track.load);
    assert_eq!(load(&model), Some(LoadState::Queued));

    finish(&store);
    rig.until("трек скачан", |m| load(m) == Some(LoadState::Done));
    rig.ui(Action::LibraryTab(TAB as i32));
    let model = rig.controller.model();
    assert_eq!(found(&model), Some("1"));
    assert_eq!(sections(&model).len(), 1);

    rig.ui(Action::Menu { index: 0, x: 0.0, y: 0.0 });
    assert_eq!(rig.controller.model().menu.load, LoadState::Done);
    rig.ui(Action::MenuUndownload);
    assert!(store.view().items.is_empty());
}

#[test]
fn service_without_downloads_hides_them() {
    let dir = Dir::new("other");
    let (a, b, store) = with_store(&dir);
    store.configure(|c| c.enabled = true);
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("вход", |m| hero(m).is_some());
    rig.ui(Action::Go(Screen::Library));
    rig.ui(Action::LibraryTab(TAB as i32));
    assert_eq!(rig.controller.model().page.rows[0].kind, RowKind::Downloads);

    rig.ui(Action::Select("b".into()));
    let model = rig.until("переход в B", |m| m.service_name == "B");
    assert!(!model.downloads.available && !model.downloads.tab);
    assert_eq!(rig.controller.library_tab, 0);
    liked_menu(&mut rig);
    assert!(!rig.controller.model().menu.can_download);
}

#[test]
fn playlist_is_sized_kept_and_removed() {
    let dir = Dir::new("list");
    let (a, _, store) = with_store(&dir);
    store.configure(|c| c.enabled = true);
    let mut rig = Rig::new(&[&a]);
    let model = rig.until("вход", |m| hero(m).is_some());
    let key = model.page.rows[0].index;
    rig.ui(Action::OpenCard(key));
    rig.until("плейлист", |m| m.page.can_download);
    // Страница и подсчёт размера читают список независимо.
    (0..8).for_each(|_| a.more_gate.open());
    rig.ui(Action::PageDownload);
    let model = rig.until("размер", |m| m.downloads.prompt);
    assert!(model.downloads.prompt_text.contains('5'), "{}", model.downloads.prompt_text);
    assert!(store.view().items.is_empty(), "до согласия ничего не качаем");

    rig.ui(Action::DownloadsAnswer(true));
    let model = rig.controller.model();
    assert!(model.page.kept);
    assert_eq!(store.view().items.len(), 5);
    finish(&store);

    rig.until("всё скачано", |m| m.page.kept && !m.page.unfinished);
    rig.ui(Action::PageDownload);
    let model = rig.controller.model();
    assert!(model.downloads.prompt && !model.downloads.prompt_discard, "сначала вопрос");
    assert_eq!(store.view().items.len(), 5, "без согласия ничего не удаляем");
    rig.ui(Action::DownloadsAnswer(false));
    assert!(rig.controller.model().page.kept && store.view().items.len() == 5);

    rig.ui(Action::PageDownload);
    rig.ui(Action::DownloadsAnswer(true));
    assert!(!rig.controller.model().page.kept);
    assert!(store.view().items.is_empty());
}

#[test]
fn unfinished_playlist_offers_to_finish() {
    use kamerton_core::downloads::{Outcome, State};
    let dir = Dir::new("unfinished");
    let (a, _, store) = with_store(&dir);
    store.configure(|c| c.enabled = true);
    let mut rig = Rig::new(&[&a]);
    let model = rig.until("вход", |m| hero(m).is_some());
    rig.ui(Action::OpenCard(model.page.rows[0].index));
    rig.until("плейлист", |m| m.page.can_download);
    (0..16).for_each(|_| a.more_gate.open());
    rig.ui(Action::PageDownload);
    rig.until("размер", |m| m.downloads.prompt);
    rig.ui(Action::DownloadsAnswer(true));

    let job = store.claim().unwrap();
    store.release(&job.track.id, Outcome::Failed, "", None);
    finish(&store);
    let count = |state: State| store.view().items.iter().filter(|i| i.status.state == state).count();
    assert_eq!((count(State::Done), count(State::Failed)), (4, 1));

    rig.ui(Action::PageDownload);
    let model = rig.controller.model();
    assert!(model.page.unfinished && model.downloads.prompt && model.downloads.prompt_discard);
    assert!(model.downloads.prompt_text.contains("4") && model.downloads.prompt_text.contains("5"), "{}", model.downloads.prompt_text);
    // Докачалось, пока окно открыто: ответ всё равно не должен удалить музыку.
    store.retry(None);
    finish(&store);
    rig.ui(Action::DownloadsAnswer(true));
    assert_eq!(count(State::Done), 5);

    store.broken(&job.track.id);
    rig.ui(Action::PageDownload);
    rig.ui(Action::DownloadsDiscard);
    assert!(store.view().items.is_empty() && !rig.controller.model().page.kept);
}

#[test]
fn logout_removes_downloads_and_clear_asks_twice() {
    let dir = Dir::new("logout");
    let (a, b, store) = with_store(&dir);
    store.configure(|c| c.enabled = true);
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("вход", |m| hero(m).is_some());
    store.add([a.track("1"), a.track("2")], kamerton_core::downloads::Owner::Manual);
    finish(&store);
    rig.ui(Action::DownloadsClear);
    assert!(rig.controller.model().downloads.confirm_clear);
    assert_eq!(store.view().items.len(), 2);
    rig.ui(Action::DownloadsClear);
    assert!(store.view().items.is_empty());

    store.add([a.track("3")], kamerton_core::downloads::Owner::Manual);
    finish(&store);
    rig.ui(Action::Logout("a".into()));
    rig.ui(Action::Logout("a".into()));
    rig.until("выход", |_| store.view().items.is_empty());
    assert_eq!(std::fs::read_dir(dir.0.join("audio")).map_or(0, Iterator::count), 0, "файлов не осталось");
}

#[test]
fn most_played_are_downloaded_and_manual_ones_stay() {
    let dir = Dir::new("top");
    let (a, _, store) = with_store(&dir);
    store.configure(|c| c.enabled = true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    let day = listens::today();
    for _ in 0..3 {
        rig.controller.listens.add(&a.track("часто"), day);
    }
    rig.controller.listens.add(&a.track("редко"), day);
    store.add([a.track("сам")], kamerton_core::downloads::Owner::Manual);
    rig.ui(Action::DownloadsAuto);
    let names = |store: &kamerton_core::downloads::Store| store.view().items.into_iter().map(|i| i.track.title).collect::<Vec<_>>();
    assert_eq!(names(&store), ["сам", "часто"]);

    rig.ui(Action::Go(Screen::Library));
    rig.ui(Action::LibraryTab(TAB as i32));
    assert!(sections(&rig.controller.model()).len() >= 2);
    rig.ui(Action::DownloadsAuto);
    assert_eq!(names(&store), ["сам"]);
}

/// Запуск без сети: страница загрузок открыта, скачанный трек запускается.
#[test]
fn downloads_open_without_network() {
    let dir = Dir::new("offline");
    let (a, _, store) = with_store(&dir);
    store.configure(|c| c.enabled = true);
    let saved = dir.0.join("session.json");
    {
        let mut rig = Rig::with_data(&[&a], None, Some(saved.clone()), None);
        rig.until("вход", |m| hero(m).is_some());
        store.add([a.track("1")], kamerton_core::downloads::Owner::Manual);
        finish(&store);
        rig.settle(PAUSE);
    }
    a.offline.store(true, Ordering::SeqCst);
    let mut rig = Rig::with_data(&[&a], None, Some(saved), None);
    rig.until("нет сети", |m| m.page.status == PageStatus::Offline && m.downloads.any);
    rig.ui(Action::Go(Screen::Library));
    rig.ui(Action::LibraryTab(TAB as i32));
    assert_eq!(found(&rig.controller.model()), Some("1"));
    rig.ui(Action::PlayTrack(0));
    rig.until("играет", |m| m.player.has_track && m.player.playing);
}

#[test]
fn saved_lyrics_give_way_to_fresh_ones_but_not_to_poorer() {
    let dir = Dir::new("fresh-lyrics");
    let (a, _, store) = with_store(&dir);
    store.configure(|c| c.enabled = true);
    let id = a.track("1").id;
    let text = |source: &str, at_ms: Option<u64>| {
        let line = match at_ms {
            Some(at) => LyricLine::timed(at, source.to_owned()),
            None => LyricLine::plain(source),
        };
        Lyrics { lines: vec![line], source: source.to_owned() }
    };
    let online = Arc::new(Mutex::new(text("новый", Some(0))));
    let answer = online.clone();
    let finder: LyricsFinder = Arc::new(move |_, _| {
        let found = answer.lock().unwrap().clone();
        Box::pin(async move { Ok(Some(found)) })
    });
    let mut rig = Rig::with_finder(&[&a], Some(finder));
    rig.until("вход", |m| hero(m).is_some());
    store.add([a.track("1")], kamerton_core::downloads::Owner::Manual);
    finish(&store);
    store.save_lyrics(&id, Some(&text("старый", Some(0))));

    rig.controller.play("Тест".into(), vec![a.track("1")], 0, None, None);
    rig.until("свежий текст", |m| m.player.lyrics_source == "новый");
    assert_eq!(store.lyrics(&id), Some(Some(text("новый", Some(0)))));

    *online.lock().unwrap() = text("без времени", None);
    rig.controller.play("Тест".into(), vec![a.track("2")], 0, None, None);
    rig.until("другой трек", |m| m.player.lyrics_source == "без времени");
    rig.controller.play("Тест".into(), vec![a.track("1")], 0, None, None);
    rig.settle(PAUSE);
    assert_eq!(rig.controller.model().player.lyrics_source, "новый");
    assert_eq!(store.lyrics(&id), Some(Some(text("новый", Some(0)))));
}

/// Открыть карточку с главной.
fn open_hero(rig: &mut Rig) {
    rig.ui(Action::Go(Screen::Home));
    let key = rig.controller.model().page.rows.iter().find(|r| r.kind == RowKind::Hero).expect("карточка на главной").index;
    rig.ui(Action::OpenCard(key));
}

#[test]
fn reopened_page_is_instant_and_spends_nothing() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    (0..2).for_each(|_| a.more_gate.open());
    rig.until("все треки", |m| titles(m) == ["1", "2", "3", "4", "5"]);
    open_hero(&mut rig);
    let model = rig.controller.model();
    assert_eq!(titles(&model), ["1", "2", "3", "4", "5"], "показали сразу, без ожидания");
    rig.settle(PAUSE);
    assert_eq!((count(&a.calls.open), count(&a.calls.more), count(&a.calls.home)), (1, 2, 1));
}

#[test]
fn stale_page_is_shown_while_it_is_reread() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    (0..2).for_each(|_| a.more_gate.open());
    let all = ["1", "2", "3", "4", "5"];
    rig.until("все треки", |m| titles(m) == all);
    rig.controller.pages.age(Duration::from_secs(180));
    open_hero(&mut rig);
    assert_eq!(titles(&rig.controller.model()), all);
    assert_eq!(titles(&rig.settle(PAUSE)), all, "начало прежнее, хвост не трогаем");
    assert_eq!((count(&a.calls.open), count(&a.calls.more)), (2, 2));
    // Обновилась и память.
    open_hero(&mut rig);
    rig.settle(PAUSE);
    assert_eq!(count(&a.calls.open), 2);

    // Сервис недоступен: старая страница лучше ошибки.
    a.has_playlist.store(false, Ordering::SeqCst);
    rig.controller.pages.age(Duration::from_secs(180));
    open_hero(&mut rig);
    let model = rig.settle(PAUSE);
    assert_eq!(titles(&model), all);
    assert_eq!((count(&a.calls.open), model.toast.error), (3, None));
}

#[test]
fn half_loaded_page_continues_from_memory() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    open_hero(&mut rig);
    (0..4).for_each(|_| a.more_gate.open());
    rig.until("все треки", |m| titles(m) == ["1", "2", "3", "4", "5"]);
    assert_eq!(count(&a.calls.open), 1);
}

#[test]
fn play_button_uses_the_same_memory() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    (0..2).for_each(|_| a.more_gate.open());
    rig.until("все треки", |m| titles(m).len() == 5);
    rig.ui(Action::Go(Screen::Home));
    let key = rig.controller.model().page.rows[0].index;
    rig.ui(Action::PlayCard(key));
    rig.until("играет", |m| m.player.has_track);
    assert_eq!(queue(&rig), ["1", "2", "3", "4", "5"]);
    assert_eq!((count(&a.calls.open), count(&a.calls.more)), (1, 2));
}

#[test]
fn changed_playlist_is_forgotten() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    (0..2).for_each(|_| a.more_gate.open());
    rig.until("все треки", |m| titles(m).len() == 5);
    let playlist = rig.controller.top().collection.as_ref().unwrap().card.clone();
    // Пока плейлист закрыт, перечитывать его незачем: возьмём заново, когда откроют.
    rig.ui(Action::Back);
    let ticket = Ticket { service: "a".into(), seq: 0 };
    rig.controller.handle(Msg::Added(ticket, playlist, a.track("1").id, Ok(true)));
    open_hero(&mut rig);
    rig.until("заново", |m| titles(m) == ["1", "2"]);
    assert_eq!(count(&a.calls.open), 2);
}

#[test]
fn picker_marks_playlists_that_have_the_track() {
    let a = Fake::new("a", "A", true);
    a.has_library.store(true, Ordering::SeqCst);
    let mut rig = open_playlist(&a);
    let pick = |rig: &mut Rig, index: i32| {
        rig.ui(Action::Menu { index, x: 0.0, y: 0.0 });
        rig.ui(Action::ChoosePlaylist);
        rig.until("плейлисты", |m| m.menu.playlists.len() == 2);
        rig.settle(PAUSE).menu.playlists
    };
    let key = |list: &[super::model::CardSpec], title: &str| list.iter().find(|c| c.title == title).unwrap().key;

    let list = pick(&mut rig, 1);
    assert_eq!(list.iter().filter(|c| c.added).map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Мой"]);
    // Нажатие на уже отмеченный плейлист убирает трек из него, снимает галочку и не закрывает меню.
    rig.ui(Action::AddTo(key(&list, "Мой")));
    let model = rig.until("убран", |m| m.toast.text.contains("Убрано из «Мой»"));
    assert!(model.menu.open);
    assert!(!model.menu.playlists.iter().find(|c| c.title == "Мой").unwrap().added);
    assert_eq!(*a.removed.lock().unwrap(), [("my".to_owned(), "2".to_owned())]);

    // Здесь трек есть, но узнаём об этом только из ответа: меню всё ещё открыто, галочка появляется.
    rig.ui(Action::AddTo(key(&list, "Другой")));
    let model = rig.until("ответ", |m| m.toast.text.contains("Другой"));
    assert!(model.toast.text.contains("Уже в") && model.toast.error.is_none(), "{:?}", model.toast);
    assert!(model.menu.open);
    assert!(model.menu.playlists.iter().find(|c| c.title == "Другой").unwrap().added);
    assert_eq!(*a.added.lock().unwrap(), [("other".to_owned(), "2".to_owned())]);

    // При ошибке удаления галочка возвращается на место.
    a.like_fails.store(true, Ordering::SeqCst);
    rig.ui(Action::AddTo(key(&list, "Другой")));
    let model = rig.until("ошибка удаления", |m| m.toast.error.is_some());
    assert!(model.menu.open);
    assert!(model.menu.playlists.iter().find(|c| c.title == "Другой").unwrap().added);
    a.like_fails.store(false, Ordering::SeqCst);

    // Кнопка сохранения на строке трека открывает то же меню и позволяет добавить в несколько плейлистов подряд.
    rig.ui(Action::MenuClose);
    rig.ui(Action::SaveTrack { index: 0, x: 0.0, y: 0.0 });
    let model = rig.until("плейлисты строки", |m| m.menu.open && m.menu.saving && m.menu.playlists.len() == 2);
    let list = rig.settle(PAUSE).menu.playlists;
    assert!(model.menu.can_like && list.iter().all(|c| !c.added));
    rig.ui(Action::AddTo(key(&list, "Мой")));
    let after_first = rig.until("добавлен", |m| m.toast.text.contains("Добавлено в «Мой»"));
    assert!(after_first.menu.open, "меню не закрывается после добавления в первый плейлист");
    assert!(after_first.menu.playlists.iter().find(|c| c.title == "Мой").unwrap().added);
    rig.ui(Action::AddTo(key(&list, "Другой")));
    let after_second = rig.until("добавлен во второй", |m| m.toast.text.contains("Другой"));
    assert!(after_second.menu.open);
    assert!(after_second.menu.playlists.iter().all(|c| c.added));
}

#[test]
fn track_is_removed_from_own_playlist() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    (0..2).for_each(|_| a.more_gate.open());
    rig.until("все треки", |m| titles(m).len() == 5);

    // Не вышло — список прежний.
    a.like_fails.store(true, Ordering::SeqCst);
    rig.ui(Action::Menu { index: 0, x: 0.0, y: 0.0 });
    assert!(rig.controller.model().menu.can_remove);
    rig.ui(Action::MenuRemove);
    let model = rig.until("ошибка", |m| m.toast.error.is_some());
    assert_eq!(titles(&model).len(), 5);

    a.like_fails.store(false, Ordering::SeqCst);
    rig.ui(Action::Menu { index: 0, x: 0.0, y: 0.0 });
    rig.ui(Action::MenuRemove);
    let model = rig.until("убран", |m| titles(m) == ["2", "3", "4", "5"]);
    assert!(model.toast.text.contains("Убрано из"), "{:?}", model.toast);
    let open = rig.controller.top().collection.as_ref().unwrap().card.id.raw.clone();
    assert_eq!(*a.removed.lock().unwrap(), [(open, "1".to_owned())]);
    // Прежняя страница забыта вместе с треком.
    rig.ui(Action::Back);
    open_hero(&mut rig);
    rig.until("заново", |m| titles(m) == ["2"]);
}

/// Список ещё не догружен: его хвост сдвинулся, поэтому страницу перечитываем.
#[test]
fn removal_from_half_loaded_playlist_rereads_it() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    rig.ui(Action::Menu { index: 0, x: 0.0, y: 0.0 });
    rig.ui(Action::MenuRemove);
    rig.until("убран", |m| titles(m) == ["2"]);
    (0..4).for_each(|_| a.more_gate.open());
    rig.until("все треки", |m| titles(m) == ["2", "3", "4", "5"]);
    assert_eq!(count(&a.calls.open), 2);
}

#[test]
fn like_forgets_liked_tracks() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    let liked = Collection {
        id: MediaId::new("a", Kind::Playlist, LIKED_RAW),
        title: "Любимые".into(),
        subtitle: String::new(),
        track_count: None,
        artwork: Artwork::default(),
        url: None,
    };
    rig.controller.open(liked.clone());
    rig.until("любимые", |m| titles(m) == ["1"]);
    let key = rig.controller.page_key(What::Collection(liked.id)).unwrap();
    assert!(rig.controller.pages.collection(&key).is_some());
    rig.controller.toggle_like(MediaId::new("a", Kind::Track, "новая"));
    rig.settle(PAUSE);
    assert!(rig.controller.pages.collection(&key).is_none());
}

#[test]
fn memory_survives_switch_but_not_logout() {
    let (a, b) = (Fake::new("a", "A", true), Fake::new("b", "B", true));
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("главная A", |m| hero(m) == Some("Главная A"));
    rig.ui(Action::Select("b".into()));
    rig.until("главная B", |m| hero(m) == Some("Главная B"));
    rig.ui(Action::Select("a".into()));
    rig.until("главная A", |m| hero(m) == Some("Главная A"));
    rig.settle(PAUSE);
    assert_eq!(count(&a.calls.home), 1);

    let key = rig.controller.page_key(What::Home(None)).unwrap();
    rig.ui(Action::Logout("a".into()));
    rig.ui(Action::Logout("a".into()));
    rig.until("переход в B", |m| m.service_name == "B");
    assert!(rig.controller.pages.home(&key).is_none());
    assert_eq!(count(&b.calls.home), 1);
}

#[test]
fn search_and_related_are_remembered() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    rig.ui(Action::Go(Screen::Search));
    for query in ["раз", "два", " Раз "] {
        rig.ui(Action::Query(query.into()));
        rig.ui(Action::QueryAccepted);
        rig.until("нашли", |m| found(m) == Some(query.trim().to_lowercase().as_str()));
    }
    assert_eq!(count(&a.calls.search), 2);

    for _ in 0..2 {
        rig.controller.open_related(a.track("песня"));
        rig.until("похожее", |m| titles(m) == ["sim1", "sim2"]);
        rig.ui(Action::Back);
    }
    assert_eq!(count(&a.calls.related), 1);
}

#[test]
fn old_home_is_refreshed_when_returning() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    rig.ui(Action::Go(Screen::Search));
    rig.ui(Action::Go(Screen::Home));
    rig.settle(PAUSE);
    assert_eq!(count(&a.calls.home), 1);
    rig.controller.pages.age(Duration::from_secs(20 * 60));
    rig.ui(Action::Go(Screen::Search));
    rig.ui(Action::Go(Screen::Home));
    assert!(hero(&rig.controller.model()).is_some(), "старая главная остаётся на экране");
    rig.settle(PAUSE);
    assert_eq!(count(&a.calls.home), 2);

    // Фильтр туда и обратно.
    rig.ui(Action::HomeChip("p:relax".into()));
    rig.until("релакс", |m| titles(m) == ["calm1"]);
    rig.ui(Action::HomeChip("p:relax".into()));
    assert!(hero(&rig.controller.model()).is_some());
    rig.settle(PAUSE);
    assert_eq!(count(&a.calls.home), 3);
}

#[test]
fn lower_shelves_load_only_when_reached() {
    let a = Fake::new("a", "A", true);
    a.has_late.store(true, Ordering::SeqCst);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    rig.controller.open_related(a.track("песня"));
    rig.until("похожее", |m| titles(m) == ["sim1", "sim2"]);
    rig.settle(PAUSE);
    assert_eq!(count(&a.calls.late), 0, "до низа ещё не долистали");
    let more = |m: &Model| m.page.rows.iter().any(|r| r.kind == RowKind::More);
    assert!(more(&rig.controller.model()));
    rig.ui(Action::LoadMore);
    rig.ui(Action::LoadMore);
    rig.settle(PAUSE);
    assert!(!more(&rig.controller.model()));
    assert_eq!(count(&a.calls.late), 1);

    // Полка осталась в памяти вместе со страницей.
    rig.ui(Action::Back);
    rig.controller.open_related(a.track("песня"));
    assert!(!more(&rig.controller.model()));
    // И не пропадает, когда страницу перечитали.
    rig.ui(Action::Back);
    rig.controller.pages.age(Duration::from_secs(2 * 60 * 60));
    rig.controller.open_related(a.track("песня"));
    rig.settle(PAUSE);
    assert_eq!(count(&a.calls.related), 2);
    assert!(!more(&rig.controller.model()));
    rig.ui(Action::Back);
    rig.controller.open_related(a.track("песня"));
    assert!(!more(&rig.controller.model()), "и в памяти тоже");
    assert_eq!(count(&a.calls.late), 1);
}

#[test]
fn obsolete_search_is_dropped() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    rig.ui(Action::Go(Screen::Search));
    rig.ui(Action::Query("медленно".into()));
    rig.ui(Action::QueryAccepted);
    rig.settle(PAUSE);
    assert_eq!(count(&a.calls.search), 1);
    rig.ui(Action::Query("быстро".into()));
    rig.ui(Action::QueryAccepted);
    rig.until("нашли", |m| found(m) == Some("быстро"));
    a.search_gate.open();
    rig.settle(PAUSE);
    assert_eq!(count(&a.calls.slow_done), 0, "прежний поиск бросили на полпути");
}

#[test]
fn pages_survive_restart_but_not_logout() {
    let temp = crate::disk::Temp::new("controller");
    let a = Fake::new("a", "A", true);
    let start = || {
        let mut rig = Rig::with_data(&[&a], None, None, Some(temp.0.clone()));
        rig.until("главная", |m| hero(m).is_some());
        rig
    };
    let mut rig = start();
    rig.controller.open_related(a.track("песня"));
    rig.until("похожее", |m| titles(m) == ["sim1", "sim2"]);
    rig.controller.flush_pages();
    drop(rig);
    let saved = || std::fs::read_dir(temp.0.join("cache/pages")).unwrap().count();
    assert_eq!(saved(), 2);

    let mut rig = start();
    rig.controller.open_related(a.track("песня"));
    assert_eq!(titles(&rig.controller.model()), ["sim1", "sim2"]);
    rig.settle(PAUSE);
    assert_eq!((count(&a.calls.home), count(&a.calls.related)), (1, 1), "после перезапуска в сеть не ходили");

    rig.ui(Action::Logout("a".into()));
    rig.ui(Action::Logout("a".into()));
    rig.settle(PAUSE);
    assert_eq!(count(&a.logouts), 1);
    assert_eq!(saved(), 0, "вышли, и страниц аккаунта на диске нет");
}

#[test]
fn navigation_tells_where_the_page_comes_from() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    let mut last = rig.controller.model().turn;
    assert_eq!(last.1, Turn::Forward, "плейлист открыт с главной");
    let mut turned = |rig: &mut Rig, action: Action| {
        rig.ui(action);
        let turn = rig.controller.model().turn;
        let moved = turn.0 != last.0;
        last = turn;
        moved.then_some(turn.1)
    };
    assert_eq!(turned(&mut rig, Action::Back), Some(Turn::Back));
    assert_eq!(turned(&mut rig, Action::Go(Screen::Home)), None, "уже на главной");
    assert_eq!(turned(&mut rig, Action::Go(Screen::Library)), Some(Turn::Right));
    assert_eq!(turned(&mut rig, Action::LibraryTab(2)), Some(Turn::InnerRight));
    assert_eq!(turned(&mut rig, Action::LibraryTab(2)), None);
    assert_eq!(turned(&mut rig, Action::LibraryTab(1)), Some(Turn::InnerLeft));
    assert_eq!(turned(&mut rig, Action::Go(Screen::Search)), Some(Turn::Left));
    assert_eq!(turned(&mut rig, Action::Query("песня".into())), None, "набор текста ничего не двигает");
    assert_eq!(turned(&mut rig, Action::Go(Screen::Stats)), Some(Turn::Right));
    assert_eq!(turned(&mut rig, Action::Go(Screen::Settings)), Some(Turn::Right));
    assert_eq!(turned(&mut rig, Action::Go(Screen::Stats)), Some(Turn::Left), "статистика стоит перед настройками");
    assert_eq!(rig.controller.model().section, Screen::Stats, "подсвечена своя вкладка");
    assert_eq!(turned(&mut rig, Action::Back), Some(Turn::Left));
    assert_eq!(rig.controller.model().screen, Screen::Home, "назад с вкладки ведёт на главную");
}

/// Плеер знает, куда едет трек: вперёд, назад, а перемотка и пауза ничего не двигают.
#[test]
fn track_change_tells_its_direction() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| m.service_name == "A");
    let tracks = vec![a.track("1"), a.track("2"), a.track("3")];
    rig.controller.play("Тест".into(), tracks, 0, None, None);
    let first = rig.until("первый", |m| m.player.title == "1").swap;
    rig.ui(Action::Next);
    let second = rig.until("второй", |m| m.player.title == "2").swap;
    assert_eq!(second, (first.0 + 1, false));
    rig.ui(Action::Next);
    assert_eq!(rig.until("третий", |m| m.player.title == "3").swap, (first.0 + 2, false));
    rig.ui(Action::PreviousTrack);
    assert_eq!(rig.until("снова второй", |m| m.player.title == "2").swap, (first.0 + 3, true));
    rig.ui(Action::Toggle);
    assert_eq!(rig.settle(PAUSE).swap.0, first.0 + 3);
}

#[test]
fn column_sort_cycles_three_states_and_sorts_by_plays() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    (0..8).for_each(|_| a.more_gate.open());
    rig.until("весь список", |m| titles(m).len() == 5);

    let day = listens::today();
    for _ in 0..3 {
        rig.controller.listens.add(&a.track("4"), day);
    }
    rig.controller.listens.add(&a.track("2"), day);

    // 1-й клик по прослушиваниям — больше сверху; 2-й — меньше сверху; 3-й — сброс к порядку списка.
    rig.ui(Action::Sort(SortKey::Plays));
    assert_eq!(titles(&rig.controller.model()), ["4", "2", "1", "3", "5"]);
    rig.ui(Action::Sort(SortKey::Plays));
    assert_eq!(titles(&rig.controller.model()), ["2", "4", "1", "3", "5"]);
    rig.ui(Action::Sort(SortKey::Plays));
    assert_eq!(titles(&rig.controller.model()), ["1", "2", "3", "4", "5"]);
}

#[test]
fn track_columns_toggle_resize_reset_and_escape() {
    let a = Fake::new("a", "A", true);
    let mut rig = open_playlist(&a);
    let model = rig.controller.model();
    assert!(model.track_columns.show_artist && model.track_columns.show_album && !model.track_columns.show_added);

    rig.ui(Action::ColumnsMenuOpen { x: 420.0, y: 120.0 });
    assert!(rig.controller.model().track_columns.menu_open);
    rig.ui(Action::ColumnToggle(3));
    rig.ui(Action::ColumnToggle(1));
    let model = rig.controller.model();
    assert!(model.track_columns.menu_open, "переключение колонки не закрывает меню");
    assert!(!model.track_columns.show_artist && model.track_columns.show_added);

    // Esc закрывает меню колонок, оставаясь на странице.
    rig.ui(Action::Back);
    let model = rig.controller.model();
    assert!(!model.track_columns.menu_open);
    assert_eq!(model.screen, Screen::Collection);

    rig.ui(Action::ColumnsSaveWidths([360.0, 150.0, 210.0, 110.0, 80.0, 140.0]));
    let model = rig.controller.model();
    assert_eq!((model.track_columns.w_title, model.track_columns.w_album), (360.0, 210.0));

    rig.ui(Action::ColumnsReset);
    let model = rig.controller.model();
    assert!(model.track_columns.show_artist && !model.track_columns.show_added);
    assert_eq!(model.track_columns.w_title, prefs::TrackColumnsPref::default().w_title);
}

// ---------- клипы и анимированные обложки ----------

fn clip(url: &str) -> Clip {
    Clip { url: url.into(), headers: Vec::new(), width: 640, height: 360, fps: 25, segments: Vec::new() }
}

/// Сервис с клипами, анимированная обложка для любого трека, кроме «пусто», и окно телефона.
fn film_rig(signed: &[&Arc<Fake>]) -> Rig {
    let mut rig = Rig::new(signed);
    let covers: film::MotionFinder = Arc::new(|track, side| {
        Box::pin(async move { Ok((track.title != "пусто").then(|| Moving::Cover { file: track.title.into(), side, fps: 24 })) })
    });
    rig.controller.set_video(true, Some(covers));
    rig.controller.set_scale(1.0);
    rig.ui(Action::Resized { width: 400.0, height: 800.0 });
    rig.until("вход", |m| hero(m).is_some());
    rig
}

fn with_clips(id: &'static str) -> Arc<Fake> {
    let mut fake = Fake::new(id, "A", true);
    Arc::get_mut(&mut fake).unwrap().info.capabilities.clips = true;
    fake
}

fn shown(model: &Model) -> Option<&Moving> {
    model.film.as_ref().map(|f| &*f.moving)
}

fn is_clip(model: &Model, url: &str) -> bool {
    matches!(shown(model), Some(Moving::Clip(c)) if c.url == url)
}

fn is_cover(model: &Model) -> bool {
    matches!(shown(model), Some(Moving::Cover { .. }))
}

#[test]
fn clip_loads_only_while_its_place_is_visible_and_playing() {
    let a = with_clips("a");
    *a.clip.lock().unwrap() = Ok(Some(clip("1")));
    let sizes = || a.clip_sizes.lock().unwrap().clone();
    let mut rig = film_rig(&[&a]);
    rig.controller.play("Тест".into(), vec![a.track("песня"), a.track("другая")], 0, None, None);
    rig.until("играет", |m| m.player.playing);
    assert_eq!(shown(&rig.settle(PAUSE)), None);
    assert!(sizes().is_empty(), "плеер закрыт — трафик не тратим");

    rig.ui(Action::OpenPlayer(true));
    let model = rig.until("клип", |m| is_clip(m, "1"));
    let film = model.film.unwrap();
    assert_eq!((film.track, sizes()), (a.track("песня").id, vec![360]));

    rig.ui(Action::OpenPlayer(false));
    assert!(rig.controller.model().film.is_none(), "картинку не видно");
    rig.ui(Action::OpenPlayer(true));
    let model = rig.settle(PAUSE);
    assert_eq!((model.film.unwrap().seq, sizes().len()), (film.seq, 1), "второй раз не ищем");

    // На большом экране нужна картинка крупнее, а прежняя идёт, пока новой нет.
    *a.clip.lock().unwrap() = Ok(Some(clip("крупный")));
    rig.ui(Action::Resized { width: 1600.0, height: 1000.0 });
    assert!(is_clip(&rig.controller.model(), "1"));
    rig.until("крупный клип", |m| is_clip(m, "крупный"));
    assert_eq!(sizes(), [360, 480]);

    *a.clip.lock().unwrap() = Ok(None);
    rig.ui(Action::Next);
    assert!(!is_clip(&rig.until("другой трек", |m| m.player.title == "другая"), "крупный"), "чужой клип сразу убираем");
    rig.until("обложка", is_cover);
}

#[test]
fn broken_clip_is_retried_once_then_replaced_by_the_cover() {
    let a = with_clips("a");
    *a.clip.lock().unwrap() = Ok(Some(clip("1")));
    let mut rig = film_rig(&[&a]);
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);
    rig.until("играет", |m| m.player.playing);
    rig.ui(Action::OpenPlayer(true));
    let first = rig.until("клип", |m| is_clip(m, "1")).film.unwrap().seq;

    rig.controller.handle(Msg::FilmFailed(first));
    let second = rig.until("клип ещё раз", |m| is_clip(m, "1") && m.film.as_ref().unwrap().seq != first).film.unwrap().seq;
    rig.controller.handle(Msg::FilmFailed(first));
    assert!(is_clip(&rig.controller.model(), "1"), "поздняя жалоба на прежний показ ничего не меняет");

    rig.controller.handle(Msg::FilmFailed(second));
    let third = rig.until("обложка", is_cover).film.unwrap().seq;
    rig.controller.handle(Msg::FilmFailed(third));
    assert_eq!(shown(&rig.settle(PAUSE)), None, "дальше обычная обложка без повторов");
    assert_eq!(a.clip_sizes.lock().unwrap().len(), 2);
}

#[test]
fn clips_and_covers_are_switched_separately() {
    let a = with_clips("a");
    *a.clip.lock().unwrap() = Err(Error::Offline);
    let mut rig = film_rig(&[&a]);
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);
    rig.until("играет", |m| m.player.playing);
    rig.ui(Action::OpenPlayer(true));
    rig.until("без клипа — обложка", is_cover);
    *a.clip.lock().unwrap() = Ok(Some(clip("1")));

    rig.ui(Action::ToggleMotion);
    let model = rig.until("клип", |m| is_clip(m, "1"));
    assert!(model.settings.has_clips && model.settings.clips && !model.settings.motion);
    rig.ui(Action::ToggleClips);
    assert_eq!(shown(&rig.settle(PAUSE)), None);
    rig.ui(Action::ToggleMotion);
    rig.until("только обложка", is_cover);
    assert_eq!(a.clip_sizes.lock().unwrap().len(), 2, "выключенные клипы не ищем");
}

#[test]
fn service_without_clips_keeps_the_still_cover() {
    let a = Fake::new("a", "A", true);
    let mut rig = film_rig(&[&a]);
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);
    rig.until("играет", |m| m.player.playing);
    rig.ui(Action::OpenPlayer(true));
    let model = rig.settle(PAUSE);
    assert_eq!(shown(&model), None);
    assert!(!model.settings.has_clips && a.clip_sizes.lock().unwrap().is_empty());
}

#[test]
fn fade_settings_are_offered_only_where_we_play_the_sound() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    let model = rig.until("вход", |m| m.service_name == "A");
    assert!(!model.settings.has_fades && model.settings.no_fades);

    assert!(model.settings.smooth, "плавная пауза включена сразу");
    assert_eq!(model.settings.crossfade, 0);
    rig.ui(Action::ToggleSmooth);
    rig.ui(Action::SetCrossfade(99));
    let model = rig.controller.model();
    assert!(!model.settings.smooth);
    assert_eq!(model.settings.crossfade, 12, "длиннее предела не бывает");
}

/// Записать в историю: `(название, сколько дней назад, сколько раз)`.
fn heard(rig: &mut Rig, service: &Fake, plays: &[(&str, u32, u32)]) {
    let today = listens::today();
    for &(title, ago, times) in plays {
        (0..times).for_each(|_| rig.controller.listens.add(&service.track(title), today - ago));
    }
}

fn kinds(model: &Model) -> Vec<RowKind> {
    model.page.rows.iter().map(|r| r.kind).collect()
}

fn stats(rig: &mut Rig) -> StatsModel {
    rig.controller.model().stats.expect("открыта вкладка статистики")
}

fn top_titles(stats: &StatsModel) -> Vec<&str> {
    stats.tracks.iter().map(|t| t.title.as_str()).collect()
}

#[test]
fn statistics_follow_the_chosen_period() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    rig.ui(Action::Go(Screen::Stats));
    assert_eq!(kinds(&rig.controller.model()), [RowKind::StatsEmpty]);

    heard(&mut rig, &a, &[("новое", 0, 2), ("давнее", 20, 3)]);
    let month = stats(&mut rig);
    // Пять треков по 200 секунд — почти 17 минут.
    assert_eq!((month.period, month.hours, month.minutes), (1, 0, 17));
    assert_eq!(month.facts.iter().map(|f| f.value.as_str()).collect::<Vec<_>>(), ["5", "2", "0", "2"]);
    assert_eq!(top_titles(&month), ["давнее", "новое"]);
    assert_eq!((month.bars.len(), month.loudest, month.bars[9].share, month.scale_top.as_str()), (30, 9, 0.3, "10"));

    rig.ui(Action::StatsPeriod(0));
    let model = rig.controller.model();
    assert_eq!(model.turn.1, Turn::InnerLeft);
    let week = model.stats.unwrap();
    assert_eq!((week.period, week.bars.len(), top_titles(&week)), (0, 7, vec!["новое"]));

    rig.ui(Action::StatsPeriod(2));
    assert_eq!(rig.controller.model().turn.1, Turn::InnerRight);
    let quarter = stats(&mut rig);
    assert_eq!((quarter.bars.len(), quarter.compare), (13, rig.controller.catalog.get("stats-all-history")));

    rig.ui(Action::Go(Screen::Home));
    assert!(rig.controller.model().stats.is_none());
    rig.ui(Action::Go(Screen::Stats));
    assert_eq!(stats(&mut rig).period, 2, "выбранный период запоминается");
}

#[test]
fn statistics_tell_when_the_period_is_silent() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    heard(&mut rig, &a, &[("давнее", 20, 3)]);
    rig.ui(Action::Go(Screen::Stats));
    rig.ui(Action::StatsPeriod(0));
    let model = rig.controller.model();
    assert_eq!(kinds(&model), [RowKind::StatsHead, RowKind::Message]);
    let week = model.stats.unwrap();
    assert!(!week.can_play && week.compare.is_empty() && week.loudest == -1);
}

#[test]
fn top_plays_from_the_chosen_track_and_as_a_whole() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    heard(&mut rig, &a, &[("1", 0, 7), ("2", 0, 6), ("3", 0, 5), ("4", 0, 4), ("5", 0, 3), ("6", 0, 2), ("7", 0, 1)]);
    rig.ui(Action::Go(Screen::Stats));
    assert_eq!(top_titles(&stats(&mut rig)), ["1", "2", "3", "4", "5"]);

    rig.ui(Action::Menu { index: 1, x: 0.0, y: 0.0 });
    assert_eq!(rig.controller.model().menu.title, "2");
    rig.ui(Action::MenuClose);

    let title = rig.controller.catalog.get("stats-queue-month");
    rig.ui(Action::PlayTrack(2));
    let model = rig.until("играет третий", |m| m.player.title == "3" && m.context == title);
    assert!(queue(&rig).starts_with(&["3", "4", "5", "6", "7"].map(String::from)), "{:?}", queue(&rig));
    assert_eq!(model.screen, Screen::Stats);

    rig.ui(Action::PlayAll { shuffle: false });
    rig.until("играет весь топ", |m| m.player.title == "1" && m.context == title);
    assert!(queue(&rig).starts_with(&["1", "2", "3", "4", "5", "6", "7"].map(String::from)), "{:?}", queue(&rig));
}

#[test]
fn statistics_belong_to_the_service_and_go_with_the_account() {
    let (a, b) = (Fake::new("a", "A", true), Fake::new("b", "B", true));
    let mut rig = Rig::new(&[&a, &b]);
    rig.until("вход", |m| m.service_name == "A" && hero(m).is_some());
    heard(&mut rig, &a, &[("а", 0, 1)]);
    heard(&mut rig, &b, &[("бэ", 0, 1)]);
    rig.ui(Action::Go(Screen::Stats));
    assert_eq!(top_titles(&stats(&mut rig)), ["а"]);

    rig.ui(Action::Select("b".into()));
    rig.until("сервис B", |m| m.service_name == "B");
    rig.ui(Action::Go(Screen::Stats));
    assert_eq!(top_titles(&stats(&mut rig)), ["бэ"]);

    rig.ui(Action::Logout("b".into()));
    rig.ui(Action::Logout("b".into()));
    rig.until("снова A", |m| m.service_name == "A");
    let blocked = Default::default();
    assert!(rig.controller.listens.report("b", listens::Period::Month, listens::today(), &blocked).is_none());
    rig.ui(Action::Go(Screen::Stats));
    assert_eq!(top_titles(&stats(&mut rig)), ["а"]);
}

/// История лежит на устройстве, поэтому без сети вкладка открывается и играет.
#[test]
fn statistics_open_without_network() {
    let dir = Dir::new("stats-offline");
    let (a, _, _) = with_store(&dir);
    let saved = dir.0.join("session.json");
    {
        let mut rig = Rig::with_data(&[&a], None, Some(saved.clone()), None);
        rig.until("вход", |m| hero(m).is_some());
        rig.settle(PAUSE);
    }
    a.offline.store(true, Ordering::SeqCst);
    let mut rig = Rig::with_data(&[&a], None, Some(saved), None);
    rig.until("нет сети", |m| m.page.status == PageStatus::Offline);
    heard(&mut rig, &a, &[("1", 0, 1)]);
    rig.ui(Action::Go(Screen::Stats));
    let model = rig.controller.model();
    assert_eq!(model.page.status, PageStatus::Ready);
    assert_eq!(top_titles(&model.stats.unwrap()), ["1"]);
}

#[test]
fn statistics_lead_to_artists_and_albums() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    let mut track = a.track("1");
    track.artists = vec![kamerton_core::ArtistRef { name: "Анна".into(), id: Some(MediaId::new("a", Kind::Artist, "anna")) }];
    (track.album, track.album_id) = (Some("Полдень".into()), Some(MediaId::new("a", Kind::Album, "noon")));
    (0..2).for_each(|_| rig.controller.listens.add(&track, listens::today()));
    rig.ui(Action::Go(Screen::Stats));

    let model = rig.controller.model();
    let artist = model.stats.as_ref().unwrap().artists[0].clone();
    assert_eq!((artist.title.as_str(), artist.count.as_str(), artist.share), ("Анна", "2", 1.0));
    let albums = &model.page.rows.iter().find(|r| r.kind == RowKind::CardCarousel).unwrap().cards;
    assert_eq!((albums[0].title.as_str(), albums[0].info.clone()), ("Полдень", rig.controller.catalog.count("count-plays", 2)));

    rig.ui(Action::OpenCard(albums[0].key));
    assert_eq!(rig.controller.model().screen, Screen::Collection);
    rig.ui(Action::Back);
    rig.ui(Action::OpenCard(artist.index));
    assert_eq!(rig.controller.model().screen, Screen::Collection);
}

#[test]
fn counted_listen_refreshes_the_open_statistics() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| hero(m).is_some());
    heard(&mut rig, &a, &[("1", 0, 1)]);
    rig.ui(Action::Go(Screen::Stats));
    rig.ui(Action::PlayTrack(0));
    rig.until("играет", |m| m.player.has_track && m.player.playing);

    // Движок теста только буферизует, поэтому «звучит» задаём сами. Трек короткий, чтобы не ждать
    // половину настоящего. Повторное состояние меняет один лишь счётчик прослушиваний.
    let state = PlayerState { buffering: false, duration_ms: Some(40), ..rig.controller.player.clone() };
    rig.controller.handle(Msg::State(Box::new(state.clone())));
    std::thread::sleep(Duration::from_millis(30));
    assert!(rig.controller.handle(Msg::State(Box::new(state))), "модель надо пересобрать");
    assert_eq!(stats(&mut rig).facts[0].value, "2");
}

#[test]
fn effects_screen_opens_over_settings_and_switches_whole_groups() {
    let a = Fake::new("a", "A", true);
    let mut rig = Rig::new(&[&a]);
    rig.until("вход", |m| m.service_name == "A");
    rig.ui(Action::Go(Screen::Settings));
    rig.ui(Action::Go(Screen::Effects));
    let model = rig.controller.model();
    assert_eq!(model.screen, Screen::Effects);
    assert_eq!(model.section, Screen::Settings, "в меню остаются настройки");

    let on = |model: &Model, group| model.settings.effect_list.iter().filter(|e| e.group == group && e.enabled).count();
    let (feelings, nature) = (on(&model, Group::Feelings), on(&model, Group::Nature));
    assert!(feelings > 0 && nature > 0);
    rig.ui(Action::ToggleEffect("love".into()));
    rig.ui(Action::SetEffectGroup(Group::Feelings, false));
    let model = rig.controller.model();
    assert_eq!((on(&model, Group::Feelings), on(&model, Group::Nature)), (0, nature));
    rig.ui(Action::SetEffectGroup(Group::Feelings, true));
    assert_eq!(on(&rig.controller.model(), Group::Feelings), feelings, "включились все, и выключенный по отдельности тоже");

    rig.ui(Action::Back);
    assert_eq!(rig.controller.model().screen, Screen::Settings);
}
