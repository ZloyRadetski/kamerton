//! То, что интерфейс должен показать. Только данные, без Slint-объектов.

use crate::i18n::Locale;
use crate::ui::{ErrorFix, ErrorKind, LoginFieldKind, LyricsState, PageStatus, RowKind, Screen};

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
    pub length: String,
    pub cover: i32,
    pub liked: bool,
    pub blocked: bool,
    /// Подобран рекомендациями (автопродолжение или радио).
    pub recommended: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardSpec {
    pub key: i32,
    pub title: String,
    pub info: String,
    pub cover: i32,
    pub round: bool,
    pub pinned: bool,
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
    pub autoplay: bool,
    pub page_blocked: bool,
    pub queue_len: i32,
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
    pub shuffle: bool,
    pub repeat: i32,
    pub length: String,
    pub volume: f32,
    pub lyrics: Vec<String>,
    pub lyrics_state: LyricsState,
    pub lyrics_source: String,
}

/// Меняется само по ходу игры.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PositionModel {
    pub progress: f32,
    pub position: String,
    pub line: i32,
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
pub struct SettingsModel {
    pub services: Vec<ServiceRowModel>,
    pub unconnected: Vec<ServiceRowModel>,
    pub accounts: Vec<ServiceRowModel>,
    pub tint: bool,
    pub words: bool,
    pub netease: bool,
    pub has_lyrics: bool,
    pub language: i32,
    pub close_action: i32,
    pub has_tray: bool,
    pub block_featured: bool,
    pub blocked_items: Vec<BlockedRowModel>,
    pub confirm_logout: String,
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
    pub loading: bool,
    pub playlists: Vec<CardSpec>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SortMenuModel {
    pub open: bool,
    pub collections: bool,
    pub has_album: bool,
    pub has_added: bool,
    pub has_author: bool,
    pub active: i32,
    pub reversed: bool,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToastModel {
    pub text: String,
    pub error: Option<ErrorKind>,
    pub fix: ErrorFix,
    pub can_undo: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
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
    pub close_prompt: bool,
    pub toast: ToastModel,
    pub locale: Option<Locale>,
    /// Обложка следующего трека: грузим заранее.
    pub next_cover: i32,
}
