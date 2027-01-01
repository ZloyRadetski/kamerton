//! Движок целиком: подставное устройство вывода и маленький HTTP-сервер на 127.0.0.1.

use crate::{
    StreamEngine,
    http::Tuning,
    output::{Format, Opened, Output, VolumeCallback, VolumeControl},
    render::Lease,
};
use async_trait::async_trait;
use kamerton_core::{Artwork, AudioStream, Engine, EngineEvent, Error, Kind, MediaId, Result, StreamResolver, Track, Transitions, downloads::*};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::{sync::broadcast::Receiver, time::timeout};

const RATE: u32 = 48_000;
/// Во сколько раз подставное устройство быстрее настоящего.
const SPEED: usize = 4;

// --- устройство

#[derive(Default)]
struct Device {
    /// Левый канал всего, что «услышали».
    heard: Mutex<Vec<f32>>,
    opened: AtomicUsize,
    closed: AtomicUsize,
    fail: AtomicBool,
    broken: Mutex<Option<Arc<AtomicBool>>>,
    /// Имитация серверной громкости (PulseAudio/PipeWire).
    managed_volume: AtomicBool,
    opened_volumes: Mutex<Vec<f32>>,
    pushed_volumes: Mutex<Vec<f32>>,
    on_volume: Mutex<Option<VolumeCallback>>,
}

struct FakeVolumeControl(Arc<Device>);

impl VolumeControl for FakeVolumeControl {
    fn set_volume(&self, volume: f32) {
        self.0.pushed_volumes.lock().unwrap().push(volume);
    }
}

struct FakeOutput(Arc<Device>);

struct FakeStream {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for FakeStream {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

impl Output for FakeOutput {
    fn open(&self, mut lease: Lease, broken: Arc<AtomicBool>, initial_volume: f32, on_volume: VolumeCallback) -> Result<Opened> {
        let device = self.0.clone();
        if device.fail.load(SeqCst) {
            return Err(Error::Other("нет устройства".into()));
        }
        device.opened.fetch_add(1, SeqCst);
        device.opened_volumes.lock().unwrap().push(initial_volume);
        *device.broken.lock().unwrap() = Some(broken);
        *device.on_volume.lock().unwrap() = Some(on_volume);
        lease.renderer().configure(RATE, 2);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let volume = device.managed_volume.load(SeqCst).then(|| Arc::new(FakeVolumeControl(device.clone())) as Arc<dyn VolumeControl>);
        let thread = thread::spawn(move || {
            let mut buffer = vec![0.0; 480 * SPEED * 2];
            while !flag.load(SeqCst) {
                lease.renderer().render(&mut buffer);
                device.heard.lock().unwrap().extend(buffer.iter().step_by(2));
                thread::sleep(Duration::from_millis(10));
            }
            device.closed.fetch_add(1, SeqCst);
        });
        Ok(Opened { stream: Box::new(FakeStream { stop, thread: Some(thread) }), format: Format { rate: RATE, channels: 2 }, volume })
    }
}

impl Device {
    /// Кадры со звуком.
    fn loud(&self) -> usize {
        self.heard.lock().unwrap().iter().filter(|s| s.abs() > 0.001).count()
    }
}

// --- сервер

#[derive(Default)]
struct Server {
    port: u16,
    files: Mutex<HashMap<String, Arc<Vec<u8>>>>,
    /// Адреса с версией ниже этой получают 403.
    version: AtomicUsize,
    /// Столько следующих ответов оборвать посередине.
    cut: AtomicUsize,
    down: AtomicBool,
    /// Не понимать `Range`: отдавать всё с начала.
    no_ranges: AtomicBool,
    served: AtomicUsize,
    /// (файл, начало диапазона)
    requests: Mutex<Vec<(String, usize)>>,
}

impl Server {
    fn start() -> Arc<Server> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Arc::new(Server { port: listener.local_addr().unwrap().port(), version: AtomicUsize::new(1), ..Default::default() });
        let weak = Arc::downgrade(&server);
        thread::spawn(move || {
            for socket in listener.incoming() {
                let (Ok(socket), Some(server)) = (socket, weak.upgrade()) else {
                    break;
                };
                thread::spawn(move || server.serve(socket));
            }
        });
        server
    }

    fn add(&self, name: &str, data: Vec<u8>) {
        self.files.lock().unwrap().insert(name.into(), Arc::new(data));
    }

    fn serve(&self, mut socket: TcpStream) {
        let mut head = vec![];
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            if socket.read(&mut byte).unwrap_or(0) == 0 {
                return;
            }
            head.push(byte[0]);
        }
        if self.down.load(SeqCst) {
            return;
        }
        let head = String::from_utf8_lossy(&head).to_lowercase();
        assert!(head.contains("x-test: 1"), "заголовки потока переданы");
        let target = head.split_whitespace().nth(1).unwrap();
        let (name, version) = target.trim_start_matches('/').split_once("?v=").unwrap();
        let reply = |socket: &mut TcpStream, status: &str| {
            let _ = write!(socket, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        };
        if version.parse::<usize>().unwrap() < self.version.load(SeqCst) {
            return reply(&mut socket, "403 Forbidden");
        }
        let Some(data) = self.files.lock().unwrap().get(name).cloned() else {
            return reply(&mut socket, "404 Not Found");
        };
        let range = head.lines().find_map(|l| l.strip_prefix("range: bytes=")).unwrap();
        let (from, to) = range.trim().split_once('-').unwrap();
        let from: usize = from.parse().unwrap();
        let to: usize = to.parse::<usize>().unwrap().min(data.len() - 1);
        self.requests.lock().unwrap().push((name.into(), from));
        if from >= data.len() {
            return reply(&mut socket, "416 Range Not Satisfiable");
        }
        if self.no_ranges.load(SeqCst) {
            let _ = write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len());
            // Клиент читает понемногу и может уйти раньше конца.
            let _ = socket.write_all(&data);
            return;
        }
        let body = &data[from..=to];
        let _ = write!(
            socket,
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{to}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            data.len(),
            body.len()
        );
        let cut = self.cut.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok();
        let body = if cut { &body[..body.len() / 2] } else { body };
        self.served.fetch_add(body.len(), SeqCst);
        let _ = socket.write_all(body);
    }
}

// --- сервис

struct Resolver {
    server: Arc<Server>,
    calls: AtomicUsize,
    hang: AtomicBool,
    error: Mutex<Option<Error>>,
}

#[async_trait]
impl StreamResolver for Resolver {
    async fn resolve(&self, track: &MediaId) -> Result<AudioStream> {
        self.calls.fetch_add(1, SeqCst);
        if self.hang.load(SeqCst) {
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
        if let Some(e) = self.error.lock().unwrap().clone() {
            return Err(e);
        }
        let mime = if track.raw.ends_with("m4a") { "audio/mp4; codecs=\"mp4a.40.2\"" } else { "audio/wav" };
        Ok(AudioStream {
            url: format!("http://127.0.0.1:{}/{}?v={}", self.server.port, track.raw, self.server.version.load(SeqCst)),
            headers: vec![("x-test".into(), "1".into())],
            mime: mime.into(),
            content_length: None,
            duration_ms: None,
            expires: None,
        })
    }
}

// --- обвязка

/// Стерео WAV с постоянным уровнем: любой разрыв в звуке сразу виден.
fn wav(seconds: f64, level: f32) -> Vec<u8> {
    let data = (seconds * f64::from(RATE)) as u32 * 4;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1u16, 2].iter().flat_map(|v| v.to_le_bytes()));
    out.extend([RATE, RATE * 4].iter().flat_map(|v| v.to_le_bytes()));
    out.extend([4u16, 16].iter().flat_map(|v| v.to_le_bytes()));
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    let sample = ((level * 32767.0) as i16).to_le_bytes();
    out.extend((0..data / 2).flat_map(|_| sample));
    out
}

fn track(raw: &str) -> Track {
    Track {
        id: MediaId::new("test", Kind::Track, raw),
        title: raw.into(),
        artists: vec![],
        album: None,
        album_id: None,
        duration_ms: None,
        added_at: None,
        plays: None,
        artwork: Artwork::default(),
        url: None,
    }
}

fn tuning() -> Tuning {
    Tuning {
        backoff: [20, 40, 80].map(Duration::from_millis).to_vec(),
        read_timeout: Duration::from_secs(2),
        prefetch_ms: 20_000,
        idle_close: Duration::from_millis(300),
    }
}

struct Rig {
    server: Arc<Server>,
    resolver: Arc<Resolver>,
    device: Arc<Device>,
    engine: StreamEngine,
    events: Receiver<EngineEvent>,
}

impl Rig {
    async fn new() -> Rig {
        Self::with_store(None).await
    }

    async fn with_store(store: Option<Arc<Store>>) -> Rig {
        let server = Server::start();
        let resolver = Arc::new(Resolver {
            server: server.clone(),
            calls: AtomicUsize::new(0),
            hang: AtomicBool::new(false),
            error: Mutex::new(None),
        });
        let device = Arc::new(Device::default());
        let tuning = tuning();
        let engine = StreamEngine::with_output(resolver.clone(), Arc::new(FakeOutput(device.clone())), tuning, store);
        let events = engine.events();
        engine.activate().await.unwrap();
        Rig { server, resolver, device, engine, events }
    }

    async fn event(&mut self) -> EngineEvent {
        timeout(Duration::from_secs(10), self.events.recv()).await.expect("событие не пришло").unwrap()
    }

    /// Все события до первого подходящего включительно.
    async fn until(&mut self, done: impl Fn(&EngineEvent) -> bool) -> Vec<EngineEvent> {
        let mut seen = vec![];
        loop {
            let event = self.event().await;
            let stop = done(&event);
            seen.push(event);
            if stop {
                return seen;
            }
            assert!(
                !matches!(seen.last(), Some(EngineEvent::Failed { .. } | EngineEvent::EngineFailed(_) | EngineEvent::Ended { .. })),
                "{seen:?}"
            );
        }
    }

    async fn ended(&mut self, raw: &str) -> Vec<EngineEvent> {
        let id = track(raw).id;
        self.until(|e| matches!(e, EngineEvent::Ended { track } if *track == id)).await
    }

    /// Дождаться, пока трек дойдёт до места.
    async fn reach(&mut self, raw: &str, ms: u64) -> u64 {
        let id = track(raw).id;
        let seen = self.until(|e| matches!(e, EngineEvent::Status { track, position_ms, playing: true, buffering: false, .. } if *track == id && *position_ms >= ms)).await;
        match seen.last() {
            Some(EngineEvent::Status { position_ms, .. }) => *position_ms,
            _ => unreachable!(),
        }
    }

    async fn play(&self, raw: &str) {
        self.engine.load(&track(raw), 0, true).await.unwrap();
    }
}

fn near(frames: usize, seconds: f64) {
    let expected = (seconds * f64::from(RATE)) as isize;
    assert!((frames as isize - expected).abs() < RATE as isize / 10, "кадров {frames}, ждали {expected}");
}

// --- проверки

#[tokio::test(flavor = "multi_thread")]
async fn plays_to_the_end() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(4.0, 0.5));
    rig.play("a.wav").await;
    let seen = rig.ended("a.wav").await;
    let positions: Vec<u64> = seen
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Status { position_ms, .. } => Some(*position_ms),
            _ => None,
        })
        .collect();
    assert!(positions.len() >= 2 && positions.is_sorted(), "{positions:?}");
    assert!(seen.iter().any(|e| matches!(e, EngineEvent::Status { duration_ms: Some(4000), playing: true, .. })), "{seen:?}");
    near(rig.device.loud(), 4.0);
    assert_eq!(rig.resolver.calls.load(SeqCst), 1);
    // Простой: устройство закрывается само, а `play` начинает трек заново.
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(rig.device.opened.load(SeqCst), rig.device.closed.load(SeqCst));
    rig.engine.play().await.unwrap();
    rig.ended("a.wav").await;
    near(rig.device.loud(), 8.0);
    rig.engine.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn advances_without_a_gap() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(2.0, 0.5));
    rig.server.add("b.wav", wav(1.0, 0.25));
    rig.play("a.wav").await;
    rig.engine.set_next(Some(&track("b.wav"))).await.unwrap();
    let id = track("b.wav").id;
    let seen = rig.until(|e| matches!(e, EngineEvent::Advanced { to, .. } if *to == id)).await;
    assert!(!seen.iter().any(|e| matches!(e, EngineEvent::Status { buffering: true, position_ms: 1000.., .. })), "{seen:?}");
    // Повторный `set_next` после перехода ничего не ломает.
    rig.engine.set_next(None).await.unwrap();
    rig.ended("b.wav").await;

    let heard = rig.device.heard.lock().unwrap().clone();
    // Без нарастания в начале.
    let first = heard.iter().position(|s| *s > 0.495).unwrap();
    let last = heard.iter().rposition(|s| *s > 0.245).unwrap();
    let body = &heard[first..=last];
    assert!(body.iter().all(|s| (*s - 0.5).abs() < 0.01 || (*s - 0.25).abs() < 0.01), "в стыке есть разрыв");
    near(body.iter().filter(|s| **s > 0.4).count(), 2.0);
    near(body.iter().filter(|s| **s < 0.3).count(), 1.0);
    assert_eq!(rig.resolver.calls.load(SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn honours_a_changed_next_track() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(8.0, 0.5));
    rig.server.add("b.wav", wav(1.0, 0.25));
    rig.server.add("c.wav", wav(6.0, 0.125));
    rig.play("a.wav").await;
    rig.engine.set_next(Some(&track("b.wav"))).await.unwrap();
    rig.reach("a.wav", 500).await;
    rig.engine.set_next(Some(&track("c.wav"))).await.unwrap();
    let seen = rig.until(|e| matches!(e, EngineEvent::Advanced { .. })).await;
    assert_eq!(seen.last(), Some(&EngineEvent::Advanced { from: track("a.wav").id, to: track("c.wav").id }));
    rig.engine.set_next(Some(&track("b.wav"))).await.unwrap();
    rig.reach("c.wav", 100).await;
    rig.engine.set_next(None).await.unwrap();
    rig.ended("c.wav").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_next_track_ends_the_current_one() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(1.0, 0.5));
    rig.play("a.wav").await;
    rig.engine.set_next(Some(&track("missing.wav"))).await.unwrap();
    rig.ended("a.wav").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn seeks_with_a_new_range() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(60.0, 0.5));
    rig.play("a.wav").await;
    rig.reach("a.wav", 200).await;
    rig.engine.seek(57_000).await.unwrap();
    let position = rig.reach("a.wav", 57_000).await;
    assert!(position < 59_000, "{position}");
    rig.ended("a.wav").await;
    // Середину файла не качали.
    assert!(rig.server.served.load(SeqCst) < 4_000_000, "{}", rig.server.served.load(SeqCst));
    assert!(rig.server.requests.lock().unwrap().iter().any(|(_, from)| *from > 10_000_000));

    // Переход на паузе после конца и за конец файла.
    rig.engine.seek(58_000).await.unwrap();
    rig.engine.play().await.unwrap();
    rig.ended("a.wav").await;
    rig.engine.load(&track("a.wav"), 100_000, true).await.unwrap();
    rig.ended("a.wav").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_and_seeks_aac() {
    for (name, data, seconds, at) in [
        ("frag.m4a", &include_bytes!("../tests/fixtures/frag.m4a")[..], 12.0, 9_000),
        ("plain.m4a", &include_bytes!("../tests/fixtures/plain.m4a")[..], 3.0, 2_000),
    ] {
        let mut rig = Rig::new().await;
        rig.server.add(name, data.to_vec());
        rig.play(name).await;
        rig.ended(name).await;
        let whole = rig.device.loud();
        near(whole, seconds);

        rig.device.heard.lock().unwrap().clear();
        rig.engine.load(&track(name), at, true).await.unwrap();
        let position = rig.reach(name, at).await;
        assert!(position < at + 1_000, "{name}: {position}");
        rig.ended(name).await;
        near(rig.device.loud(), seconds - at as f64 / 1000.0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_load_cancels_the_previous_one() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(5.0, 0.5));
    rig.server.add("b.wav", wav(1.0, 0.25));
    rig.play("a.wav").await;
    rig.engine.set_next(Some(&track("b.wav"))).await.unwrap();
    rig.reach("a.wav", 100).await;
    rig.play("b.wav").await;
    // Всё, что было до `load`, уже в очереди; после него про `a` молчим.
    while rig.events.try_recv().is_ok() {}
    let seen = rig.ended("b.wav").await;
    assert!(
        seen.iter().all(|e| matches!(e, EngineEvent::Status { track: t, .. } | EngineEvent::Ended { track: t } if *t == track("b.wav").id)),
        "{seen:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn asks_for_the_next_address_early_and_reuses_it() {
    let mut rig = Rig::new().await;
    // До подготовки самого звука ещё далеко: она начинается за 20 секунд до конца.
    rig.server.add("a.wav", wav(60.0, 0.5));
    rig.server.add("b.wav", wav(60.0, 0.25));
    rig.play("a.wav").await;
    rig.engine.set_next(Some(&track("b.wav"))).await.unwrap();
    rig.reach("a.wav", 500).await;
    timeout(Duration::from_secs(3), async {
        while rig.resolver.calls.load(SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("адрес следующего не спросили");
    assert!(!rig.server.requests.lock().unwrap().iter().any(|(name, _)| name == "b.wav"), "сам файл ещё рано качать");
    // «Вперёд» и «назад» обходятся известными адресами.
    rig.play("b.wav").await;
    rig.reach("b.wav", 100).await;
    rig.play("a.wav").await;
    rig.reach("a.wav", 100).await;
    assert_eq!(rig.resolver.calls.load(SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn renews_an_expired_address() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(12.0, 0.5));
    rig.play("a.wav").await;
    rig.reach("a.wav", 100).await;
    rig.server.version.store(2, SeqCst);
    rig.ended("a.wav").await;
    assert_eq!(rig.resolver.calls.load(SeqCst), 2);
    near(rig.device.loud(), 12.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn survives_dropped_connections() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(6.0, 0.5));
    rig.server.cut.store(3, SeqCst);
    rig.play("a.wav").await;
    rig.ended("a.wav").await;
    near(rig.device.loud(), 6.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_from_a_server_without_ranges() {
    let mut rig = Rig::new().await;
    rig.server.no_ranges.store(true, SeqCst);
    rig.server.add("a.wav", wav(8.0, 0.5));
    rig.play("a.wav").await;
    rig.ended("a.wav").await;
    near(rig.device.loud(), 8.0);
    rig.engine.load(&track("a.wav"), 6_000, true).await.unwrap();
    rig.ended("a.wav").await;
    near(rig.device.loud(), 10.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_failures() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(1.0, 0.5));
    rig.server.add("junk.m4a", vec![7; 5000]);
    for (raw, setup) in [("a.wav", 0), ("missing.wav", 1), ("junk.m4a", 1), ("b.wav", 2)] {
        let (id, item) = (track(raw).id, track(raw));
        rig.server.down.store(setup == 0, SeqCst);
        *rig.resolver.error.lock().unwrap() = (setup == 2).then_some(Error::PremiumRequired);
        rig.engine.load(&item, 0, true).await.unwrap();
        let error = loop {
            if let EngineEvent::Failed { track, error } = rig.event().await {
                assert_eq!(track, id);
                break error;
            }
        };
        match setup {
            0 => assert_eq!(error, Error::Offline),
            1 => assert!(matches!(error, Error::Unavailable(_)), "{raw}: {error:?}"),
            _ => assert_eq!(error, Error::PremiumRequired),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn never_waits_for_the_network() {
    let rig = Rig::new().await;
    rig.resolver.hang.store(true, SeqCst);
    let started = Instant::now();
    rig.play("a.wav").await;
    rig.engine.set_next(Some(&track("b.wav"))).await.unwrap();
    rig.engine.seek(5000).await.unwrap();
    rig.engine.pause().await.unwrap();
    rig.engine.play().await.unwrap();
    rig.play("c.wav").await;
    assert!(started.elapsed() < Duration::from_millis(500));
    rig.engine.release().await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn releases_and_starts_again() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(30.0, 0.5));
    rig.play("a.wav").await;
    rig.reach("a.wav", 100).await;
    rig.engine.release().await.unwrap();
    assert_eq!(rig.device.opened.load(SeqCst), rig.device.closed.load(SeqCst));
    assert!(rig.engine.play().await.is_err());
    let served = rig.server.served.load(SeqCst);
    while rig.events.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.server.served.load(SeqCst), served);
    assert!(rig.events.try_recv().is_err());

    rig.engine.release().await.unwrap();
    rig.engine.activate().await.unwrap();
    rig.engine.activate().await.unwrap();
    rig.engine.load(&track("a.wav"), 29_000, true).await.unwrap();
    rig.ended("a.wav").await;
    rig.engine.release().await.unwrap();
    assert_eq!(rig.device.opened.load(SeqCst), rig.device.closed.load(SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn buffers_only_a_little() {
    let mut rig = Rig::new().await;
    // 60 секунд — это 11,5 МБ.
    rig.server.add("a.wav", wav(60.0, 0.5));
    rig.engine.load(&track("a.wav"), 0, false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    let limit = crate::http::BUFFER + 700 * 1024;
    let served = rig.server.served.load(SeqCst);
    assert!(served > 100_000 && served < limit, "{served}");
    assert_eq!(rig.device.loud(), 0);

    rig.engine.play().await.unwrap();
    rig.reach("a.wav", 4_000).await;
    rig.engine.pause().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let consumed = rig.device.loud() * 4;
    let served = rig.server.served.load(SeqCst);
    assert!(served < consumed + limit, "отдано {served}, сыграно {consumed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_holds_the_position() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(6.0, 0.5));
    rig.play("a.wav").await;
    rig.reach("a.wav", 1_000).await;
    rig.engine.pause().await.unwrap();
    // Устройство за это время закрывается по простою.
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(rig.device.closed.load(SeqCst), 1);
    let loud = rig.device.loud();
    rig.engine.play().await.unwrap();
    rig.ended("a.wav").await;
    assert!(rig.device.loud() > loud);
    near(rig.device.loud(), 6.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn reopens_a_lost_device() {
    let mut rig = Rig::new().await;
    rig.server.add("a.wav", wav(5.0, 0.5));
    rig.play("a.wav").await;
    rig.reach("a.wav", 500).await;
    let lose = |rig: &Rig| rig.device.broken.lock().unwrap().as_ref().unwrap().store(true, SeqCst);
    lose(&rig);
    rig.ended("a.wav").await;
    assert_eq!(rig.device.opened.load(SeqCst), 2);
    near(rig.device.loud(), 5.0);

    rig.play("a.wav").await;
    rig.reach("a.wav", 100).await;
    rig.device.fail.store(true, SeqCst);
    lose(&rig);
    loop {
        if let EngineEvent::EngineFailed(_) = rig.event().await {
            break;
        }
    }
    rig.engine.release().await.unwrap();
    assert!(rig.engine.activate().await.is_err());
    rig.device.fail.store(false, SeqCst);
    rig.engine.activate().await.unwrap();
}

// --- загрузки

struct Disk {
    dir: std::path::PathBuf,
    store: Arc<Store>,
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Disk {
    fn new(name: &str) -> Disk {
        let dir = std::env::temp_dir().join(format!("kamerton-player-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir);
        store.configure(|c| c.enabled = true);
        store.set_ready(true);
        Disk { dir, store }
    }

    async fn wait(&self, what: &str, done: impl Fn(&Store) -> bool) {
        for _ in 0..1000 {
            if done(&self.store) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("не дождались: {what}, {:?}", self.store.view());
    }

    async fn done(&self, raw: &str) -> Vec<u8> {
        let id = track(raw).id;
        self.wait("файл готов", |s| s.file(&id).is_some()).await;
        std::fs::read(self.store.file(&id).unwrap().path).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_and_plays_without_network() {
    let disk = Disk::new("offline");
    let mut rig = Rig::with_store(Some(disk.store.clone())).await;
    let data = wav(3.0, 0.5);
    rig.server.add("a.wav", data.clone());
    // Обрывы и протухший адрес загрузке не мешают.
    rig.server.cut.store(2, SeqCst);
    crate::download::spawn(disk.store.clone(), rig.resolver.clone(), tuning(), Duration::ZERO);
    disk.store.add([track("a.wav")], Owner::Manual);
    assert_eq!(disk.done("a.wav").await, data);

    rig.server.down.store(true, SeqCst);
    let calls = rig.resolver.calls.load(SeqCst);
    rig.play("a.wav").await;
    rig.ended("a.wav").await;
    near(rig.device.loud(), 3.0);
    rig.engine.load(&track("a.wav"), 2000, true).await.unwrap();
    rig.ended("a.wav").await;
    near(rig.device.loud(), 4.0);
    assert_eq!(rig.resolver.calls.load(SeqCst), calls, "сеть не понадобилась");
    rig.engine.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn resumes_from_the_same_place() {
    let disk = Disk::new("resume");
    let rig = Rig::new().await;
    let data = wav(20.0, 0.5);
    rig.server.add("a.wav", data.clone());
    disk.store.add([track("a.wav")], Owner::Manual);
    // Прошлый запуск оставил начало файла.
    let job = disk.store.claim().unwrap();
    std::fs::write(&job.part, &data[..100_000]).unwrap();
    disk.store.progress(&job.track.id, 100_000, Some(data.len() as u64));
    disk.store.release(&job.track.id, Outcome::Again, "", None);
    crate::download::spawn(disk.store.clone(), rig.resolver.clone(), tuning(), Duration::ZERO);
    assert_eq!(disk.done("a.wav").await, data);
    assert_eq!(rig.server.requests.lock().unwrap()[0], ("a.wav".into(), 100_000));
}

#[tokio::test(flavor = "multi_thread")]
async fn starts_over_when_the_file_changed() {
    let disk = Disk::new("changed");
    let rig = Rig::new().await;
    let data = wav(5.0, 0.5);
    rig.server.add("a.wav", data.clone());
    disk.store.add([track("a.wav")], Owner::Manual);
    let job = disk.store.claim().unwrap();
    std::fs::write(&job.part, vec![7; 50_000]).unwrap();
    disk.store.progress(&job.track.id, 50_000, Some(777_777));
    disk.store.release(&job.track.id, Outcome::Again, "", None);
    crate::download::spawn(disk.store.clone(), rig.resolver.clone(), tuning(), Duration::ZERO);
    assert_eq!(disk.done("a.wav").await, data);
}

#[tokio::test(flavor = "multi_thread")]
async fn damaged_file_falls_back_to_network() {
    let disk = Disk::new("damaged");
    let mut rig = Rig::with_store(Some(disk.store.clone())).await;
    let data = wav(3.0, 0.5);
    rig.server.add("a.wav", data.clone());
    crate::download::spawn(disk.store.clone(), rig.resolver.clone(), tuning(), Duration::ZERO);
    disk.store.add([track("a.wav")], Owner::Manual);
    disk.done("a.wav").await;
    // Тот же размер, но внутри мусор.
    std::fs::write(disk.store.file(&track("a.wav").id).unwrap().path, vec![0; data.len()]).unwrap();
    rig.play("a.wav").await;
    rig.ended("a.wav").await;
    near(rig.device.loud(), 3.0);
    assert_eq!(disk.done("a.wav").await, data, "скачан заново");
    rig.engine.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn no_network_pauses_and_bad_track_fails() {
    let disk = Disk::new("down");
    let rig = Rig::new().await;
    crate::download::spawn(disk.store.clone(), rig.resolver.clone(), tuning(), Duration::ZERO);
    disk.store.add([track("нет.wav")], Owner::Manual);
    disk.wait("ошибка", |s| s.status(&track("нет.wav").id).unwrap().state == State::Failed).await;
    rig.server.add("a.wav", wav(1.0, 0.5));
    rig.server.down.store(true, SeqCst);
    disk.store.add([track("a.wav")], Owner::Manual);
    disk.wait("нет сети", |s| s.view().halt == Some(Halt::Offline)).await;
    assert_eq!(disk.store.status(&track("a.wav").id).unwrap().state, State::Queued);
    rig.server.down.store(false, SeqCst);
    disk.store.retry(None);
    disk.done("a.wav").await;
}

fn resident_kb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|l| l.trim().split(' ').next()?.parse().ok()).unwrap_or(0)
}

/// Файлы идут сразу на диск: пятьсот загрузок не копятся в памяти.
/// `cargo test -p kamerton-player five_hundred -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "пишет на диск около 90 МБ"]
async fn five_hundred_downloads_do_not_grow_memory() {
    let disk = Disk::new("many");
    let rig = Rig::new().await;
    let data = wav(1.0, 0.5);
    let names: Vec<String> = (0..500).map(|i| format!("{i}.wav")).collect();
    for name in &names {
        rig.server.add(name, data.clone());
    }
    crate::download::spawn(disk.store.clone(), rig.resolver.clone(), tuning(), Duration::ZERO);
    let mut seen = Vec::new();
    for part in names.chunks(100) {
        disk.store.add(part.iter().map(|n| track(n)), Owner::Manual);
        for name in part {
            disk.done(name).await;
        }
        seen.push(resident_kb());
    }
    println!("{} байт в файле, память после каждой сотни, КБ: {seen:?}", data.len());
    assert!(seen[4] < seen[0] + 5 * 1024, "{seen:?}");
}

/// Запускать с `TMPDIR` на разделе в 1 МБ.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "нужен крошечный раздел"]
async fn full_disk_stops_downloads() {
    let disk = Disk::new("full");
    let rig = Rig::new().await;
    for name in ["a.wav", "b.wav"] {
        rig.server.add(name, wav(20.0, 0.5));
    }
    crate::download::spawn(disk.store.clone(), rig.resolver.clone(), tuning(), Duration::ZERO);
    disk.store.add([track("a.wav"), track("b.wav")], Owner::Manual);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let view = disk.store.view();
    println!("{:?} {:?}", view.halt, view.items.iter().map(|i| i.status).collect::<Vec<_>>());
    assert_eq!(view.halt, Some(kamerton_core::downloads::Halt::DiskFull));
    assert!(view.items.iter().all(|i| i.status.state == kamerton_core::downloads::State::Queued));
}

// --- плавность

fn fades(smooth: bool, crossfade_ms: u32) -> Transitions {
    Transitions { smooth, crossfade_ms }
}

/// Сколько секунд звучало между этими уровнями.
fn between(heard: &[f32], low: f32, high: f32) -> f64 {
    heard.iter().filter(|s| **s > low && **s < high).count() as f64 / f64::from(RATE)
}

impl Rig {
    /// Два долгих трека, первый — за пять секунд до конца.
    async fn near_the_end(a: &Track, b: &Track, crossfade_ms: u32) -> Rig {
        let rig = Rig::new().await;
        rig.server.add("a.wav", wav(31.0, 0.5));
        rig.server.add("b.wav", wav(31.0, 0.25));
        rig.engine.set_transitions(fades(false, crossfade_ms)).await.unwrap();
        rig.engine.load(a, 26_000, true).await.unwrap();
        rig.engine.set_next(Some(b)).await.unwrap();
        rig
    }

    async fn advanced(&mut self) {
        self.until(|e| matches!(e, EngineEvent::Advanced { .. })).await;
    }

    /// Весь звук от первого громкого места.
    fn heard(&self) -> Vec<f32> {
        let heard = self.device.heard.lock().unwrap().clone();
        let first = heard.iter().position(|s| *s > 0.4995).unwrap();
        heard[first..].to_vec()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn smooth_pause_fades_out_and_back() {
    let mut rig = Rig::new().await;
    // До и после `activate` настройка одна и та же.
    rig.engine.release().await.unwrap();
    rig.engine.set_transitions(fades(true, 0)).await.unwrap();
    rig.engine.activate().await.unwrap();
    rig.server.add("a.wav", wav(8.0, 0.5));
    rig.play("a.wav").await;
    rig.reach("a.wav", 1_000).await;
    rig.device.heard.lock().unwrap().clear();
    rig.engine.pause().await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    let out = std::mem::take(&mut *rig.device.heard.lock().unwrap());
    let fall = between(&out, 0.0001, 0.4999);
    assert!((0.27..0.31).contains(&fall), "затухание {fall}");
    let start = out.iter().position(|s| *s < 0.4999).unwrap();
    assert!(out[start..].is_sorted_by(|a, b| a >= b), "громкость только падает");
    assert_eq!(out.last(), Some(&0.0), "после затухания тишина");

    rig.engine.play().await.unwrap();
    rig.ended("a.wav").await;
    let back = rig.device.heard.lock().unwrap().clone();
    let first = back.iter().position(|s| *s > 0.0001).unwrap();
    let rise = back[first..].iter().position(|s| *s > 0.4999).unwrap() as f64 / f64::from(RATE);
    assert!((0.27..0.31).contains(&rise), "нарастание {rise}");
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_change_fades_but_seek_does_not() {
    let mut rig = Rig::new().await;
    rig.engine.set_transitions(fades(true, 0)).await.unwrap();
    rig.server.add("a.wav", wav(31.0, 0.5));
    rig.server.add("b.wav", wav(31.0, 0.25));
    rig.play("a.wav").await;
    rig.reach("a.wav", 1_000).await;
    rig.device.heard.lock().unwrap().clear();
    rig.engine.seek(20_000).await.unwrap();
    rig.reach("a.wav", 20_500).await;
    let seek = between(&std::mem::take(&mut *rig.device.heard.lock().unwrap()), 0.0001, 0.4999);
    assert!(seek < 0.03, "перемотка {seek}");

    rig.play("b.wav").await;
    rig.reach("b.wav", 500).await;
    let heard = rig.device.heard.lock().unwrap().clone();
    let silent = heard.iter().position(|s| *s < 0.0001).unwrap();
    let fall = between(&heard[..silent], 0.0001, 0.4999);
    assert!((0.13..0.16).contains(&fall), "смена трека {fall}");
}

#[tokio::test(flavor = "multi_thread")]
async fn crossfade_overlaps_the_tracks_without_a_dip() {
    let mut rig = Rig::near_the_end(&track("a.wav"), &track("b.wav"), 2_000).await;
    rig.advanced().await;
    rig.reach("b.wav", 3_000).await;
    let heard = rig.heard();
    let alone = heard.iter().position(|s| (*s - 0.5).abs() > 0.002).unwrap() as f64 / f64::from(RATE);
    assert!((2.9..3.05).contains(&alone), "до наложения {alone}");
    let mixed = heard.iter().position(|s| (*s - 0.25).abs() < 0.0001).unwrap() as f64 / f64::from(RATE) - alone;
    assert!((1.9..2.05).contains(&mixed), "наложение {mixed}");
    let body = &heard[..(RATE as f64 * 5.5) as usize];
    let (min, max) = body.iter().fold((1.0f32, 0.0f32), |(a, b), s| (a.min(*s), b.max(*s)));
    // Два уровня с постоянной мощностью: не тише нового трека и не громче корня из суммы квадратов.
    assert!(min > 0.249 && max < 0.56, "{min} {max}");
    let step = body.windows(2).map(|w| (w[0] - w[1]).abs()).fold(0.0, f32::max);
    assert!(step < 0.001, "щелчок {step}");
}

#[tokio::test(flavor = "multi_thread")]
async fn crossfade_is_skipped_inside_an_album_and_for_short_tracks() {
    let of = |raw: &str| Track { album_id: Some(MediaId::new("test", Kind::Album, "x")), ..track(raw) };
    let mut rig = Rig::near_the_end(&of("a.wav"), &of("b.wav"), 2_000).await;
    rig.advanced().await;
    rig.reach("b.wav", 500).await;
    let mixed = between(&rig.heard(), 0.2505, 0.4995);
    assert!(mixed < 0.001, "альбом {mixed}");

    let mut rig = Rig::new().await;
    rig.engine.set_transitions(fades(false, 2_000)).await.unwrap();
    rig.server.add("a.wav", wav(4.0, 0.5));
    rig.server.add("b.wav", wav(4.0, 0.25));
    rig.play("a.wav").await;
    rig.engine.set_next(Some(&track("b.wav"))).await.unwrap();
    rig.advanced().await;
    rig.reach("b.wav", 500).await;
    let mixed = between(&rig.heard(), 0.2505, 0.4995);
    assert!(mixed < 0.001, "короткие {mixed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_next_track_gets_a_shorter_crossfade() {
    let mut rig = Rig::near_the_end(&track("a.wav"), &track("b.wav"), 4_000).await;
    rig.engine.set_next(None).await.unwrap();
    rig.reach("a.wav", 29_000).await;
    rig.engine.set_next(Some(&track("b.wav"))).await.unwrap();
    rig.advanced().await;
    rig.reach("b.wav", 3_000).await;
    let heard = rig.heard();
    let alone = heard.iter().position(|s| (*s - 0.5).abs() > 0.002).unwrap() as f64 / f64::from(RATE);
    let all = heard.iter().position(|s| (*s - 0.25).abs() < 0.0001).unwrap() as f64 / f64::from(RATE);
    assert!(alone > 2.9 && (4.8..5.1).contains(&all), "{alone} {all}");
    assert!(heard[..RATE as usize * 5].iter().all(|s| *s > 0.249), "тишины нет");
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_seek_and_load_work_during_a_crossfade() {
    let mut rig = Rig::near_the_end(&track("a.wav"), &track("b.wav"), 4_000).await;
    rig.advanced().await;
    rig.engine.pause().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    rig.device.heard.lock().unwrap().clear();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.device.loud(), 0, "на паузе молчат оба");
    rig.engine.play().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rig.device.heard.lock().unwrap().iter().any(|s| *s > 0.4), "старый трек продолжает затихать");

    // Перемотка относится к новому треку, старый замолкает.
    rig.engine.seek(20_000).await.unwrap();
    rig.reach("b.wav", 20_500).await;
    rig.device.heard.lock().unwrap().clear();
    rig.reach("b.wav", 21_500).await;
    assert!(rig.device.heard.lock().unwrap().iter().all(|s| (*s - 0.25).abs() < 0.001), "играет только новый");

    let mut rig = Rig::near_the_end(&track("a.wav"), &track("b.wav"), 4_000).await;
    rig.server.add("c.wav", wav(31.0, 0.125));
    rig.advanced().await;
    rig.play("c.wav").await;
    rig.reach("c.wav", 500).await;
    rig.device.heard.lock().unwrap().clear();
    rig.reach("c.wav", 1_500).await;
    assert!(rig.device.heard.lock().unwrap().iter().all(|s| (*s - 0.125).abs() < 0.001), "играет только выбранный");
}

#[tokio::test(flavor = "multi_thread")]
async fn server_managed_volume_syncs_both_ways_without_double_attenuation() {
    let server = Server::start();
    server.add("a.wav", wav(4.0, 0.5));
    let resolver = Arc::new(Resolver {
        server: server.clone(),
        calls: AtomicUsize::new(0),
        hang: AtomicBool::new(false),
        error: Mutex::new(None),
    });
    let device = Arc::new(Device::default());
    device.managed_volume.store(true, SeqCst);
    let engine = StreamEngine::with_output(resolver, Arc::new(FakeOutput(device.clone())), tuning(), None);
    let mut events = engine.events();

    // Громкость, заданная до активации, сразу передаётся при открытии потока.
    engine.set_volume(0.4).await.unwrap();
    engine.activate().await.unwrap();
    assert_eq!(*device.opened_volumes.lock().unwrap(), [0.4]);

    // Внутренний ползунок отправляет громкость на сервер, а программный gain остаётся 1.0.
    engine.set_volume(0.25).await.unwrap();
    assert_eq!(*device.pushed_volumes.lock().unwrap(), [0.25]);
    engine.load(&track("a.wav"), 0, true).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let peak = device.heard.lock().unwrap().iter().copied().fold(0.0f32, f32::max);
    assert!((peak - 0.5).abs() < 0.02, "при серверной громкости двойного ослабления быть не должно, peak={peak}");

    // Внешнее изменение (скролл на таскбаре) приходит событием и сохраняется для переоткрытия потока.
    let pushed_before = device.pushed_volumes.lock().unwrap().len();
    let cb = device.on_volume.lock().unwrap().clone().expect("callback");
    cb(0.65);
    let got = timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(EngineEvent::VolumeChanged(v)) = events.recv().await {
                break v;
            }
        }
    })
    .await
    .expect("событие VolumeChanged");
    assert!((got - 0.65).abs() < 1e-5);
    assert_eq!(device.pushed_volumes.lock().unwrap().len(), pushed_before, "внешняя смена не должна эхом уходить обратно");

    // После обрыва устройство переоткрывается уже с новой внешней громкостью.
    device.broken.lock().unwrap().as_ref().unwrap().store(true, SeqCst);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(device.opened_volumes.lock().unwrap().last().copied(), Some(0.65));

    engine.release().await.unwrap();
}
