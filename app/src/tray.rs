//! Значок в системном трее Linux (StatusNotifierItem + полный DBusMenu через zbus).

use crate::{
    bind,
    controller::Action,
    i18n::{Catalog, Locale},
};
use kamerton_core::{Command, Repeat, SessionHandle};
use std::{
    collections::HashMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU32, Ordering},
    },
};
use tokio::{sync::watch, task::AbortHandle};
use zbus::{
    Connection, MatchRule, MessageStream, interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedValue, Value},
};

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const ICON_PNG: &[u8] = include_bytes!("../ui/art/icon.png");
const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

/// Ближайший трек в очереди для подменю трея.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayUpcoming {
    pub uid: u64,
    pub title: String,
    pub artist: String,
    pub recommended: bool,
}

/// Полный снимок состояния для трея. При любом изменении меню и тултип пересобираются.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraySnapshot {
    pub locale: Locale,
    pub window_visible: bool,
    pub playing: bool,
    pub track_title: String,
    pub track_artist: String,
    pub recommended: bool,
    pub liked: bool,
    pub can_like: bool,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub autoplay: bool,
    pub can_radio: bool,
    pub volume_pct: u8,
    pub upcoming: Vec<TrayUpcoming>,
}

impl TraySnapshot {
    pub fn empty(locale: Locale) -> Self {
        Self {
            locale,
            window_visible: true,
            playing: false,
            track_title: String::new(),
            track_artist: String::new(),
            recommended: false,
            liked: false,
            can_like: false,
            shuffle: false,
            repeat: Repeat::Off,
            autoplay: true,
            can_radio: false,
            volume_pct: 70,
            upcoming: Vec::new(),
        }
    }

    fn has_track(&self) -> bool {
        !self.track_title.is_empty()
    }
}

type MenuItem = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);
type Pixmap = (i32, i32, Vec<u8>);

#[derive(Debug, Clone)]
struct MenuNode {
    id: i32,
    props: HashMap<String, OwnedValue>,
    children: Vec<MenuNode>,
}

impl MenuNode {
    fn to_dbus(&self, depth: i32, filter: &[String]) -> MenuItem {
        let props = filter_props(&self.props, filter);
        let children = if depth == 0 {
            Vec::new()
        } else {
            let next_depth = if depth < 0 { -1 } else { depth - 1 };
            self.children
                .iter()
                .map(|c| OwnedValue::try_from(Value::from(c.to_dbus(next_depth, filter))).expect("menu node"))
                .collect()
        };
        (self.id, props, children)
    }

    fn find(&self, id: i32) -> Option<&MenuNode> {
        if self.id == id {
            return Some(self);
        }
        for child in &self.children {
            if let Some(found) = child.find(id) {
                return Some(found);
            }
        }
        None
    }

    fn collect_all<'a>(&'a self, out: &mut Vec<&'a MenuNode>) {
        out.push(self);
        for child in &self.children {
            child.collect_all(out);
        }
    }
}

fn filter_props(props: &HashMap<String, OwnedValue>, filter: &[String]) -> HashMap<String, OwnedValue> {
    if filter.is_empty() {
        return props.clone();
    }
    props.iter().filter(|(k, _)| filter.iter().any(|f| f == *k)).map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn prop_str(s: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(s.to_owned())).expect("string value")
}

fn prop_bool(b: bool) -> OwnedValue {
    OwnedValue::try_from(Value::from(b)).expect("bool value")
}

fn prop_i32(v: i32) -> OwnedValue {
    OwnedValue::try_from(Value::from(v)).expect("i32 value")
}

fn action_node(id: i32, label: &str, enabled: bool, icon: Option<&str>) -> MenuNode {
    let mut props = HashMap::new();
    props.insert("label".into(), prop_str(label));
    props.insert("enabled".into(), prop_bool(enabled));
    props.insert("visible".into(), prop_bool(true));
    if let Some(icon) = icon {
        props.insert("icon-name".into(), prop_str(icon));
    }
    MenuNode { id, props, children: Vec::new() }
}

fn toggle_node(id: i32, label: &str, enabled: bool, kind: &str, checked: bool) -> MenuNode {
    let mut props = HashMap::new();
    props.insert("label".into(), prop_str(label));
    props.insert("enabled".into(), prop_bool(enabled));
    props.insert("visible".into(), prop_bool(true));
    props.insert("toggle-type".into(), prop_str(kind));
    props.insert("toggle-state".into(), prop_i32(i32::from(checked)));
    MenuNode { id, props, children: Vec::new() }
}

fn separator_node(id: i32) -> MenuNode {
    let mut props = HashMap::new();
    props.insert("type".into(), prop_str("separator"));
    props.insert("visible".into(), prop_bool(true));
    MenuNode { id, props, children: Vec::new() }
}

fn submenu_node(id: i32, label: &str, icon: Option<&str>, children: Vec<MenuNode>) -> MenuNode {
    let mut props = HashMap::new();
    props.insert("label".into(), prop_str(label));
    props.insert("enabled".into(), prop_bool(true));
    props.insert("visible".into(), prop_bool(true));
    props.insert("children-display".into(), prop_str("submenu"));
    if let Some(icon) = icon {
        props.insert("icon-name".into(), prop_str(icon));
    }
    MenuNode { id, props, children }
}

fn shorten(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

/// Построить полное дерево меню трея по текущему снимку.
fn build_menu(s: &TraySnapshot) -> MenuNode {
    let cat = Catalog::new(s.locale);
    let has_track = s.has_track();
    let mut children = Vec::new();

    // 1. Заголовок: текущий трек и статус.
    if has_track {
        let prefix = if s.playing { "▶" } else { "⏸" };
        let spark = if s.recommended { " ✦" } else { "" };
        let line = if s.track_artist.is_empty() {
            format!("{prefix}{spark} {}", s.track_title)
        } else {
            format!("{prefix}{spark} {} — {}", s.track_title, s.track_artist)
        };
        children.push(action_node(1, &shorten(&line, 56), false, None));
        children.push(separator_node(10));
    }

    // 2. Основные кнопки управления треком.
    let (toggle_label, toggle_icon) = if s.playing {
        (cat.get("action-pause"), "media-playback-pause")
    } else {
        (cat.get("action-play"), "media-playback-start")
    };
    children.push(action_node(2, &toggle_label, has_track, Some(toggle_icon)));
    children.push(action_node(3, &cat.get("player-previous"), has_track, Some("media-skip-backward")));
    children.push(action_node(4, &cat.get("player-next"), has_track, Some("media-skip-forward")));
    if has_track && s.can_like {
        let like_label = if s.liked { cat.get("tray-liked") } else { cat.get("action-like") };
        children.push(toggle_node(5, &like_label, true, "checkmark", s.liked));
    }

    children.push(separator_node(11));

    // 3. Подменю «Дальше в очереди» (до 5 ближайших треков с переходом по клику).
    if !s.upcoming.is_empty() {
        let items: Vec<MenuNode> = s
            .upcoming
            .iter()
            .take(5)
            .enumerate()
            .map(|(i, u)| {
                let prefix = if u.recommended { "✦ " } else { "" };
                let text = if u.artist.is_empty() {
                    format!("{prefix}{}", u.title)
                } else {
                    format!("{prefix}{} — {}", u.title, u.artist)
                };
                action_node(200 + i as i32, &shorten(&text, 52), true, None)
            })
            .collect();
        children.push(submenu_node(20, &cat.get("tray-next-up"), Some("view-list-symbolic"), items));
    }

    // 4. Подменю «Воспроизведение»: перемешивание, повтор, автопродолжение, звук.
    let mut playback_items = vec![
        toggle_node(31, &cat.get("player-shuffle"), true, "checkmark", s.shuffle),
        submenu_node(
            32,
            &cat.get("tray-repeat"),
            Some("media-playlist-repeat"),
            vec![
                toggle_node(320, &cat.get("player-repeat-off"), true, "radio", s.repeat == Repeat::Off),
                toggle_node(321, &cat.get("player-repeat-all"), true, "radio", s.repeat == Repeat::All),
                toggle_node(322, &cat.get("player-repeat-one"), true, "radio", s.repeat == Repeat::One),
            ],
        ),
    ];
    if s.can_radio {
        playback_items.push(toggle_node(33, &cat.get("queue-autoplay"), true, "checkmark", s.autoplay));
    }
    playback_items.push(separator_node(34));
    let (mute_label, mute_icon) = if s.volume_pct == 0 {
        (cat.get("tray-unmute"), "audio-volume-high")
    } else {
        (cat.get("tray-mute"), "audio-volume-muted")
    };
    playback_items.push(action_node(35, &mute_label, true, Some(mute_icon)));
    let vol_title = format!("{} ({}%)", cat.get("tray-volume"), s.volume_pct);
    playback_items.push(submenu_node(
        36,
        &vol_title,
        Some(if s.volume_pct == 0 { "audio-volume-muted" } else { "audio-volume-medium" }),
        vec![
            toggle_node(361, "25%", true, "radio", (20..=35).contains(&s.volume_pct)),
            toggle_node(362, "50%", true, "radio", (36..=62).contains(&s.volume_pct)),
            toggle_node(363, "75%", true, "radio", (63..=87).contains(&s.volume_pct)),
            toggle_node(364, "100%", true, "radio", s.volume_pct >= 88),
        ],
    ));
    children.push(submenu_node(30, &cat.get("tray-playback"), Some("preferences-desktop-multimedia"), playback_items));

    children.push(separator_node(12));

    // 5. Окно и выход.
    let (win_label, win_icon) = if s.window_visible {
        (cat.get("tray-minimize"), "window-minimize")
    } else {
        (cat.get("tray-open"), "view-restore")
    };
    children.push(action_node(40, &win_label, true, Some(win_icon)));
    children.push(action_node(41, &cat.get("tray-quit"), true, Some("application-exit")));

    let mut root_props = HashMap::new();
    root_props.insert("children-display".into(), prop_str("submenu"));
    MenuNode { id: 0, props: root_props, children }
}

/// Декодировать иконку в несколько стандартных размеров (16, 22, 32, 48).
/// При `playing == true` добавляется заметный зелёный индикатор воспроизведения в правом нижнем углу.
fn decode_icon_pixmaps(playing: bool) -> Vec<Pixmap> {
    let Ok(img) = image::load_from_memory(ICON_PNG) else {
        return Vec::new();
    };
    [16u32, 22, 32, 48]
        .into_iter()
        .map(|size| {
            let mut rgba = img.resize_exact(size, size, image::imageops::FilterType::Lanczos3).to_rgba8();
            if playing {
                draw_playing_dot(&mut rgba);
            }
            let mut argb = Vec::with_capacity((size * size * 4) as usize);
            for p in rgba.pixels() {
                argb.extend_from_slice(&[p[3], p[0], p[1], p[2]]);
            }
            (size as i32, size as i32, argb)
        })
        .collect()
}

fn draw_playing_dot(img: &mut image::RgbaImage) {
    let s = img.width() as f32;
    let r = (s * 0.19).max(2.5);
    let halo = r + (s * 0.06).max(1.0);
    let cx = s - halo - 0.5;
    let cy = s - halo - 0.5;
    for y in 0..img.height() {
        for x in 0..img.width() {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let d = (dx * dx + dy * dy).sqrt();
            if d <= r {
                img.put_pixel(x, y, image::Rgba([0x22, 0xc5, 0x5e, 0xff]));
            } else if d <= halo {
                img.put_pixel(x, y, image::Rgba([0x11, 0x11, 0x11, 0xff]));
            }
        }
    }
}

struct Shared {
    snapshot: RwLock<TraySnapshot>,
    menu: RwLock<MenuNode>,
    revision: AtomicU32,
    shown_revision: AtomicU32,
    last_nonzero_vol: AtomicU32,
    pixmap_idle: Vec<Pixmap>,
    pixmap_playing: Vec<Pixmap>,
}

impl Shared {
    fn new(initial: TraySnapshot) -> Self {
        let menu = build_menu(&initial);
        let vol = u32::from(initial.volume_pct.max(50));
        Self {
            snapshot: RwLock::new(initial),
            menu: RwLock::new(menu),
            revision: AtomicU32::new(1),
            shown_revision: AtomicU32::new(0),
            last_nonzero_vol: AtomicU32::new(vol),
            pixmap_idle: decode_icon_pixmaps(false),
            pixmap_playing: decode_icon_pixmaps(true),
        }
    }

    fn update(&self, next: TraySnapshot) -> (u32, bool) {
        if next.volume_pct > 0 {
            self.last_nonzero_vol.store(u32::from(next.volume_pct), Ordering::Relaxed);
        }
        let icon_changed = {
            let mut snap = self.snapshot.write().unwrap_or_else(|e| e.into_inner());
            let changed = snap.playing != next.playing;
            *snap = next.clone();
            changed
        };
        let built = build_menu(&next);
        *self.menu.write().unwrap_or_else(|e| e.into_inner()) = built;
        let rev = self.revision.fetch_add(1, Ordering::Relaxed) + 1;
        (rev, icon_changed)
    }
}

struct TrayItem {
    session: SessionHandle,
    shared: Arc<Shared>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl TrayItem {
    async fn activate(&self, _x: i32, _y: i32) {
        bind::toggle_window();
    }

    async fn secondary_activate(&self, _x: i32, _y: i32) {
        self.session.send(Command::Toggle);
    }

    async fn context_menu(&self, _x: i32, _y: i32) {
        // Правый клик отдаётся хосту трея под DBusMenu (`Menu`), окно здесь не дёргаем.
    }

    async fn scroll(&self, delta: i32, _orientation: &str) {
        if delta == 0 {
            return;
        }
        let cur = self.shared.snapshot.read().unwrap_or_else(|e| e.into_inner()).volume_pct as i32;
        let step = if delta > 0 { 5 } else { -5 };
        let next = (cur + step).clamp(0, 100) as f32 / 100.0;
        bind::dispatch(Action::Volume(next));
    }

    #[zbus(property)]
    async fn category(&self) -> &'static str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    async fn id(&self) -> &'static str {
        "kamerton"
    }

    #[zbus(property)]
    async fn title(&self) -> &'static str {
        "Kamerton"
    }

    #[zbus(property)]
    async fn status(&self) -> &'static str {
        "Active"
    }

    #[zbus(property)]
    async fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    async fn icon_name(&self) -> &'static str {
        // Пусто — хост берёт наш чёткий мультиразмерный icon_pixmap (с индикатором игры).
        ""
    }

    #[zbus(property)]
    async fn icon_pixmap(&self) -> Vec<Pixmap> {
        let playing = self.shared.snapshot.read().unwrap_or_else(|e| e.into_inner()).playing;
        if playing { self.shared.pixmap_playing.clone() } else { self.shared.pixmap_idle.clone() }
    }

    #[zbus(property)]
    async fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    #[zbus(property)]
    async fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        let snap = self.shared.snapshot.read().unwrap_or_else(|e| e.into_inner()).clone();
        let cat = Catalog::new(snap.locale);
        let status = if snap.playing { cat.get("tray-playing") } else { cat.get("tray-paused") };
        let header = if snap.has_track() { format!("Kamerton · {status}") } else { "Kamerton".into() };
        let mut lines = Vec::new();
        if snap.has_track() {
            let spark = if snap.recommended { "✦ " } else { "" };
            if snap.track_artist.is_empty() {
                lines.push(format!("{spark}{}", snap.track_title));
            } else {
                lines.push(format!("{spark}{} — {}", snap.track_title, snap.track_artist));
            }
            if snap.recommended {
                lines.push(cat.get("track-recommended"));
            }
        }
        lines.push(format!("{}: {}%", cat.get("tray-volume"), snap.volume_pct));
        (String::new(), Vec::new(), header, lines.join("\n"))
    }

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_status(emitter: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
}

struct TrayMenu {
    session: SessionHandle,
    shared: Arc<Shared>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl TrayMenu {
    async fn get_layout(&self, parent_id: i32, recursion_depth: i32, property_names: Vec<String>) -> (u32, MenuItem) {
        let rev = self.shared.revision.load(Ordering::Relaxed);
        let menu = self.shared.menu.read().unwrap_or_else(|e| e.into_inner());
        match menu.find(parent_id) {
            Some(node) => (rev, node.to_dbus(recursion_depth, &property_names)),
            None => (rev, (parent_id, HashMap::new(), Vec::new())),
        }
    }

    async fn get_group_properties(&self, ids: Vec<i32>, property_names: Vec<String>) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let menu = self.shared.menu.read().unwrap_or_else(|e| e.into_inner());
        if ids.is_empty() {
            let mut all = Vec::new();
            menu.collect_all(&mut all);
            return all.into_iter().map(|n| (n.id, filter_props(&n.props, &property_names))).collect();
        }
        ids.into_iter()
            .filter_map(|id| menu.find(id).map(|n| (id, filter_props(&n.props, &property_names))))
            .collect()
    }

    async fn get_property(&self, id: i32, name: String) -> OwnedValue {
        let menu = self.shared.menu.read().unwrap_or_else(|e| e.into_inner());
        menu.find(id).and_then(|n| n.props.get(&name)).cloned().unwrap_or_else(|| prop_str(""))
    }

    async fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        if event_id != "clicked" {
            return;
        }
        match id {
            2 => self.session.send(Command::Toggle),
            3 => self.session.send(Command::Previous),
            4 => self.session.send(Command::Next),
            5 => bind::dispatch(Action::Like),
            31 => bind::dispatch(Action::Shuffle),
            320 => self.session.send(Command::SetRepeat(Repeat::Off)),
            321 => self.session.send(Command::SetRepeat(Repeat::All)),
            322 => self.session.send(Command::SetRepeat(Repeat::One)),
            33 => bind::dispatch(Action::ToggleAutoplay),
            35 => {
                let vol = self.shared.snapshot.read().unwrap_or_else(|e| e.into_inner()).volume_pct;
                let next = if vol == 0 {
                    self.shared.last_nonzero_vol.load(Ordering::Relaxed).clamp(10, 100) as f32 / 100.0
                } else {
                    0.0
                };
                bind::dispatch(Action::Volume(next));
            }
            361 => bind::dispatch(Action::Volume(0.25)),
            362 => bind::dispatch(Action::Volume(0.50)),
            363 => bind::dispatch(Action::Volume(0.75)),
            364 => bind::dispatch(Action::Volume(1.0)),
            40 => bind::toggle_window(),
            41 => bind::quit_app(),
            200..=204 => {
                let idx = (id - 200) as usize;
                let uid = self.shared.snapshot.read().unwrap_or_else(|e| e.into_inner()).upcoming.get(idx).map(|u| u.uid);
                if let Some(uid) = uid {
                    self.session.send(Command::JumpTo(uid));
                }
            }
            _ => {}
        }
    }

    async fn event_group(&self, events: Vec<(i32, String, Value<'_>, u32)>) -> Vec<i32> {
        for (id, ev, data, ts) in events {
            self.event(id, &ev, data, ts).await;
        }
        Vec::new()
    }

    async fn about_to_show(&self, _id: i32) -> bool {
        let rev = self.shared.revision.load(Ordering::Relaxed);
        let prev = self.shared.shown_revision.swap(rev, Ordering::Relaxed);
        rev != prev
    }

    async fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        let rev = self.shared.revision.load(Ordering::Relaxed);
        let prev = self.shared.shown_revision.swap(rev, Ordering::Relaxed);
        let updates = if rev != prev { ids } else { Vec::new() };
        (updates, Vec::new())
    }

    #[zbus(property)]
    async fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    async fn text_direction(&self) -> &'static str {
        "ltr"
    }

    #[zbus(property)]
    async fn status(&self) -> &'static str {
        "normal"
    }

    #[zbus(property)]
    async fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(signal)]
    async fn layout_updated(emitter: &SignalEmitter<'_>, revision: u32, parent: i32) -> zbus::Result<()>;
}

async fn register_item(conn: &Connection) -> bool {
    let unique = conn.unique_name().map(|n| n.as_str().to_owned()).unwrap_or_default();
    let Ok(proxy) = zbus::Proxy::new(conn, WATCHER_NAME, WATCHER_PATH, WATCHER_NAME).await else {
        return false;
    };
    let host: bool = proxy.get_property("IsStatusNotifierHostRegistered").await.unwrap_or(false);
    if !host {
        return false;
    }
    proxy.call::<_, _, ()>("RegisterStatusNotifierItem", &(unique.as_str(),)).await.is_ok()
}

/// Запустить значок в трее. Возвращает задачу и канал для отправки обновлений снимка.
pub fn spawn(
    runtime: &tokio::runtime::Handle,
    session: SessionHandle,
    initial: TraySnapshot,
    on_ready: impl Fn(bool) + Send + Sync + 'static,
) -> (AbortHandle, watch::Sender<TraySnapshot>) {
    let (tx, rx) = watch::channel(initial);
    let handle = runtime
        .spawn(async move {
            if let Err(error) = run(session, rx, on_ready).await {
                tracing::warn!("трей недоступен: {error}");
            }
        })
        .abort_handle();
    (handle, tx)
}

async fn run(
    session: SessionHandle,
    mut snap_rx: watch::Receiver<TraySnapshot>,
    on_ready: impl Fn(bool) + Send + Sync + 'static,
) -> zbus::Result<()> {
    let initial = snap_rx.borrow_and_update().clone();
    let shared = Arc::new(Shared::new(initial));

    let conn = Connection::session().await?;
    conn.object_server().at(ITEM_PATH, TrayItem { session: session.clone(), shared: shared.clone() }).await?;
    conn.object_server().at(MENU_PATH, TrayMenu { session: session.clone(), shared: shared.clone() }).await?;

    let registered = register_item(&conn).await;
    on_ready(registered);

    // Следим за появлением/перезапуском StatusNotifierWatcher, чтобы значок не пропадал при рестарте панели.
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg(0, WATCHER_NAME)?
        .build();
    let mut watcher_stream = MessageStream::for_match_rule(rule, &conn, Some(8)).await.ok();

    let item_ref = conn.object_server().interface::<_, TrayItem>(ITEM_PATH).await?;
    let menu_ref = conn.object_server().interface::<_, TrayMenu>(MENU_PATH).await?;
    let mut state_rx = session.state();

    loop {
        tokio::select! {
            changed = snap_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let next = snap_rx.borrow_and_update().clone();
                let (rev, icon_changed) = shared.update(next);
                let _ = TrayItem::new_tool_tip(item_ref.signal_emitter()).await;
                if icon_changed {
                    let _ = TrayItem::new_icon(item_ref.signal_emitter()).await;
                }
                let _ = TrayMenu::layout_updated(menu_ref.signal_emitter(), rev, 0).await;
            }
            closed = state_rx.changed() => {
                if closed.is_err() || state_rx.borrow_and_update().closed {
                    break;
                }
            }
            msg = async {
                match watcher_stream.as_mut() {
                    Some(stream) => {
                        use zbus::export::futures_core::Stream;
                        std::future::poll_fn(|cx| std::pin::Pin::new(&mut *stream).poll_next(cx)).await
                    }
                    None => std::future::pending().await,
                }
            } => {
                if let Some(Ok(msg)) = msg
                    && let Ok((_name, _old, new_owner)) = msg.body().deserialize::<(String, String, String)>()
                    && !new_owner.is_empty()
                {
                    let ok = register_item(&conn).await;
                    on_ready(ok);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> TraySnapshot {
        TraySnapshot {
            locale: Locale::Ru,
            window_visible: true,
            playing: true,
            track_title: "Песня".into(),
            track_artist: "Артист".into(),
            recommended: true,
            liked: true,
            can_like: true,
            shuffle: true,
            repeat: Repeat::One,
            autoplay: true,
            can_radio: true,
            volume_pct: 75,
            upcoming: vec![
                TrayUpcoming { uid: 10, title: "Дальше 1".into(), artist: "Исп 1".into(), recommended: false },
                TrayUpcoming { uid: 11, title: "Дальше 2".into(), artist: "Исп 2".into(), recommended: true },
            ],
        }
    }

    #[test]
    fn menu_includes_recommended_marker_toggles_upcoming_and_dynamic_window_label() {
        let mut snap = sample_snapshot();
        let tree = build_menu(&snap);

        let header = tree.find(1).expect("header");
        let label = header.props.get("label").and_then(|v| <&str>::try_from(v).ok()).unwrap();
        assert!(label.contains("▶") && label.contains("✦") && label.contains("Песня"));

        let like = tree.find(5).expect("like");
        assert_eq!(like.props.get("toggle-type").and_then(|v| <&str>::try_from(v).ok()), Some("checkmark"));
        assert_eq!(like.props.get("toggle-state").and_then(|v| i32::try_from(v).ok()), Some(1));

        let next_auto = tree.find(201).expect("upcoming[1]");
        let next_label = next_auto.props.get("label").and_then(|v| <&str>::try_from(v).ok()).unwrap();
        assert!(next_label.starts_with("✦ "));

        let win_open = tree.find(40).expect("window toggle");
        assert_eq!(win_open.props.get("label").and_then(|v| <&str>::try_from(v).ok()), Some("Свернуть в трей"));

        // При свёрнутом окне подпись меняется на «Открыть Kamerton».
        snap.window_visible = false;
        let hidden_tree = build_menu(&snap);
        let win_hidden = hidden_tree.find(40).expect("window toggle");
        assert_eq!(win_hidden.props.get("label").and_then(|v| <&str>::try_from(v).ok()), Some("Открыть Kamerton"));
    }

    #[test]
    fn menu_to_dbus_respects_depth_and_property_filter() {
        let tree = build_menu(&sample_snapshot());
        let (id, props, children) = tree.to_dbus(0, &[]);
        assert_eq!(id, 0);
        assert!(props.contains_key("children-display"));
        assert!(children.is_empty(), "depth 0 не должен раскрывать детей");

        let filtered = filter_props(&tree.find(2).unwrap().props, &["label".into()]);
        assert_eq!(filtered.len(), 1);
        assert!(filtered.contains_key("label"));
    }

    #[test]
    fn icon_pixmaps_generate_four_sizes_with_playing_badge() {
        let idle = decode_icon_pixmaps(false);
        let playing = decode_icon_pixmaps(true);
        assert_eq!(idle.len(), 4);
        assert_eq!(playing.len(), 4);
        assert_eq!(idle[0].0, 16);
        assert_eq!(idle[3].0, 48);
        assert_ne!(idle[3].2, playing[3].2, "иконка при воспроизведении должна отличаться индикатором");
    }
}
