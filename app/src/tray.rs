//! Значок в системном трее Linux (StatusNotifierItem + DBusMenu через zbus).

use crate::{
    bind,
    controller::Action,
    i18n::{Catalog, Locale},
};
use kamerton_core::{Command, PlayerState, SessionHandle};
use std::{
    collections::HashMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU32, Ordering},
    },
};
use tokio::task::AbortHandle;
use zbus::{
    Connection, interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedValue, Value},
};

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const ICON_PNG: &[u8] = include_bytes!("../ui/art/icon.png");

type MenuItem = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

struct Shared {
    state: RwLock<PlayerState>,
    locale: RwLock<Locale>,
    revision: AtomicU32,
    pixmap: Vec<(i32, i32, Vec<u8>)>,
}

fn decode_icon_pixmap() -> Vec<(i32, i32, Vec<u8>)> {
    let Ok(img) = image::load_from_memory(ICON_PNG) else {
        return Vec::new();
    };
    let rgba = img.resize_exact(64, 64, image::imageops::FilterType::Triangle).to_rgba8();
    let mut argb = Vec::with_capacity(64 * 64 * 4);
    for p in rgba.pixels() {
        argb.extend_from_slice(&[p[3], p[0], p[1], p[2]]);
    }
    vec![(64, 64, argb)]
}

struct TrayItem {
    shared: Arc<Shared>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl TrayItem {
    async fn activate(&self, _x: i32, _y: i32) {
        bind::toggle_window();
    }

    async fn secondary_activate(&self, _x: i32, _y: i32) {
        bind::dispatch(Action::Toggle);
    }

    async fn context_menu(&self, _x: i32, _y: i32) {
        bind::toggle_window();
    }

    async fn scroll(&self, _delta: i32, _orientation: &str) {}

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
        "kamerton"
    }

    #[zbus(property)]
    async fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        self.shared.pixmap.clone()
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
    async fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        let state = self.shared.state.read().unwrap_or_else(|e| e.into_inner());
        let subtitle = state
            .current
            .as_ref()
            .map(|i| format!("{} — {}", i.track.title, i.track.artist_line()))
            .unwrap_or_default();
        ("kamerton".into(), Vec::new(), "Kamerton".into(), subtitle)
    }

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct TrayMenu {
    session: SessionHandle,
    shared: Arc<Shared>,
}

fn prop_str(s: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(s.to_owned())).expect("string value")
}

fn prop_bool(b: bool) -> OwnedValue {
    OwnedValue::try_from(Value::from(b)).expect("bool value")
}

fn menu_node(id: i32, label: &str, enabled: bool) -> OwnedValue {
    let mut props = HashMap::new();
    props.insert("label".into(), prop_str(label));
    props.insert("enabled".into(), prop_bool(enabled));
    props.insert("visible".into(), prop_bool(true));
    let item: MenuItem = (id, props, Vec::new());
    OwnedValue::try_from(Value::from(item)).expect("menu item")
}

fn menu_separator(id: i32) -> OwnedValue {
    let mut props = HashMap::new();
    props.insert("type".into(), prop_str("separator"));
    props.insert("visible".into(), prop_bool(true));
    let item: MenuItem = (id, props, Vec::new());
    OwnedValue::try_from(Value::from(item)).expect("separator")
}

#[interface(name = "com.canonical.dbusmenu")]
impl TrayMenu {
    async fn get_layout(&self, parent_id: i32, _recursion_depth: i32, _property_names: Vec<String>) -> (u32, MenuItem) {
        let rev = self.shared.revision.load(Ordering::Relaxed);
        if parent_id != 0 {
            return (rev, (parent_id, HashMap::new(), Vec::new()));
        }
        let state = self.shared.state.read().unwrap_or_else(|e| e.into_inner()).clone();
        let locale = *self.shared.locale.read().unwrap_or_else(|e| e.into_inner());
        let cat = Catalog::new(locale);
        let has_track = state.current.is_some();

        let mut children = Vec::new();
        if let Some(item) = &state.current {
            let label = format!("{} — {}", item.track.title, item.track.artist_line());
            children.push(menu_node(1, &label, false));
            children.push(menu_separator(10));
        }
        let toggle_label = if state.playing { cat.get("action-pause") } else { cat.get("action-play") };
        children.push(menu_node(2, &toggle_label, has_track));
        children.push(menu_node(3, &cat.get("player-previous"), has_track));
        children.push(menu_node(4, &cat.get("player-next"), has_track));
        children.push(menu_node(5, &cat.get("action-like"), has_track));
        children.push(menu_separator(6));
        children.push(menu_node(7, &cat.get("tray-open"), true));
        children.push(menu_node(8, &cat.get("tray-quit"), true));

        let mut root_props = HashMap::new();
        root_props.insert("children-display".into(), prop_str("submenu"));
        (rev, (0, root_props, children))
    }

    async fn get_group_properties(&self, _ids: Vec<i32>, _property_names: Vec<String>) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        Vec::new()
    }

    async fn get_property(&self, _id: i32, _name: &str) -> OwnedValue {
        prop_str("")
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
            7 => bind::show_window(),
            8 => bind::quit_app(),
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
        false
    }

    async fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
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

/// Запустить значок в трее. `on_ready(true)` зовётся, если в системе есть хост трея.
pub fn spawn(
    runtime: &tokio::runtime::Handle,
    session: SessionHandle,
    initial_locale: Locale,
    on_ready: impl FnOnce(bool) + Send + 'static,
) -> (AbortHandle, Arc<RwLock<Locale>>) {
    let locale_shared = Arc::new(RwLock::new(initial_locale));
    let locale_for_task = locale_shared.clone();
    let handle = runtime
        .spawn(async move {
            let ok = run(session, locale_for_task, on_ready).await;
            if let Err(error) = ok {
                tracing::warn!("трей недоступен: {error}");
            }
        })
        .abort_handle();
    (handle, locale_shared)
}

async fn run(
    session: SessionHandle,
    locale_holder: Arc<RwLock<Locale>>,
    on_ready: impl FnOnce(bool) + Send + 'static,
) -> zbus::Result<()> {
    let mut rx = session.state();
    let initial = rx.borrow_and_update().clone();
    let shared = Arc::new(Shared {
        state: RwLock::new(initial.clone()),
        locale: RwLock::new(*locale_holder.read().unwrap_or_else(|e| e.into_inner())),
        revision: AtomicU32::new(1),
        pixmap: decode_icon_pixmap(),
    });

    let conn = Connection::session().await?;
    conn.object_server().at(ITEM_PATH, TrayItem { shared: shared.clone() }).await?;
    conn.object_server().at(MENU_PATH, TrayMenu { session, shared: shared.clone() }).await?;

    let unique = conn.unique_name().map(|n| n.as_str().to_owned()).unwrap_or_default();
    let proxy = zbus::Proxy::new(&conn, "org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher", "org.kde.StatusNotifierWatcher").await;
    let registered = match proxy {
        Ok(p) => {
            let host: bool = p.get_property("IsStatusNotifierHostRegistered").await.unwrap_or(false);
            if host {
                p.call::<_, _, ()>("RegisterStatusNotifierItem", &(unique.as_str(),)).await.is_ok()
            } else {
                false
            }
        }
        Err(_) => false,
    };
    on_ready(registered);
    if !registered {
        return Ok(());
    }

    let item_ref = conn.object_server().interface::<_, TrayItem>(ITEM_PATH).await?;
    let menu_ref = conn.object_server().interface::<_, TrayMenu>(MENU_PATH).await?;
    let mut prev = initial;

    while rx.changed().await.is_ok() {
        let next = rx.borrow_and_update().clone();
        if next.closed {
            break;
        }
        let cur_locale = *locale_holder.read().unwrap_or_else(|e| e.into_inner());
        let locale_changed = {
            let mut l = shared.locale.write().unwrap_or_else(|e| e.into_inner());
            if *l != cur_locale {
                *l = cur_locale;
                true
            } else {
                false
            }
        };
        *shared.state.write().unwrap_or_else(|e| e.into_inner()) = next.clone();

        if locale_changed
            || prev.playing != next.playing
            || prev.current.as_ref().map(|i| i.uid) != next.current.as_ref().map(|i| i.uid)
        {
            let rev = shared.revision.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = TrayItem::new_tool_tip(item_ref.signal_emitter()).await;
            let _ = TrayMenu::layout_updated(menu_ref.signal_emitter(), rev, 0).await;
        }
        prev = next;
    }
    Ok(())
}
