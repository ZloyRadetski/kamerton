//! То, что интерфейс должен показать. Только данные, без Slint-объектов.

use crate::i18n::Locale;
use crate::video::Moving;
use kamerton_core::{
    MediaId,
    effects::{Group, Motion},
};
use std::sync::Arc;
use crate::ui::{ErrorFix, ErrorKind, LoadState, LoginFieldKind, LyricsState, PageStatus, RowKind, Screen, Turn};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackSpec {
    pub id: String,
    pub index: i32,
    pub title: String,
    pub artist: String,
    /// Имена и есть ли у исполнителя страница.
    pub artists: Vec<(String, bool)>,
    /// Есть куда перейти по названию.
    pub album: bool,
    pub album_name: String,
    pub added: String,
    /// Глобальные прослушивания из сервиса (например, «56 млн»).
    pub plays: String,
    /// Личные прослушивания пользователя в Kamerton.
    pub my_plays: i32,
    pub length: String,
    pub cover: i32,
    pub liked: bool,
    pub blocked: bool,
    /// Подобран рекомендациями (автопродолжение или радио).
    pub recommended: bool,
    /// Есть ли трек на диске и сколько процентов уже скачано.
    pub load: LoadState,
    pub percent: i32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardSpec {
    pub key: i32,
    pub title: String,
    pub info: String,
    pub cover: i32,
    pub round: bool,
    pub pinned: bool,
    /// Трек из меню уже в этом плейлисте.
    pub added: bool,
}

/// Строка списка на странице.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RowSpec {
    pub kind: RowKind,
    pub title: String,
    pub info: String,
    pub cover: i32,
    pub round: bool,
    pub boxed: bool,
    pub flag: bool,
    pub index: i32,
    pub track: TrackSpec,
    pub cards: Vec<CardSpec>,
    pub tracks: Vec<TrackSpec>,
}

impl RowSpec {
    pub fn new(kind: RowKind) -> Self {
        Self { kind, ..Self::default() }
    }

    pub fn section(title: &str) -> Self {
        Self { title: title.into(), index: -1, ..Self::new(RowKind::Section) }
    }

    pub fn small_section(title: &str, action: &str) -> Self {
        Self { info: action.into(), flag: true, ..Self::section(title) }
    }

    pub fn message(title: &str, info: &str) -> Self {
        Self { title: title.into(), info: info.into(), ..Self::new(RowKind::Message) }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub kind: ErrorKind,
    pub fix: ErrorFix,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageModel {
    pub status: PageStatus,
    pub rows: Vec<RowSpec>,
    pub failure: Option<Failure>,
    pub can_clear: bool,
    pub can_radio: bool,
    pub page_blocked: bool,
    pub can_download: bool,
    /// Открытый список хранится на диске целиком.
    pub kept: bool,
    /// Сохранён, но скачан не весь.
    pub unfinished: bool,
    pub queue_len: i32,
    /// На странице альбома колонка альбома лишняя.
    pub hide_album: bool,
    /// Грузится страница исполнителя, и обложка на ней будет круглой.
    pub round_head: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerModel {
    pub has_track: bool,
    pub id: String,
    pub title: String,
    pub artist: String,
    pub artists: Vec<(String, bool)>,
    pub album: bool,
    pub cover: i32,
    /// Номер карточки, из которой играем, и той, что ещё запускается; -1 — нет.
    pub source: i32,
    pub starting: i32,
    pub playing: bool,
    pub buffering: bool,
    pub recommended: bool,
    pub liked: bool,
    pub can_like: bool,
    pub can_save: bool,
    pub shuffle: bool,
    pub repeat: i32,
    pub length: String,
    pub volume: f32,
    pub lyrics_lines: Vec<kamerton_core::LyricLine>,
    pub lyrics_state: LyricsState,
    pub lyrics_source: String,
    pub lyrics_shift: String,
}

/// Загрузки активного сервиса: настройки, сводка и открытый вопрос.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DownloadsModel {
    pub available: bool,
    pub tab: bool,
    pub enabled: bool,
    pub auto: bool,
    pub count: i32,
    pub limit: i32,
    pub limits: Vec<String>,
    pub paused: bool,
    pub waiting: bool,
    pub failed: bool,
    pub any: bool,
    /// Очередь стоит, причина в `note`.
    pub stuck: bool,
    pub moving: bool,
    pub title: String,
    pub size: String,
    pub used: f32,
    pub note: String,
    pub folder: String,
    pub can_folder: bool,
    pub confirm_clear: bool,
    pub prompt: bool,
    pub prompt_title: String,
    pub prompt_text: String,
    pub prompt_action: String,
    /// Есть ещё и «Удалить скачанное».
    pub prompt_discard: bool,
}

/// Строка топа на вкладке «Статистика»: трек или исполнитель.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RankSpec {
    /// Номер трека на странице или карточки исполнителя; -1 — открыть нечего.
    pub index: i32,
    pub title: String,
    pub info: String,
    pub count: String,
    /// «раз» после числа; у исполнителей вместо него полоска.
    pub unit: String,
    pub cover: i32,
    /// Доля от первого места; ноль — полоски нет.
    pub share: f32,
}

/// Столбик графика.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BarSpec {
    /// Высота в долях от верха шкалы.
    pub share: f32,
    /// Подпись под столбиком, у большинства пустая.
    pub tick: String,
    pub name: String,
    pub value: String,
}

/// Число и подпись под ним.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FactSpec {
    pub value: String,
    /// Приглушённое продолжение: «из 30».
    pub suffix: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatsModel {
    pub period: i32,
    pub hours: i32,
    pub minutes: i32,
    pub range: String,
    /// Пусто — сравнивать не с чем.
    pub compare: String,
    pub can_play: bool,
    pub facts: Vec<FactSpec>,
    pub chart_title: String,
    pub streak: String,
    pub scale_top: String,
    pub scale_half: String,
    /// Номер самого высокого столбика; -1 — слушать было нечего.
    pub loudest: i32,
    pub loudest_title: String,
    pub bars: Vec<BarSpec>,
    pub tracks: Vec<RankSpec>,
    pub artists: Vec<RankSpec>,
}

/// Меняется само по ходу игры.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PositionModel {
    pub progress: f32,
    pub position: String,
    pub line: i32,
    /// Время трека в миллисекундах с учётом сдвига текста.
    pub lyrics_time_ms: i32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServiceRowModel {
    pub id: String,
    pub name: String,
    pub info: String,
    pub hint: String,
    pub active: bool,
    pub signed_in: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BlockedRowModel {
    pub id: String,
    pub name: String,
    pub artist: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChipSpec {
    pub title: String,
    pub token: String,
    pub active: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LyricsProviderRowModel {
    pub id: String,
    pub name: String,
    pub info: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsModel {
    pub services: Vec<ServiceRowModel>,
    pub unconnected: Vec<ServiceRowModel>,
    pub accounts: Vec<ServiceRowModel>,
    pub tint: bool,
    pub autoplay: bool,
    pub words: bool,
    pub has_fades: bool,
    /// Сервис играет сам: объясняем, почему настроек плавности нет.
    pub no_fades: bool,
    pub smooth: bool,
    pub crossfade: i32,
    pub crossfade_text: String,
    pub has_clips: bool,
    pub clips: bool,
    pub motion: bool,
    pub lyrics_providers: Vec<LyricsProviderRowModel>,
    pub has_lyrics: bool,
    pub language: i32,
    pub close_action: i32,
    pub has_tray: bool,
    pub block_featured: bool,
    pub blocked_items: Vec<BlockedRowModel>,
    pub confirm_logout: String,
    pub effects: bool,
    pub effect_list: Vec<EffectRowModel>,
    /// Строка настроек: сколько эффектов включено.
    pub effects_summary: String,
    /// Подсказка на экране выбора, пока ни на что не наведено.
    pub effects_hint: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EffectRowModel {
    pub id: String,
    pub name: String,
    /// Примеры слов через запятую.
    pub words: String,
    pub enabled: bool,
    pub group: Group,
    pub motion: Motion,
    pub colors: Vec<[u8; 3]>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoginModel {
    pub service_name: String,
    pub busy: bool,
    pub number: i32,
    pub total: i32,
    pub title: String,
    pub text: String,
    pub instructions: Vec<String>,
    pub link_label: String,
    pub link_url: String,
    pub code: String,
    pub field: LoginFieldKind,
    pub field_label: String,
    pub placeholder: String,
    pub note: String,
    pub action: String,
    pub waits: bool,
    pub failure: Option<Failure>,
    pub type_path: bool,
    /// Растёт, когда поле надо очистить.
    pub reset: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MenuModel {
    pub open: bool,
    pub is_card: bool,
    pub pinned: bool,
    pub can_pin_up: bool,
    pub can_pin_down: bool,
    pub title: String,
    pub artist: String,
    pub cover: i32,
    pub x: f32,
    pub y: f32,
    pub can_playlist: bool,
    /// Меню открыто в своём плейлисте.
    pub can_remove: bool,
    pub can_like: bool,
    pub liked: bool,
    pub can_radio: bool,
    pub can_related: bool,
    pub track_blocked: bool,
    pub artist_blocked: bool,
    pub can_artist: bool,
    pub can_album: bool,
    pub url: String,
    pub open_label: String,
    pub picking: bool,
    /// Открыто кнопкой «Сохранить»: вместе с плейлистами показываем любимые.
    pub saving: bool,
    pub loading: bool,
    pub playlists: Vec<CardSpec>,
    pub can_download: bool,
    pub load: LoadState,
    /// Карточка хранится на диске целиком.
    pub kept: bool,
    /// Сохранён, но скачан не весь.
    pub unfinished: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SortMenuModel {
    pub open: bool,
    pub collections: bool,
    pub has_album: bool,
    pub has_added: bool,
    pub has_plays: bool,
    pub has_author: bool,
    pub active: i32,
    pub reversed: bool,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackColumnsModel {
    pub show_artist: bool,
    pub show_album: bool,
    pub show_added: bool,
    pub show_duration: bool,
    pub show_plays: bool,
    pub w_title: f32,
    pub w_artist: f32,
    pub w_album: f32,
    pub w_added: f32,
    pub w_duration: f32,
    pub w_plays: f32,
    pub menu_open: bool,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToastModel {
    pub open: bool,
    pub text: String,
    pub error: Option<ErrorKind>,
    pub fix: ErrorFix,
    pub can_undo: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UpdateModel {
    pub title: String,
    pub current_version: String,
    pub auto_check: bool,
    pub badge: bool,
    pub checking: bool,
    pub downloading: bool,
    pub progress: i32,
    pub ready_restart: bool,
    pub available_version: String,
    pub release_url: String,
    pub repo_url: String,
    pub can_install: bool,
    pub status_text: String,
    pub is_error: bool,
    pub can_skip: bool,
}

/// Что показывать на месте большой обложки.
#[derive(Debug, Clone, PartialEq)]
pub struct FilmModel {
    pub seq: u64,
    pub track: MediaId,
    pub moving: Arc<Moving>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    pub film: Option<FilmModel>,
    pub screen: Screen,
    pub section: Screen,
    /// Номер открытой карточки коллекции (для подсветки в боковой панели); -1 — нет.
    pub opened_card: i32,
    pub wide: bool,
    pub side_player: bool,
    pub columns: i32,
    pub player_open: bool,
    pub lyrics_expanded: bool,
    pub has_library: bool,
    pub can_go_back: bool,
    pub service_name: String,
    pub context: String,
    pub page: PageModel,
    pub home_chips: Vec<ChipSpec>,
    /// Номер и место прокрутки.
    pub scroll: (i32, f32),
    /// Номер перехода и откуда приходит страница.
    pub turn: (u32, Turn),
    /// Номер смены трека и был ли это шаг назад.
    pub swap: (u32, bool),
    pub query: (u32, String),
    pub search_filter: i32,
    pub has_results: bool,
    pub search_focus: i32,
    pub find_focus: i32,
    pub library_tab: i32,
    pub player: PlayerModel,
    pub sidebar_pins: Vec<CardSpec>,
    pub sidebar: Vec<CardSpec>,
    pub settings: SettingsModel,
    pub devices_playing: String,
    pub login: LoginModel,
    pub menu: MenuModel,
    pub sort_menu: SortMenuModel,
    pub track_columns: TrackColumnsModel,
    pub close_prompt: bool,
    pub toast: ToastModel,
    pub update: UpdateModel,
    pub downloads: DownloadsModel,
    /// Есть только на вкладке «Статистика».
    pub stats: Option<StatsModel>,
    pub locale: Option<Locale>,
    /// Обложка следующего трека: грузим заранее.
    pub next_cover: i32,
}
