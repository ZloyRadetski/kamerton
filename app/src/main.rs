// Без консольного окна в сборке для Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod secrets;

use kamerton_app::Options;
use kamerton_core::{Backend, downloads::Store};
use kamerton_player::{StreamEngine, download_in_background, download_in_background_with_client};
use kamerton_spotify::Spotify;
use kamerton_ytmusic::YtMusic;
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

const USAGE: &str = "kamerton [--renderer software|femtovg]
  с фичей demo ещё:
    --demo [--screen <экран>]
    --screenshot <экран> <ширина>x<высота> <файл.png>";

#[derive(Default)]
struct Args {
    renderer: Option<String>,
    demo: bool,
    screen: Option<String>,
    screenshot: Option<(String, u32, u32, PathBuf)>,
}

fn parse() -> Option<Args> {
    let mut args = Args::default();
    let mut list = std::env::args().skip(1);
    while let Some(arg) = list.next() {
        match arg.as_str() {
            "--renderer" => args.renderer = Some(list.next()?),
            "--demo" => args.demo = true,
            "--screen" => args.screen = Some(list.next()?),
            "--screenshot" => {
                let screen = list.next()?;
                let size = list.next()?;
                let (width, height) = size.split_once('x')?;
                args.screenshot = Some((screen, width.parse().ok()?, height.parse().ok()?, list.next()?.into()));
            }
            _ => return None,
        }
    }
    Some(args)
}

/// Где лежат очередь и настройки.
fn data_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) { var("APPDATA") } else { var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share"))) };
    base.map(|b| b.join("kamerton"))
}

#[cfg(feature = "demo")]
fn start_demo(args: Args) -> Option<Result<(), String>> {
    use kamerton_app::demo;
    let screen = args.screenshot.as_ref().map(|s| &s.0).or(args.screen.as_ref());
    if screen.is_some_and(|s| !demo::SCREENS.contains(&s.as_str())) {
        return Some(Err(format!("экраны: {}", demo::SCREENS.join(", "))));
    }
    let result = match &args.screenshot {
        Some((screen, width, height, file)) => demo::screenshot(screen, *width, *height, file),
        None => demo::run(Options { renderer: args.renderer, data_dir: None }, args.screen.as_deref()),
    };
    Some(result.map_err(|e| e.to_string()))
}

#[cfg(not(feature = "demo"))]
fn start_demo(_: Args) -> Option<Result<(), String>> {
    None
}

fn start(renderer: Option<String>) -> Result<(), String> {
    let dir = data_dir().ok_or("не найдена папка для данных")?;
    let options = Options { renderer, data_dir: Some(dir.clone()) };
    kamerton_app::run_with(options, move || services(&dir)).map_err(|e| e.to_string())
}

/// Порядок здесь — порядок на экране выбора.
fn services(dir: &Path) -> Vec<Backend> {
    let secrets = Arc::new(secrets::SystemSecrets);
    let mut list = Vec::new();
    match YtMusic::new(secrets.clone(), Some(dir.join("ytmusic"))) {
        Ok(service) => {
            let store = Store::open(dir);
            let engine = Arc::new(StreamEngine::new(service.clone(), Some(store.clone())));
            match engine.media_client() {
                Ok(client) => {
                    service.use_media_client(client.clone());
                    download_in_background_with_client(store.clone(), service.clone(), client);
                }
                Err(_) => download_in_background(store.clone(), service.clone()),
            }
            list.push(Backend { engine, service, downloads: Some(store) });
        }
        Err(e) => eprintln!("YouTube Music недоступен: {e}"),
    }
    let spotify = Spotify::new(secrets, dir.join("spotify"));
    list.push(Backend { engine: spotify.engine(), service: spotify, downloads: None });
    list
}

/// Когда в машине только NVIDIA, не даём libglvnd загружать рядом Mesa: она ничего не рисует,
/// а вместе с LLVM занимает около 30 МБ памяти.
#[cfg(target_os = "linux")]
fn skip_unused_egl_vendor() {
    const CHOICE: &str = "__EGL_VENDOR_LIBRARY_FILENAMES";
    const NVIDIA: &str = "/usr/share/glvnd/egl_vendor.d/10_nvidia.json";
    let chosen = [CHOICE, "__EGL_VENDOR_LIBRARY_DIRS"].iter().any(|name| std::env::var_os(name).is_some());
    // Модуль `nvidia` есть только у фирменного драйвера: с nouveau рисует как раз Mesa.
    if !chosen && Path::new(NVIDIA).exists() && Path::new("/sys/module/nvidia").exists() && only_nvidia_gpu() {
        // SAFETY: зовётся первым делом в `main`, других потоков ещё нет.
        unsafe { std::env::set_var(CHOICE, NVIDIA) };
    }
}

/// Все видеокарты от NVIDIA. Любую непонятную считаем чужой.
#[cfg(target_os = "linux")]
fn only_nvidia_gpu() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else { return false };
    let mut cards = entries
        .flatten()
        // `card0` — видеокарта, `card0-DP-1` — её разъём.
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("card") && !name.contains('-')
        })
        .map(|entry| std::fs::read_to_string(entry.path().join("device/vendor")))
        .peekable();
    cards.peek().is_some() && cards.all(|vendor| vendor.is_ok_and(|id| id.trim() == "0x10de"))
}

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    skip_unused_egl_vendor();
    let Some(args) = parse() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let result = if args.demo || args.screenshot.is_some() {
        start_demo(args).unwrap_or_else(|| Err("программа собрана без демонстрации".into()))
    } else {
        start(args.renderer)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::{AuthState, Kind, MediaId, Service, StreamResolver};
    use std::time::{Duration, Instant};

    /// Сколько ждать адрес звука с сохранённым входом.
    /// `cargo test -p kamerton --bin kamerton stream_timing -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "ходит в YouTube с сохранённым входом"]
    async fn stream_timing() {
        let service = YtMusic::new(Arc::new(secrets::SystemSecrets), data_dir().map(|d| d.join("ytmusic"))).unwrap();
        let premium = match service.restore().await.unwrap() {
            AuthState::SignedIn { premium, .. } => format!("вход есть, premium: {premium:?}"),
            AuthState::SignedOut => "входа нет".into(),
        };
        println!("{premium}");
        for raw in ["4D7u5KF7SP8", "dQw4w9WgXcQ", "fJ9rUzIMcZQ", "4D7u5KF7SP8"] {
            let started = Instant::now();
            let result = tokio::time::timeout(Duration::from_secs(14), service.resolve(&MediaId::new("ytmusic", Kind::Track, raw))).await;
            let outcome = match result {
                Ok(Ok(_)) => "есть".into(),
                Ok(Err(error)) => error.to_string(),
                Err(_) => "не дождались".into(),
            };
            println!("{raw}: {:.2?} {outcome}", started.elapsed());
        }
    }

    struct NoNetwork;

    #[async_trait::async_trait]
    impl StreamResolver for NoNetwork {
        async fn resolve(&self, _: &MediaId) -> kamerton_core::Result<kamerton_core::AudioStream> {
            Err(kamerton_core::Error::Offline)
        }
    }

    /// Настоящий файл с YouTube скачивается целиком и играет с диска без сети.
    /// `cargo test -p kamerton --bin kamerton live_download -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "ходит в YouTube без входа"]
    async fn live_download() {
        use kamerton_core::{Engine, EngineEvent, Track, downloads::{Owner, State}};
        let dir = std::env::temp_dir().join(format!("kamerton-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let track = Track {
            id: MediaId::new("ytmusic", Kind::Track, "jNQXAC9IVRw"),
            title: String::new(),
            artists: vec![],
            album: None,
            album_id: None,
            duration_ms: Some(19_000),
            added_at: None,
            plays: None,
            artwork: Default::default(),
            url: None,
        };
        let store = Store::open(&dir);
        store.configure(|c| c.enabled = true);
        store.set_ready(true);
        download_in_background(store.clone(), YtMusic::new(Arc::new(kamerton_core::MemorySecrets::default()), None).unwrap());
        store.add([track.clone()], Owner::Manual);
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(40) && !matches!(store.view().items[0].status.state, State::Done | State::Failed) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let view = store.view();
        println!("{:?}, {} байт, {:.1?}, остановка: {:?}", view.items[0].status, view.items[0].bytes, started.elapsed(), view.halt);

        let engine = StreamEngine::new(Arc::new(NoNetwork), Some(store.clone()));
        let mut events = engine.events();
        engine.activate().await.unwrap();
        engine.set_volume(0.0).await.unwrap();
        engine.load(&track, 0, true).await.unwrap();
        let played = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(EngineEvent::Status { playing: true, position_ms, .. }) if position_ms > 1500 => break Ok(position_ms),
                    Ok(EngineEvent::Failed { error, .. } | EngineEvent::EngineFailed(error)) => break Err(error),
                    _ => {}
                }
            }
        })
        .await;
        engine.release().await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        println!("с диска: {played:?}");
        assert_eq!(view.items[0].status.state, State::Done);
        assert!(matches!(played, Ok(Ok(_))));
    }
}
