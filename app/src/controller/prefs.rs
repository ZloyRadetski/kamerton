//! Мелкие настройки интерфейса: переключатели, недавние запросы, где остановились.

use super::{LIKED_RAW, is_liked_playlist, is_liked_youtube};
use kamerton_core::Collection;
use crate::i18n::Language;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LyricsProvider {
    Service,
    Lrclib,
    Simpmusic,
    Karalyr,
    Kugou,
    Netease,
}

impl LyricsProvider {
    pub const ALL: [Self; 6] = [Self::Service, Self::Lrclib, Self::Simpmusic, Self::Karalyr, Self::Kugou, Self::Netease];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Service => "service",
            Self::Lrclib => "lrclib",
            Self::Simpmusic => "simpmusic",
            Self::Karalyr => "karalyr",
            Self::Kugou => "kugou",
            Self::Netease => "netease",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "service" => Some(Self::Service),
            "lrclib" => Some(Self::Lrclib),
            "simpmusic" => Some(Self::Simpmusic),
            "karalyr" => Some(Self::Karalyr),
            "kugou" => Some(Self::Kugou),
            "netease" => Some(Self::Netease),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricsProviderPref {
    pub id: LyricsProvider,
    pub enabled: bool,
}

fn deserialize_lyrics_providers<'de, D>(d: D) -> Result<Vec<LyricsProviderPref>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct Raw {
        id: String,
        enabled: bool,
    }
    let raw = Vec::<Raw>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .filter_map(|r| LyricsProvider::parse(&r.id).map(|id| LyricsProviderPref { id, enabled: r.enabled }))
        .collect())
}

pub fn default_lyrics_providers() -> Vec<LyricsProviderPref> {
    LyricsProvider::ALL.into_iter().map(|id| LyricsProviderPref { id, enabled: true }).collect()
}

/// Самое долгое наложение треков, в секундах.
pub const CROSSFADE_MAX: u32 = 12;

/// Шаг и предел сдвига текста, в миллисекундах.
pub const LYRICS_SHIFT_STEP: i32 = 250;
pub const LYRICS_SHIFT_MAX: i32 = 15_000;

fn default_true() -> bool {
    true
}

/// Настройки видимости и относительной ширины колонок в списках треков (ПК).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackColumnsPref {
    pub artist: bool,
    pub album: bool,
    pub added: bool,
    pub duration: bool,
    pub plays: bool,
    pub w_title: f32,
    pub w_artist: f32,
    pub w_album: f32,
    pub w_added: f32,
    pub w_duration: f32,
    pub w_plays: f32,
}

impl Default for TrackColumnsPref {
    fn default() -> Self {
        Self {
            artist: true,
            album: true,
            added: false,
            duration: true,
            plays: true,
            w_title: 300.0,
            w_artist: 180.0,
            w_album: 180.0,
            w_added: 115.0,
            w_duration: 76.0,
            w_plays: 136.0,
        }
    }
}

impl TrackColumnsPref {
    pub fn normalize(&mut self) {
        let def = Self::default();
        let fix = |val: &mut f32, fallback: f32| {
            if !val.is_finite() || *val < 10.0 || *val > 4000.0 {
                *val = fallback;
            }
        };
        fix(&mut self.w_title, def.w_title);
        fix(&mut self.w_artist, def.w_artist);
        fix(&mut self.w_album, def.w_album);
        fix(&mut self.w_added, def.w_added);
        fix(&mut self.w_duration, def.w_duration);
        fix(&mut self.w_plays, def.w_plays);
    }

    pub fn toggle(&mut self, col: i32) -> bool {
        match col {
            1 => self.artist = !self.artist,
            2 => self.album = !self.album,
            3 => self.added = !self.added,
            4 => self.duration = !self.duration,
            5 => self.plays = !self.plays,
            _ => return false,
        }
        true
    }

    pub fn set_widths(&mut self, widths: [f32; 6]) {
        self.w_title = widths[0];
        self.w_artist = widths[1];
        self.w_album = widths[2];
        self.w_added = widths[3];
        self.w_duration = widths[4];
        self.w_plays = widths[5];
        self.normalize();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub tint: bool,
    pub words: bool,
    /// Плавная пауза, продолжение и смена трека.
    pub smooth: bool,
    /// Наложение конца трека на начало следующего, в секундах.
    pub crossfade: u32,
    /// Клип вместо обложки.
    pub clips: bool,
    /// Анимированные обложки альбомов.
    pub motion: bool,
    /// Старое поле до списка провайдеров; переносится в `lyrics_providers` при загрузке.
    #[serde(default = "default_true", skip_serializing)]
    netease: bool,
    /// Порядок и включённость провайдеров текстов.
    #[serde(default, deserialize_with = "deserialize_lyrics_providers")]
    pub lyrics_providers: Vec<LyricsProviderPref>,
    /// Трек и источник текста → на сколько миллисекунд показывать строки позже (меньше нуля — раньше).
    pub lyrics_shifts: HashMap<String, i32>,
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
    /// Видимость и ширина колонок в списке треков.
    pub track_columns: TrackColumnsPref,
    /// Порядок треков, выбранный для списка.
    pub sorts: HashMap<String, kamerton_core::arrange::Sort>,
    /// Закреплённое во всех сервисах, свежее сверху.
    pub pins: Vec<kamerton_core::Collection>,
    /// Недавние плейлисты для окна «Добавить в плейлист» (сервис → id).
    pub recent_playlists: HashMap<String, Vec<String>>,
    pub recents: HashMap<String, Vec<String>>,
    /// Сервис → альбомы и плейлисты, которые держим скачанными.
    pub kept: HashMap<String, Vec<Collection>>,
    /// Сервис → название трека и позиция, для строки в настройках.
    pub last: HashMap<String, (String, u64)>,
    /// Эффекты от слов в тексте песни.
    pub effects: bool,
    /// Эффекты, выключенные по отдельности.
    pub effects_off: Vec<String>,
    /// Проверять обновления Kamerton автоматически.
    #[serde(default = "default_true")]
    pub auto_update: bool,
    /// Unix-время последней проверки обновлений.
    pub last_update_check: u64,
    /// Версия, бейдж которой пользователь решил скрыть.
    pub skipped_version: Option<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            tint: true,
            words: true,
            smooth: true,
            crossfade: 0,
            clips: true,
            motion: true,
            netease: true,
            lyrics_providers: default_lyrics_providers(),
            lyrics_shifts: HashMap::new(),
            language: Language::Auto,
            close_action: CloseAction::Ask,
            autoplay: true,
            blocklist: kamerton_core::Blocklist::default(),
            window_size: None,
            track_columns: TrackColumnsPref::default(),
            sorts: HashMap::new(),
            pins: Vec::new(),
            recent_playlists: HashMap::new(),
            recents: HashMap::new(),
            kept: HashMap::new(),
            last: HashMap::new(),
            effects: true,
            effects_off: Vec::new(),
            auto_update: true,
            last_update_check: 0,
            skipped_version: None,
        }
    }
}

impl Prefs {
    pub fn load(dir: &Path) -> Self {
        let mut prefs: Self =
            std::fs::read(dir.join("ui.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        prefs.normalize();
        prefs
    }

    pub fn normalize(&mut self) {
        self.track_columns.normalize();
        self.crossfade = self.crossfade.min(CROSSFADE_MAX);
        self.merge_liked();
        if self.lyrics_providers.is_empty() {
            self.lyrics_providers = default_lyrics_providers();
            if let Some(netease) = self.lyrics_providers.iter_mut().find(|p| p.id == LyricsProvider::Netease) {
                netease.enabled = self.netease;
            }
            return;
        }
        let mut seen = Vec::new();
        self.lyrics_providers.retain(|p| {
            if seen.contains(&p.id) {
                false
            } else {
                seen.push(p.id);
                true
            }
        });
        for id in LyricsProvider::ALL {
            if !seen.contains(&id) {
                self.lyrics_providers.push(LyricsProviderPref { id, enabled: true });
            }
        }
    }

    /// «Понравившаяся музыка» YouTube — тот же список, что «Любимые треки»: закреплённое и скачанное
    /// переезжает на оставшуюся карточку.
    fn merge_liked(&mut self) {
        for list in self.kept.values_mut().chain([&mut self.pins]) {
            for card in list.iter_mut().filter(|c| is_liked_youtube(&c.id)) {
                card.id.raw = LIKED_RAW.into();
            }
            let mut seen = HashSet::new();
            list.retain(|c| !is_liked_playlist(&c.id) || seen.insert(c.id.clone()));
        }
    }

    /// Название «Любимых треков» зависит от языка, поэтому в сохранённых карточках его обновляем.
    pub fn rename_liked(&mut self, title: &str, subtitle: &str) {
        for card in self.kept.values_mut().flatten().chain(&mut self.pins).filter(|c| is_liked_playlist(&c.id)) {
            card.title = title.into();
            card.subtitle = subtitle.into();
        }
    }

    pub fn enabled_lyrics_providers(&self) -> Vec<LyricsProvider> {
        self.lyrics_providers.iter().filter(|p| p.enabled).map(|p| p.id).collect()
    }

    /// Сдвинуть текст на `steps` шагов; ноль возвращает его на место.
    pub fn shift_lyrics(&mut self, key: String, steps: i32) {
        let old = self.lyrics_shifts.get(&key).copied().unwrap_or(0);
        let new = if steps == 0 { 0 } else { old.saturating_add(steps.saturating_mul(LYRICS_SHIFT_STEP)) };
        match new.clamp(-LYRICS_SHIFT_MAX, LYRICS_SHIFT_MAX) {
            0 => self.lyrics_shifts.remove(&key),
            new => self.lyrics_shifts.insert(key, new),
        };
    }

    pub fn toggle_lyrics_provider(&mut self, id: LyricsProvider) -> bool {
        if let Some(item) = self.lyrics_providers.iter_mut().find(|p| p.id == id) {
            item.enabled = !item.enabled;
            true
        } else {
            false
        }
    }

    pub fn move_lyrics_provider(&mut self, id: LyricsProvider, delta: i32) -> bool {
        let Some(pos) = self.lyrics_providers.iter().position(|p| p.id == id) else {
            return false;
        };
        let target = pos as isize + delta as isize;
        if target < 0 || target as usize >= self.lyrics_providers.len() || target as usize == pos {
            return false;
        }
        let item = self.lyrics_providers.remove(pos);
        self.lyrics_providers.insert(target as usize, item);
        true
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_netease_flag_and_normalizes_providers() {
        let mut old: Prefs = serde_json::from_str(r#"{"netease":false}"#).unwrap();
        old.normalize();
        assert_eq!(
            old.lyrics_providers,
            vec![
                LyricsProviderPref { id: LyricsProvider::Service, enabled: true },
                LyricsProviderPref { id: LyricsProvider::Lrclib, enabled: true },
                LyricsProviderPref { id: LyricsProvider::Simpmusic, enabled: true },
                LyricsProviderPref { id: LyricsProvider::Karalyr, enabled: true },
                LyricsProviderPref { id: LyricsProvider::Kugou, enabled: true },
                LyricsProviderPref { id: LyricsProvider::Netease, enabled: false },
            ]
        );

        // Неизвестные/удалённые провайдеры игнорируются без потери настроек.
        let mut partial: Prefs = serde_json::from_str(
            r#"{"lyrics_providers":[{"id":"lrclib","enabled":true},{"id":"lrclib","enabled":false},{"id":"removed_provider","enabled":true},{"id":"kugou","enabled":false}]}"#,
        )
        .unwrap();
        partial.normalize();
        assert_eq!(
            partial.lyrics_providers.iter().map(|p| (p.id, p.enabled)).collect::<Vec<_>>(),
            [
                (LyricsProvider::Lrclib, true),
                (LyricsProvider::Kugou, false),
                (LyricsProvider::Service, true),
                (LyricsProvider::Simpmusic, true),
                (LyricsProvider::Karalyr, true),
                (LyricsProvider::Netease, true),
            ]
        );
    }

    #[test]
    fn youtube_liked_playlist_becomes_ours() {
        let card = |service: &str, raw: &str| Collection {
            id: kamerton_core::MediaId::new(service, kamerton_core::Kind::Playlist, raw),
            title: raw.into(),
            subtitle: String::new(),
            track_count: None,
            artwork: Default::default(),
            url: None,
        };
        let mut prefs = Prefs {
            pins: vec![card("ytmusic", "LM"), card("ytmusic", "PL1"), card("ytmusic", LIKED_RAW), card("spotify", LIKED_RAW), card("spotify", "LM")],
            kept: HashMap::from([("ytmusic".into(), vec![card("ytmusic", "PL1"), card("ytmusic", "LM")])]),
            lyrics_providers: Vec::new(),
            ..Prefs::default()
        };
        prefs.normalize();
        prefs.rename_liked("Любимые треки", "Плейлист");
        let ids = |list: &[Collection]| list.iter().map(|c| (c.id.to_string(), c.title.clone())).collect::<Vec<_>>();
        let liked = "Любимые треки".to_owned();
        assert_eq!(
            ids(&prefs.pins),
            [
                (format!("ytmusic:playlist:{LIKED_RAW}"), liked.clone()),
                ("ytmusic:playlist:PL1".into(), "PL1".into()),
                (format!("spotify:playlist:{LIKED_RAW}"), liked.clone()),
                ("spotify:playlist:LM".into(), "LM".into()),
            ]
        );
        assert_eq!(ids(&prefs.kept["ytmusic"]), [("ytmusic:playlist:PL1".into(), "PL1".into()), (format!("ytmusic:playlist:{LIKED_RAW}"), liked)]);
    }

    #[test]
    fn toggles_and_reorders_lyrics_providers() {
        let mut prefs = Prefs::default();
        assert!(prefs.move_lyrics_provider(LyricsProvider::Lrclib, -1));
        assert_eq!(prefs.lyrics_providers[0].id, LyricsProvider::Lrclib);
        assert!(!prefs.move_lyrics_provider(LyricsProvider::Lrclib, -1));
        assert!(prefs.toggle_lyrics_provider(LyricsProvider::Netease));
        assert_eq!(
            prefs.enabled_lyrics_providers(),
            vec![
                LyricsProvider::Lrclib,
                LyricsProvider::Service,
                LyricsProvider::Simpmusic,
                LyricsProvider::Karalyr,
                LyricsProvider::Kugou
            ]
        );
    }

    #[test]
    fn track_columns_toggle_widths_and_normalize() {
        let mut prefs = Prefs::default();
        assert!(prefs.track_columns.artist);
        assert!(prefs.track_columns.album);
        assert!(!prefs.track_columns.added);
        assert!(prefs.track_columns.duration);
        assert!(prefs.track_columns.plays);

        assert!(prefs.track_columns.toggle(1));
        assert!(!prefs.track_columns.artist);
        assert!(prefs.track_columns.toggle(3));
        assert!(prefs.track_columns.added);
        assert!(!prefs.track_columns.toggle(99));

        prefs.track_columns.set_widths([400.0, f32::NAN, 5.0, 120.0, 90.0, 150.0]);
        assert_eq!(prefs.track_columns.w_title, 400.0);
        assert_eq!(prefs.track_columns.w_artist, TrackColumnsPref::default().w_artist);
        assert_eq!(prefs.track_columns.w_album, TrackColumnsPref::default().w_album);
        assert_eq!(prefs.track_columns.w_plays, 150.0);
    }
}
