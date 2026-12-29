//! Демонстрация без аккаунтов и без звука: `kamerton --demo`.

mod content;
mod engine;
mod run;
mod service;

use kamerton_core::{Backend, Capabilities, ServiceInfo};
pub use run::{SCREENS, run, screenshot};
pub use service::DemoService;
use std::sync::Arc;

/// Как отвечает каталог.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Normal,
    Loading,
    Offline,
    Outdated,
}

#[derive(Debug, Clone, Default)]
pub struct Setup {
    pub mode: Mode,
    /// Первый запуск: ни в один сервис не вошли.
    pub signed_out: bool,
    /// Двести треков в каждом плейлисте, для замера памяти.
    pub long: bool,
}

pub const SPOTIFY: &str = "spotify";
pub const YTMUSIC: &str = "ytmusic";

pub fn backends(setup: &Setup) -> Vec<Backend> {
    let capabilities = Capabilities { library: true, likes: true, edit_playlists: true, lyrics: true, radio: true, related: true };
    [
        ServiceInfo { id: SPOTIFY, name: "Spotify", login_hint: "Нужен Premium. Четыре шага", capabilities },
        ServiceInfo { id: YTMUSIC, name: "YouTube Music", login_hint: "Вход через браузер", capabilities },
    ]
    .into_iter()
    .map(|info| Backend {
        service: DemoService::new(info, setup.mode, !setup.signed_out, setup.long),
        engine: Arc::new(engine::SilentEngine::new()),
    })
    .collect()
}

/// Обложка из самой программы. После `#` — номер копии, картинка та же.
pub fn art(name: &str) -> Option<&'static [u8]> {
    Some(match name.split('#').next()? {
        "blue" => include_bytes!("../../demo/covers/blue.jpg"),
        "fork" => include_bytes!("../../demo/covers/fork.jpg"),
        "lime" => include_bytes!("../../demo/covers/lime.jpg"),
        "pink" => include_bytes!("../../demo/covers/pink.jpg"),
        "sun" => include_bytes!("../../demo/covers/sun.jpg"),
        "violet" => include_bytes!("../../demo/covers/violet.jpg"),
        _ => return None,
    })
}
