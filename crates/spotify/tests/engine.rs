//! Движок против поддельного Soloist. Без стандартной обвязки: этот же файл играет и его роль.

#[cfg(unix)]
mod common;
#[cfg(unix)]
#[path = "common/fake.rs"]
mod fake;

#[cfg(not(unix))]
fn main() {
    eprintln!("тесты движка с поддельным Soloist есть только для unix");
}

#[cfg(unix)]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--version" | "setup-api-key" | "-n") => fake::run(&args),
        Some("host") => tests::host(std::path::Path::new(&args[2])),
        filter => tests::all(filter.filter(|f| !f.starts_with('-')).unwrap_or_default()),
    }
}

#[cfg(unix)]
mod tests {
    use crate::common::{Mock, TOKENS, ok, secrets, temp_dir};
    use kamerton_core::{
        AuthState, Backend, Command, Engine, EngineEvent, Error, Kind, LoginInput, LoginProgress, MediaId, MemorySecrets, SecretStore,
        Service, Session, Track,
    };
    use kamerton_spotify::{Config, SoloistEngine, Spotify};
    use serde_json::json;
    use std::{
        path::{Path, PathBuf},
        sync::Arc,
        time::Duration,
    };
    use tokio::{
        sync::broadcast::Receiver,
        time::{Instant, sleep, timeout},
    };

    const LIMIT: Duration = Duration::from_secs(8);

    fn config() -> Config {
        Config { handover: Duration::from_secs(2), startup: Duration::from_secs(5), load: Duration::from_secs(2), ..Config::default() }
    }

    fn track(raw: &str) -> Track {
        let digits = raw.len() - raw.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        Track {
            id: MediaId::new("spotify", Kind::Track, raw),
            title: format!("Song {raw}"),
            artists: Vec::new(),
            album: None,
            album_id: None,
            duration_ms: raw[raw.len() - digits..].parse().ok(),
            added_at: None,
            plays: None,
            artwork: Default::default(),
            url: None,
        }
    }

    /// Папка с поддельным Soloist и всем, что нужно движку.
    struct Bench {
        home: PathBuf,
        store: Arc<MemorySecrets>,
        spotify: Arc<Spotify>,
        engine: Arc<SoloistEngine>,
        events: Receiver<EngineEvent>,
    }

    fn install(home: &Path) -> String {
        let soloist = home.join("soloist");
        let _ = std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &soloist);
        soloist.to_string_lossy().into_owned()
    }

    fn bench_in(home: PathBuf) -> Bench {
        let path = install(&home);
        std::fs::create_dir_all(home.join("spotify/data")).unwrap();
        std::fs::write(home.join("spotify/data/session"), "paired").unwrap();
        let store = secrets(&[
            ("spotify.client_id", "0123456789abcdef0123456789abcdef"),
            ("spotify.tokens", TOKENS),
            ("spotify.soloist_path", &path),
            ("spotify.soloist_key", "test-key"),
            ("spotify.paired", "1"),
        ]);
        let spotify = Spotify::with_config(store.clone(), home.join("spotify"), config());
        let engine = spotify.engine();
        let events = engine.events();
        Bench { home, store, spotify, engine, events }
    }

    fn bench() -> Bench {
        bench_in(temp_dir("engine"))
    }

    async fn started() -> Bench {
        let b = bench();
        b.engine.activate().await.unwrap();
        b
    }

    impl Bench {
        fn log(&self) -> Vec<String> {
            std::fs::read_to_string(self.home.join("log")).unwrap_or_default().lines().map(str::to_owned).collect()
        }
        fn count(&self, prefix: &str) -> usize {
            self.log().iter().filter(|l| l.starts_with(prefix)).count()
        }
        fn pids(&self) -> Vec<u32> {
            std::fs::read_to_string(self.home.join("pids")).unwrap_or_default().lines().filter_map(|l| l.parse().ok()).collect()
        }
        fn touch(&self, name: &str) {
            std::fs::write(self.home.join(name), "").unwrap();
        }

        async fn logged(&self, line: &str) {
            let until = Instant::now() + LIMIT;
            while !self.log().iter().any(|l| l == line) {
                assert!(Instant::now() < until, "нет «{line}» в {:#?}", self.log());
                sleep(Duration::from_millis(10)).await;
            }
        }

        /// Ждать событие. Всё прочитанное по дороге проверяет `forbidden`.
        async fn until(&mut self, what: &str, matches: impl Fn(&EngineEvent) -> bool) -> EngineEvent {
            let events = &mut self.events;
            let found = timeout(LIMIT, async {
                loop {
                    let event = events.recv().await.unwrap();
                    if matches(&event) {
                        return event;
                    }
                }
            })
            .await;
            found.unwrap_or_else(|_| panic!("не дождались: {what}; {:#?}", self.log()))
        }

        async fn playing(&mut self, raw: &str) {
            self.until("игра", |e| matches!(e, EngineEvent::Status { track, playing: true, buffering: false, .. } if track.raw == raw))
                .await;
        }

        /// Следующее событие не из разряда `Status`.
        async fn outcome(&mut self) -> EngineEvent {
            self.until("итог", |e| !matches!(e, EngineEvent::Status { .. })).await
        }
    }

    fn id(raw: &str) -> MediaId {
        track(raw).id
    }

    fn alive(pid: u32) -> bool {
        // Зомби уже не живой процесс.
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|s| !s.rsplit(')').next().unwrap_or_default().trim_start().starts_with('Z'))
    }

    async fn load_next_and_end() {
        let mut b = started().await;
        b.engine.load(&track("a7000"), 0, true).await.unwrap();
        b.engine.set_next(Some(&track("b7000"))).await.unwrap();
        b.playing("a7000").await;
        // До конца далеко: следующий пока не отдаём.
        sleep(Duration::from_millis(400)).await;
        assert_eq!(b.count("add_to_queue"), 0);
        b.engine.seek(6000).await.unwrap();
        assert_eq!(b.outcome().await, EngineEvent::Advanced { from: id("a7000"), to: id("b7000") });
        b.playing("b7000").await;
        b.engine.seek(6500).await.unwrap();
        assert_eq!(b.outcome().await, EngineEvent::Ended { track: id("b7000") });
        assert_eq!((b.count("play spotify"), b.count("add_to_queue"), b.count("skip_next")), (1, 1, 0));
        // Секретов в аргументах нет.
        assert!(b.log().iter().all(|l| !l.contains("test-key")));
        b.engine.release().await.unwrap();
    }

    async fn changed_next_is_skipped() {
        let mut b = started().await;
        b.engine.load(&track("a7000"), 5500, true).await.unwrap();
        b.engine.set_next(Some(&track("b7000"))).await.unwrap();
        b.logged("add_to_queue spotify:track:b7000").await;
        b.engine.set_next(Some(&track("c7000"))).await.unwrap();
        assert_eq!(b.outcome().await, EngineEvent::Advanced { from: id("a7000"), to: id("c7000") });
        b.playing("c7000").await;
        assert_eq!(b.count("skip_next"), 1);
        b.engine.release().await.unwrap();
    }

    async fn cancelled_next_does_not_play() {
        let mut b = started().await;
        b.engine.load(&track("a7000"), 5500, true).await.unwrap();
        b.engine.set_next(Some(&track("b7000"))).await.unwrap();
        b.logged("add_to_queue spotify:track:b7000").await;
        b.engine.set_next(None).await.unwrap();
        assert_eq!(b.outcome().await, EngineEvent::Ended { track: id("a7000") });
        sleep(Duration::from_millis(100)).await;
        assert_eq!(b.log().last().map(String::as_str), Some("pause"));
        b.engine.release().await.unwrap();
    }

    async fn load_drops_the_queued_track() {
        let mut b = started().await;
        b.engine.load(&track("a7000"), 0, true).await.unwrap();
        b.playing("a7000").await;
        b.engine.seek(5200).await.unwrap();
        b.engine.set_next(Some(&track("b7000"))).await.unwrap();
        b.logged("add_to_queue spotify:track:b7000").await;
        b.engine.load(&track("c7000"), 0, true).await.unwrap();
        b.playing("c7000").await;
        assert_eq!(b.count("skip_next"), 1);
        b.engine.seek(6300).await.unwrap();
        assert_eq!(b.outcome().await, EngineEvent::Ended { track: id("c7000") });
        b.engine.release().await.unwrap();
    }

    async fn load_paused_then_play() {
        let mut b = started().await;
        b.engine.load(&track("a7000"), 3000, false).await.unwrap();
        b.until("пауза", |e| matches!(e, EngineEvent::Status { playing: false, position_ms: 3000, .. })).await;
        assert_eq!(b.count("play"), 0);
        b.engine.play().await.unwrap();
        b.playing("a7000").await;
        b.logged("seek 3000").await;
        b.engine.pause().await.unwrap();
        b.until("пауза", |e| matches!(e, EngineEvent::Status { playing: false, position_ms, .. } if *position_ms >= 3000)).await;
        b.engine.set_volume(0.25).await.unwrap();
        b.logged("set_volume 25").await;
        b.engine.release().await.unwrap();
    }

    async fn refused_track_fails() {
        let mut b = started().await;
        b.engine.load(&track("bad7000"), 0, true).await.unwrap();
        let failed = b.outcome().await;
        assert!(matches!(failed, EngineEvent::Failed { error: Error::Unavailable(_), ref track } if track.raw == "bad7000"));
        b.engine.load(&track("a7000"), 0, true).await.unwrap();
        b.playing("a7000").await;
        b.engine.release().await.unwrap();
    }

    async fn one_crash_is_repaired() {
        let mut b = started().await;
        b.engine.load(&track("a60000"), 20_000, true).await.unwrap();
        // Снимок от `play` с нулевой позицией не должен перебить перемотку.
        let first = b.until("игра", |e| matches!(e, EngineEvent::Status { playing: true, buffering: false, .. })).await;
        assert!(matches!(first, EngineEvent::Status { position_ms: 20_000.., .. }), "{first:?}");
        b.logged("seek 20000").await;
        b.touch("crash");
        b.until("перезапуск", |e| matches!(e, EngineEvent::Status { buffering: true, .. })).await;
        b.playing("a60000").await;
        assert_eq!(b.pids().len(), 2);
        assert_eq!(b.count("play spotify:track:a60000"), 2);
        // Вернулись на то же место, а не в начало.
        while b.count("seek ") < 2 {
            sleep(Duration::from_millis(10)).await;
        }
        let seeks: Vec<u64> = b.log().iter().filter_map(|l| l.strip_prefix("seek ")?.parse().ok()).collect();
        assert!(seeks.len() == 2 && seeks[1] >= 20_000, "{seeks:?}");

        b.touch("crash");
        let event = b.outcome().await;
        assert!(matches!(event, EngineEvent::EngineFailed(_)), "{event:?}");
        b.engine.release().await.unwrap();
        assert!(b.pids().iter().all(|p| !alive(*p)));
    }

    async fn dropped_connection_is_restored() {
        let mut b = started().await;
        b.engine.load(&track("a60000"), 0, true).await.unwrap();
        b.playing("a60000").await;
        b.touch("drop");
        sleep(Duration::from_millis(1200)).await;
        b.engine.pause().await.unwrap();
        b.logged("pause").await;
        assert_eq!((b.pids().len(), b.count("play spotify")), (1, 1));
        b.engine.release().await.unwrap();
    }

    async fn release_stops_the_process() {
        let b = bench();
        b.engine.release().await.unwrap();
        for round in 1..=2 {
            b.engine.activate().await.unwrap();
            b.engine.activate().await.unwrap();
            let pid = *b.pids().last().unwrap();
            assert!(alive(pid));
            let (first, second) = tokio::join!(b.engine.release(), b.engine.release());
            first.and(second).unwrap();
            assert!(!alive(pid));
            assert_eq!(b.pids().len(), round);
        }
        assert!(b.engine.play().await.is_err());
        // Отменённый запуск не оставляет процесс.
        let cancelled = timeout(Duration::from_millis(1), b.engine.activate()).await;
        assert!(cancelled.is_err());
        b.engine.release().await.unwrap();
        sleep(Duration::from_millis(100)).await;
        assert!(b.pids().iter().all(|p| !alive(*p)));
    }

    async fn expired_build() {
        let b = bench();
        b.touch("expired");
        assert!(matches!(b.engine.activate().await, Err(Error::PlayerOutdated(_))));
        assert!(b.store.get("spotify.soloist_expired").unwrap().is_some());
        let step = b.spotify.login_start().await.unwrap();
        assert_eq!((step.id, step.number), ("soloist", 2));
        let path = b.home.join("soloist").to_string_lossy().into_owned();
        let again = b.spotify.login_submit("soloist", LoginInput::Value(path.clone())).await;
        assert!(matches!(again, Err(Error::PlayerOutdated(_))));
        // Новая сборка: входить заново не нужно.
        std::fs::remove_file(b.home.join("expired")).unwrap();
        let done = b.spotify.login_submit("soloist", LoginInput::Value(path)).await.unwrap();
        assert!(matches!(done, LoginProgress::Done(AuthState::SignedIn { .. })));
        assert!(b.spotify.soloist_days_left().await.unwrap() > 90);
        b.engine.activate().await.unwrap();
        b.engine.release().await.unwrap();
    }

    async fn lost_session_asks_to_pair_again() {
        let b = bench();
        std::fs::remove_file(b.home.join("spotify/data/session")).unwrap();
        // Ждём `logged_in` до конца срока.
        assert_eq!(b.engine.activate().await, Err(Error::AuthRequired));
        assert!(b.pids().iter().all(|p| !alive(*p)));
        let step = b.spotify.login_start().await.unwrap();
        assert_eq!(step.id, "pair");
        b.touch("pair-now");
        let done = b.spotify.login_submit("pair", LoginInput::Wait).await.unwrap();
        assert!(matches!(done, LoginProgress::Done(_)));
        b.engine.activate().await.unwrap();
        b.engine.release().await.unwrap();
    }

    async fn all_four_login_steps() {
        let mock = Mock::start(|r, _| match r.path() {
            "/api/token" => ok(json!({"access_token": "a", "refresh_token": "r", "expires_in": 3600})),
            _ => ok(json!({"id": "listener"})),
        })
        .await;
        let home = temp_dir("login");
        let path = install(&home);
        let store = secrets(&[]);
        let settings = Config { api: format!("{}/v1", mock.url), accounts: mock.url.clone(), ..config() };
        let spotify = Spotify::with_config(store.clone(), home.join("spotify"), settings);

        spotify.login_start().await.unwrap();
        let client = "0123456789abcdef0123456789abcdef".to_string();
        let LoginProgress::Next(browser) = spotify.login_submit("client_id", LoginInput::Value(client)).await.unwrap() else { panic!() };
        let url = reqwest::Url::parse(&browser.link.unwrap().1).unwrap();
        let param = |name: &str| url.query_pairs().find(|(k, _)| k == name).unwrap().1.into_owned();
        let callback = format!("{}?code=c&state={}", param("redirect_uri"), param("state"));
        let (_, step) = tokio::join!(reqwest::get(callback), spotify.login_submit("browser", LoginInput::Wait));
        assert!(matches!(step, Ok(LoginProgress::Next(ref s)) if s.id == "soloist"));

        // Неподходящие файлы отклоняются с объяснением и не запускаются.
        std::fs::write(home.join("soloist.tar.gz"), "x").unwrap();
        std::fs::write(home.join("soloist-data"), "x").unwrap();
        for bad in ["", "/нет/такого", "soloist.tar.gz", "soloist-data", "/bin/sh"] {
            let bad = if bad.starts_with("soloist") { home.join(bad).to_string_lossy().into_owned() } else { bad.into() };
            let result = spotify.login_submit("soloist", LoginInput::Value(bad.clone())).await;
            assert!(matches!(result, Err(Error::InvalidInput(_))), "{bad}: {result:?}");
        }
        let step = spotify.login_submit("soloist", LoginInput::Value(path.clone())).await.unwrap();
        assert!(matches!(step, LoginProgress::Next(ref s) if s.id == "key" && s.number == 3));

        let bad = spotify.login_submit("key", LoginInput::Value("two words".into())).await;
        assert!(matches!(bad, Err(Error::InvalidInput(_))));
        let step = spotify.login_submit("key", LoginInput::Value(" secret-key\n".into())).await.unwrap();
        assert!(matches!(step, LoginProgress::Next(ref s) if s.id == "pair" && s.waits));
        assert_eq!(std::fs::read_to_string(home.join("spotify/data/key")).unwrap(), "secret-key");
        assert_eq!(spotify.restore().await, Ok(AuthState::SignedOut));

        let early = spotify.login_submit("pair", LoginInput::Continue).await;
        assert!(matches!(early, Err(Error::InvalidInput(_))));
        // Брошенный `Wait` не обрывает подключение.
        assert!(timeout(Duration::from_millis(100), spotify.login_submit("pair", LoginInput::Wait)).await.is_err());
        std::fs::write(home.join("pair-now"), "").unwrap();
        let done = spotify.login_submit("pair", LoginInput::Wait).await.unwrap();
        let account = AuthState::SignedIn { account: "listener".into(), premium: None };
        assert_eq!(done, LoginProgress::Done(account.clone()));
        assert_eq!((spotify.auth(), spotify.restore().await), (account.clone(), Ok(account)));
        assert_eq!(spotify.login_start().await.unwrap().id, "done");

        let log = std::fs::read_to_string(home.join("log")).unwrap();
        assert!(!log.contains("secret-key"), "ключ попал в аргументы: {log}");
        assert_eq!(log.lines().filter(|l| l.contains("--pair")).count(), 1);

        let engine = spotify.engine();
        engine.activate().await.unwrap();
        spotify.logout().await.unwrap();
        assert_eq!(spotify.auth(), AuthState::SignedOut);
        assert!(!home.join("spotify/data").exists() && !home.join("spotify/cache").exists());
        for key in ["client_id", "tokens", "account", "soloist_path", "soloist_key", "paired"] {
            assert_eq!(store.get(&format!("spotify.{key}")).unwrap(), None, "{key}");
        }
        let pids = std::fs::read_to_string(home.join("pids")).unwrap();
        assert!(pids.lines().all(|p| !alive(p.parse().unwrap())));
    }

    /// Очередь ведёт настоящая сессия, движок получает треки по одному.
    async fn session_drives_the_engine() {
        let b = bench();
        let backend = Backend { service: b.spotify.clone(), engine: b.engine.clone(), downloads: None };
        let session = Session::start(vec![backend], None);
        session.send(Command::Switch("spotify".into()));
        let tracks = ["a6000", "b6000", "c6000"].map(track).into();
        session.send(Command::PlayTracks { tracks, start: 0, source: None });
        let mut state = session.state();
        let finished = |s: &kamerton_core::PlayerState| s.current.as_ref().is_some_and(|c| c.track.id.raw == "c6000") && !s.playing;
        timeout(Duration::from_secs(40), async {
            state.wait_for(|s| s.playing && s.current.as_ref().is_some_and(|c| c.track.id.raw == "c6000")).await.unwrap();
            state.wait_for(finished).await.unwrap();
        })
        .await
        .unwrap_or_else(|_| panic!("очередь не доиграла: {:#?}", b.log()));
        assert_eq!(state.borrow().notice, None);
        // Один `play`, дальше треки приходят через очередь Soloist.
        assert_eq!((b.count("play spotify"), b.count("add_to_queue")), (1, 2));
        session.shutdown().await;
        assert!(b.pids().iter().all(|p| !alive(*p)));
    }

    /// Роль Kamerton, который падает, не успев ничего убрать.
    pub fn host(home: &Path) -> ! {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let b = runtime.block_on(async {
            let b = bench_in(home.to_owned());
            b.engine.activate().await.unwrap();
            b
        });
        assert!(alive(b.pids()[0]));
        unsafe { libc::raise(libc::SIGKILL) };
        unreachable!()
    }

    async fn soloist_dies_with_kamerton() {
        let home = temp_dir("host");
        let status = tokio::process::Command::new(std::env::current_exe().unwrap()).arg("host").arg(&home).status().await.unwrap();
        assert!(!status.success());
        let pids = std::fs::read_to_string(home.join("pids")).unwrap();
        let pid: u32 = pids.trim().parse().unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        while alive(pid) {
            assert!(Instant::now() < until, "Soloist пережил Kamerton");
            sleep(Duration::from_millis(20)).await;
        }
    }

    pub fn all(filter: &str) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        macro_rules! run {
            ($($test:ident),* $(,)?) => {$(
                if stringify!($test).contains(filter) {
                    println!("test {} ...", stringify!($test));
                    runtime.block_on($test());
                    println!("test {} ... ok", stringify!($test));
                }
            )*};
        }
        run!(
            load_next_and_end,
            changed_next_is_skipped,
            cancelled_next_does_not_play,
            load_drops_the_queued_track,
            load_paused_then_play,
            refused_track_fails,
            one_crash_is_repaired,
            dropped_connection_is_restored,
            release_stops_the_process,
            expired_build,
            lost_session_asks_to_pair_again,
            all_four_login_steps,
            session_drives_the_engine,
            soloist_dies_with_kamerton,
        );
    }
}
