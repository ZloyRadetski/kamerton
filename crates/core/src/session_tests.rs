use super::*;
use crate::{AuthState, CollectionPage, LoginInput, LoginProgress, LoginStep, SearchResults, ServiceInfo, Shelf, queue::tests::track};
use async_trait::async_trait;
use std::sync::Mutex;

struct FakeService(ServiceInfo);

#[async_trait]
impl Service for FakeService {
    fn info(&self) -> &ServiceInfo {
        &self.0
    }
    fn auth(&self) -> AuthState {
        AuthState::SignedOut
    }
    async fn restore(&self) -> Result<AuthState> {
        Ok(AuthState::SignedOut)
    }
    async fn login_start(&self) -> Result<LoginStep> {
        Err(Error::Unsupported)
    }
    async fn login_submit(&self, _: &str, _: LoginInput) -> Result<LoginProgress> {
        Err(Error::Unsupported)
    }
    async fn logout(&self) -> Result<()> {
        Ok(())
    }
    async fn home(&self) -> Result<Vec<Shelf>> {
        Ok(vec![])
    }
    async fn search(&self, _: &str) -> Result<SearchResults> {
        Ok(SearchResults::default())
    }
    async fn open(&self, _: &MediaId) -> Result<CollectionPage> {
        Err(Error::Unsupported)
    }
}

struct FakeEngine {
    name: &'static str,
    log: Arc<Mutex<Vec<String>>>,
    tx: broadcast::Sender<EngineEvent>,
    fail_activate: Mutex<bool>,
    fail_release: Mutex<bool>,
}

impl FakeEngine {
    fn log(&self, what: impl std::fmt::Display) -> Result<()> {
        self.log.lock().unwrap().push(format!("{} {what}", self.name));
        Ok(())
    }
}

#[async_trait]
impl Engine for FakeEngine {
    async fn activate(&self) -> Result<()> {
        self.log("activate")?;
        if *self.fail_activate.lock().unwrap() { Err(Error::Offline) } else { Ok(()) }
    }
    async fn release(&self) -> Result<()> {
        self.log("release")?;
        if *self.fail_release.lock().unwrap() { Err(Error::Other("завис".into())) } else { Ok(()) }
    }
    async fn load(&self, t: &Track, at: u64, play: bool) -> Result<()> {
        self.log(format!("load {} {at} {play}", t.id.raw))
    }
    async fn set_next(&self, t: Option<&Track>) -> Result<()> {
        self.log(format!("next {}", t.map_or("-", |t| &t.id.raw)))
    }
    async fn play(&self) -> Result<()> {
        self.log("play")
    }
    async fn pause(&self) -> Result<()> {
        self.log("pause")
    }
    async fn seek(&self, ms: u64) -> Result<()> {
        self.log(format!("seek {ms}"))
    }
    async fn set_volume(&self, _: f32) -> Result<()> {
        Ok(())
    }
    async fn set_transitions(&self, wanted: Transitions) -> Result<()> {
        // Настройки по умолчанию остальным проверкам не интересны.
        if wanted == Transitions::default() { Ok(()) } else { self.log(format!("transitions {} {}", wanted.smooth, wanted.crossfade_ms).as_str()) }
    }
    fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.tx.subscribe()
    }
}

struct Rig {
    s: SessionHandle,
    a: Arc<FakeEngine>,
    b: Arc<FakeEngine>,
    log: Arc<Mutex<Vec<String>>>,
}

fn rig(path: Option<PathBuf>) -> Rig {
    let log = Arc::new(Mutex::new(vec![]));
    let make = |name| {
        Arc::new(FakeEngine {
            name,
            log: log.clone(),
            tx: broadcast::channel(16).0,
            fail_activate: false.into(),
            fail_release: false.into(),
        })
    };
    let (a, b) = (make("a"), make("b"));
    let backend = |id, engine: &Arc<FakeEngine>| Backend {
        service: Arc::new(FakeService(ServiceInfo { id, name: id, login_hint: "", capabilities: Default::default() })),
        engine: engine.clone(),
        downloads: None,
    };
    let s = Session::start(vec![backend("a", &a), backend("b", &b)], path);
    Rig { s, a, b, log }
}

impl Rig {
    async fn run(&self, c: Command) -> PlayerState {
        self.s.send(c);
        self.settle().await
    }
    /// Время в тестах стоит, поэтому короткий сон пропускает вперёд всю работу сессии.
    async fn settle(&self) -> PlayerState {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
        self.s.state().borrow().clone()
    }
    async fn emit(&self, e: &FakeEngine, ev: EngineEvent) -> PlayerState {
        e.tx.send(ev).unwrap();
        self.settle().await
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
    async fn playing(path: Option<PathBuf>, n: usize) -> Rig {
        let r = rig(path);
        r.run(Command::Switch("a".into())).await;
        r.run(Command::PlayTracks { tracks: (0..n).map(|i| track("a", i)).collect(), start: 0, source: None }).await;
        r.take();
        r
    }
}
fn id(n: usize) -> MediaId {
    track("a", n).id
}
fn at(n: usize, ms: u64) -> EngineEvent {
    EngineEvent::Status { track: id(n), playing: true, buffering: false, position_ms: ms, duration_ms: None }
}

#[tokio::test(start_paused = true)]
async fn swap_silences_old_engine_first_and_keeps_both_queues() {
    let r = Rig::playing(None, 3).await;
    r.emit(&r.a, at(0, 42_000)).await;
    let s = r.run(Command::Switch("b".into())).await;
    assert_eq!(r.take(), ["a release", "b activate"]);
    assert_eq!((s.service.as_deref(), s.current.is_none(), s.playing), (Some("b"), true, false));

    r.run(Command::PlayTracks { tracks: vec![track("b", 7)], start: 0, source: None }).await;
    let s = r.run(Command::Switch("a".into())).await;
    assert_eq!(s.current.as_ref().unwrap().track.id, id(0));
    assert_eq!(s.upcoming.len(), 2);
    assert!(!s.playing);
    assert!((42_000..42_100).contains(&s.position_ms), "{}", s.position_ms);
    r.take();
    let s = r.run(Command::Play).await;
    assert!(s.playing);
    assert!(r.take()[0].starts_with("a load 0 420"));
}

#[tokio::test(start_paused = true)]
async fn failed_swap_returns_to_old_service() {
    let r = Rig::playing(None, 2).await;
    *r.b.fail_activate.lock().unwrap() = true;
    let s = r.run(Command::Switch("b".into())).await;
    assert_eq!((s.service.as_deref(), s.switching), (Some("a"), None));
    assert_eq!(s.notice.unwrap().error, Error::Offline);
    assert_eq!(s.current.unwrap().track.id, id(0));
    assert!(r.run(Command::Play).await.playing);
}

#[tokio::test(start_paused = true)]
async fn no_swap_while_old_engine_may_still_sound() {
    let r = Rig::playing(None, 2).await;
    *r.a.fail_release.lock().unwrap() = true;
    let s = r.run(Command::Switch("b".into())).await;
    assert_eq!(s.service.as_deref(), Some("a"));
    assert!(s.playing);
    assert!(!r.take().contains(&"b activate".to_string()));
}

#[tokio::test(start_paused = true)]
async fn gapless_advance_does_not_reload() {
    let r = Rig::playing(None, 3).await;
    let s = r.emit(&r.a, EngineEvent::Advanced { from: id(0), to: id(1) }).await;
    assert_eq!(s.current.unwrap().track.id, id(1));
    assert_eq!(r.take(), ["a next 2"]);
    // Опоздавшее событие про прошлый трек ничего не меняет.
    let s = r.emit(&r.a, EngineEvent::Ended { track: id(0) }).await;
    assert_eq!(s.current.unwrap().track.id, id(1));
    assert!(r.take().is_empty());
}

#[tokio::test(start_paused = true)]
async fn queue_wins_if_engine_advanced_to_stale_track() {
    let r = Rig::playing(None, 3).await;
    r.run(Command::PlayNext(track("a", 9))).await;
    assert_eq!(r.take(), ["a next 9"]);
    let s = r.emit(&r.a, EngineEvent::Advanced { from: id(0), to: id(1) }).await;
    assert_eq!(s.current.unwrap().track.id, id(9));
    assert_eq!(r.take(), ["a load 9 0 true", "a next 1"]);
}

#[tokio::test(start_paused = true)]
async fn end_of_queue_stops() {
    let r = Rig::playing(None, 1).await;
    let s = r.emit(&r.a, EngineEvent::Ended { track: id(0) }).await;
    assert_eq!((s.playing, s.position_ms), (false, 0));
    assert!(r.run(Command::Play).await.playing);
    assert_eq!(r.take(), ["a pause", "a load 0 0 true", "a next -"]);
}

#[tokio::test(start_paused = true)]
async fn skips_broken_tracks_but_not_forever() {
    let r = Rig::playing(None, 10).await;
    let mut s = r.settle().await;
    for n in 0..3 {
        s = r.emit(&r.a, EngineEvent::Failed { track: id(n), error: Error::Unavailable("регион".into()) }).await;
    }
    assert_eq!((s.current.unwrap().track.id.clone(), s.playing), (id(2), false));
    assert_eq!(s.notice.unwrap().seq, 3);
}

#[tokio::test(start_paused = true)]
async fn network_loss_keeps_track_and_position() {
    let r = Rig::playing(None, 2).await;
    r.emit(&r.a, at(0, 30_000)).await;
    let s = r.emit(&r.a, EngineEvent::Failed { track: id(0), error: Error::Offline }).await;
    assert_eq!((s.current.unwrap().track.id.clone(), s.playing), (id(0), false));
    r.take();
    r.run(Command::Play).await;
    assert!(r.take()[0].starts_with("a load 0 300"));
}

#[tokio::test(start_paused = true)]
async fn previous_restarts_then_goes_back() {
    let r = Rig::playing(None, 3).await;
    r.run(Command::Next).await;
    r.emit(&r.a, at(1, 10_000)).await;
    r.take();
    r.run(Command::Previous).await;
    assert_eq!(r.take(), ["a seek 0"]);
    let s = r.run(Command::Previous).await;
    assert_eq!(s.current.unwrap().track.id, id(0));
}

#[tokio::test(start_paused = true)]
async fn previous_track_never_restarts() {
    let r = Rig::playing(None, 3).await;
    r.run(Command::Next).await;
    r.emit(&r.a, at(1, 10_000)).await;
    let s = r.run(Command::PreviousTrack).await;
    assert_eq!(s.current.unwrap().track.id, id(0));
}

#[tokio::test(start_paused = true)]
async fn survives_restart_and_broken_file() {
    let dir = std::env::temp_dir().join(format!("kamerton-test-{}", std::process::id()));
    let path = dir.join("session.json");
    let r = Rig::playing(Some(path.clone()), 3).await;
    r.emit(&r.a, at(0, 50_000)).await;
    r.run(Command::SetVolume(0.3)).await;
    r.s.shutdown().await;
    assert_eq!(r.take(), ["a release"]);

    let r = rig(Some(path.clone()));
    let s = r.settle().await;
    assert_eq!((s.service.as_deref(), s.volume, s.playing, s.upcoming.len()), (Some("a"), 0.3, false, 2));
    assert!((50_000..50_100).contains(&s.position_ms));
    assert!(r.take().is_empty(), "движок не должен запускаться сам");

    std::fs::write(&path, b"{oops").unwrap();
    assert!(rig(Some(path)).settle().await.service.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn rejects_foreign_tracks_and_forgets_account() {
    let r = Rig::playing(None, 2).await;
    let s = r.run(Command::Append(track("b", 1))).await;
    assert!(s.notice.is_some());
    assert_eq!(s.upcoming.len(), 1);
    let s = r.run(Command::Forget("a".into())).await;
    assert!(s.service.is_none() && s.current.is_none());
    assert_eq!(r.take(), ["a release"]);
    assert_eq!(r.run(Command::Play).await.notice.unwrap().error, Error::AuthRequired);
}

#[tokio::test(start_paused = true)]
async fn transitions_reach_the_running_engine_and_every_next_one() {
    let r = rig(None);
    // Настройки приходят при запуске приложения, до входа в сервис.
    let s = r.run(Command::SetTransitions(Transitions { smooth: true, crossfade_ms: 5000 })).await;
    assert!(s.notice.is_none());
    r.run(Command::Switch("a".into())).await;
    assert_eq!(r.take(), ["a activate", "a transitions true 5000"]);
    r.run(Command::SetTransitions(Transitions { smooth: false, crossfade_ms: 3000 })).await;
    assert_eq!(r.take(), ["a transitions false 3000"]);
    r.run(Command::Switch("b".into())).await;
    assert_eq!(r.take(), ["a release", "b activate", "b transitions false 3000"]);
}

#[tokio::test(start_paused = true)]
async fn external_volume_updates_state_without_echo() {
    let r = Rig::playing(None, 2).await;
    let s = r.emit(&r.a, EngineEvent::VolumeChanged(0.45)).await;
    assert!((s.volume - 0.45).abs() < 1e-5);
    let s = r.emit(&r.a, EngineEvent::VolumeChanged(1.8)).await;
    assert_eq!(s.volume, 1.0);
    let s = r.emit(&r.a, EngineEvent::VolumeChanged(f32::NAN)).await;
    assert_eq!(s.volume, 1.0);
    assert!(r.take().is_empty());
}
