//! Контроллер с настоящей сессией и выдуманными сервисами.
//! Задержки заданы воротами: тест сам решает, когда придёт ответ.

use super::{model::Model, *};
use crate::ui::{ErrorKind, LyricsState, PageStatus, RowKind};
use async_trait::async_trait;
use kamerton_core::*;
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
    more_gate: Arc<Gate>,
    more_fails: AtomicUsize,
}

impl Fake {
    fn new(id: &'static str, name: &'static str, signed_in: bool) -> Arc<Self> {
        Arc::new(Self {
            info: ServiceInfo {
                id,
                name,
                login_hint: "",
                capabilities: Capabilities { library: true, likes: true, edit_playlists: true, lyrics: false, radio: true, related: true },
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
            more_gate: Gate::new(),
            more_fails: AtomicUsize::new(0),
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
        Ok(self.state())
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

    async fn home(&self) -> Result<Vec<Shelf>> {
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

    async fn related(&self, _track: &MediaId) -> Result<Vec<Shelf>> {
        Ok(vec![Shelf::tracks("@shelf-similar-tracks", vec![self.track("sim1"), self.track("sim2")])])
    }

    async fn search(&self, query: &str) -> Result<SearchResults> {
        if query.starts_with("медленно") {
            self.search_gate.pass().await;
        }
        Ok(SearchResults { tracks: vec![self.track(query)], collections: Vec::new() })
    }

    async fn open(&self, id: &MediaId) -> Result<CollectionPage> {
        if !self.has_playlist.load(Ordering::SeqCst) {
            return Err(Error::Offline);
        }
        let info = Collection {
            id: id.clone(),
            title: "Список".into(),
            subtitle: String::new(),
            track_count: Some(6),
            artwork: Artwork::default(),
            url: None,
        };
        let tracks = vec![self.track("1"), self.track("2")];
        Ok(CollectionPage { info, tracks, next: Some("2".into()), shelves: Vec::new() })
    }

    async fn open_more(&self, _id: &MediaId, next: &str) -> Result<Page<Track>> {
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
            _ => Ok(LibraryPage::Collections(Page { items: Vec::new(), next: None })),
        }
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
    async fn load(&self, _track: &Track, _position_ms: u64, _play: bool) -> Result<()> {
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
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let backends = services
            .iter()
            .map(|s| Backend { service: (*s).clone(), engine: Arc::new(Quiet { service: (*s).clone(), events: broadcast::channel(8).0 }) })
            .collect();
        let session = {
            let _guard = runtime.enter();
            Session::start(backends, None)
        };
        let (tx, inbox) = mpsc::channel();
        let sink: Sink = Arc::new(move |msg| {
            let _ = tx.send(msg);
        });
        let mut controller = Controller::new(session, runtime.handle().clone(), sink, Arc::default(), None, None, finder);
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
    p.current.iter().chain(p.upcoming.iter()).map(|i| i.track.title.clone()).collect()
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
            let lines = vec![LyricLine { at_ms: Some(0), text: format!("слова {}", track.title) }];
            Ok(Some(Lyrics { lines, source: "база".into() }))
        })
    });
    let mut rig = Rig::with_finder(&[&a], Some(finder));
    rig.until("вход", |m| hero(m).is_some());
    rig.controller.play("Тест".into(), vec![a.track("песня")], 0, None, None);
    let model = rig.until("текст", |m| m.player.lyrics_state == LyricsState::Synced);
    assert_eq!((model.player.lyrics, model.player.lyrics_source), (vec!["слова песня".to_owned()], "база".into()));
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
