//! Мелкие настройки интерфейса: переключатели, недавние запросы, где остановились.

use crate::i18n::Language;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::Path};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CloseAction {
    #[default]
    Ask,
    Tray,
    Quit,
}

impl CloseAction {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => CloseAction::Tray,
            2 => CloseAction::Quit,
            _ => CloseAction::Ask,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            CloseAction::Ask => 0,
            CloseAction::Tray => 1,
            CloseAction::Quit => 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub tint: bool,
    pub words: bool,
    /// Искать тексты ещё и в NetEase.
    pub netease: bool,
    /// Язык интерфейса: по умолчанию системный.
    pub language: Language,
    /// Что делать при закрытии окна, если есть трей.
    pub close_action: CloseAction,
    /// Автопродолжение очереди похожими треками.
    pub autoplay: bool,
    /// Чёрный список треков и исполнителей (по сервисам).
    pub blocklist: kamerton_core::Blocklist,
    /// Последний размер окна (ширина, высота в логических пикселях).
    pub window_size: Option<(u32, u32)>,
    /// Порядок треков, выбранный для списка.
    pub sorts: HashMap<String, kamerton_core::arrange::Sort>,
    /// Закреплённое во всех сервисах, свежее сверху.
    pub pins: Vec<kamerton_core::Collection>,
    /// Недавние плейлисты для окна «Добавить в плейлист» (сервис → id).
    pub recent_playlists: HashMap<String, Vec<String>>,
    pub recents: HashMap<String, Vec<String>>,
    /// Сервис → название трека и позиция, для строки в настройках.
    pub last: HashMap<String, (String, u64)>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            tint: true,
            words: true,
            netease: true,
            language: Language::Auto,
            close_action: CloseAction::Ask,
            autoplay: true,
            blocklist: kamerton_core::Blocklist::default(),
            window_size: None,
            sorts: HashMap::new(),
            pins: Vec::new(),
            recent_playlists: HashMap::new(),
            recents: HashMap::new(),
            last: HashMap::new(),
        }
    }
}

impl Prefs {
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join("ui.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) {
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(dir)?;
            let temp = dir.join("ui.json.new");
            std::fs::write(&temp, serde_json::to_vec(self)?)?;
            std::fs::rename(temp, dir.join("ui.json"))
        };
        if let Err(error) = write() {
            tracing::warn!("настройки не сохранены: {error}");
        }
    }
}
