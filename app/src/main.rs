// Без консольного окна в сборке для Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod secrets;

use kamerton_app::Options;
use kamerton_core::Backend;
use kamerton_player::StreamEngine;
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
        Ok(service) => list.push(Backend { engine: Arc::new(StreamEngine::new(service.clone())), service }),
        Err(e) => eprintln!("YouTube Music недоступен: {e}"),
    }
    let spotify = Spotify::new(secrets, dir.join("spotify"));
    list.push(Backend { engine: spotify.engine(), service: spotify });
    list
}

fn main() -> ExitCode {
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
