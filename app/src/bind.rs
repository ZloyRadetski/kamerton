//! Переносит модель в свойства Slint и обратные вызовы — в действия контроллера.

use crate::{
    controller::{Action, CloseAction, Controller, LinkTo, Msg, Place, Sink, model::*},
    covers,
    i18n::{Catalog, Locale},
    ui::{self, AppWindow, ErrorKind},
};
use kamerton_core::arrange::SortKey;
use slint::{ComponentHandle, Model as _, ModelRc, SharedString, VecModel};
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

/// Как часто двигать полосу, пока музыка играет.
const TICK: Duration = Duration::from_millis(200);
const HIDDEN_TICK: Duration = Duration::from_secs(2);
/// Размер, в котором заранее берём обложку следующего трека.
const NEXT_COVER: u32 = 512;

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
    #[cfg(target_os = "linux")]
    static TRAY_TX: RefCell<Option<tokio::sync::watch::Sender<crate::tray::TraySnapshot>>> = const { RefCell::new(None) };
}

#[cfg(target_os = "linux")]
pub fn attach_tray(tx: tokio::sync::watch::Sender<crate::tray::TraySnapshot>) {
    TRAY_TX.with(|s| *s.borrow_mut() = Some(tx));
    if let Some(app) = current() {
        app.sync_tray();
    }
}

struct View {
    applied: Model,
    rows: Rc<VecModel<ui::Row>>,
    timer_period: Option<Duration>,
    fresh: bool,
}

pub struct App {
    pub ui: AppWindow,
    pub controller: RefCell<Controller>,
    view: RefCell<View>,
    timer: slint::Timer,
    window_visible: RefCell<bool>,
}

/// Ответы с рабочих потоков попадают в контроллер через цикл событий.
pub fn sink() -> Sink {
    Arc::new(|msg| {
        let _ = slint::invoke_from_event_loop(move || deliver(msg));
    })
}

/// Применить минимальный размер к текущему окну (вызывается из event loop).
pub fn enforce_min_window_size() {
    if let Some(app) = current() {
        crate::apply_desktop_min_size(app.ui.window());
    }
}

/// Показать и поднять окно (из трея, MPRIS или второго запуска).
pub fn show_window() {
    let _ = slint::invoke_from_event_loop(|| {
        if let Some(app) = current() {
            *app.window_visible.borrow_mut() = true;
            let _ = app.ui.show();
            let _ = slint::invoke_from_event_loop(enforce_min_window_size);
            app.refresh();
        }
    });
}

/// Спрятать окно в трей и освободить память обложек.
pub fn hide_window() {
    let _ = slint::invoke_from_event_loop(|| {
        if let Some(app) = current() {
            *app.window_visible.borrow_mut() = false;
            let _ = app.ui.hide();
            covers::drop_images();
            app.sync_tray();
        }
    });
}

/// Переключить видимость окна (клик по значку в трее).
pub fn toggle_window() {
    let _ = slint::invoke_from_event_loop(|| {
        if let Some(app) = current() {
            let visible = *app.window_visible.borrow();
            if visible {
                *app.window_visible.borrow_mut() = false;
                let _ = app.ui.hide();
                covers::drop_images();
                app.sync_tray();
            } else {
                *app.window_visible.borrow_mut() = true;
                let _ = app.ui.show();
                let _ = slint::invoke_from_event_loop(enforce_min_window_size);
                app.refresh();
            }
        }
    });
}

/// Сообщить контроллеру, доступен ли системный трей.
pub fn set_tray_available(available: bool) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = current() {
            app.controller.borrow_mut().set_tray_available(available);
            app.refresh();
        }
    });
}

/// Завершить приложение (из трея, MPRIS или диалога закрытия).
pub fn quit_app() {
    let _ = slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    });
}

/// Отправить действие в контроллер из любого потока (MPRIS, трей).
pub fn dispatch(action: Action) {
    let _ = slint::invoke_from_event_loop(move || deliver(Msg::Ui(action)));
}

fn current() -> Option<Rc<App>> {
    APP.with(|app| app.borrow().clone())
}

fn deliver(msg: Msg) {
    if let Some(app) = current() {
        let changed = app.controller.borrow_mut().handle(msg);
        if changed {
            app.refresh();
        } else {
            let (position, moving) = {
                let controller = app.controller.borrow();
                (controller.position(), controller.moving())
            };
            app.apply_position(&position);
            app.schedule(&mut app.view.borrow_mut(), moving);
        }
    }
}

/// Обложка доехала: может смениться акцент.
pub fn cover_loaded() {
    if let Some(app) = current() {
        app.accent();
    }
}

pub fn install(ui: AppWindow, controller: Controller) -> Rc<App> {
    let rows = Rc::new(VecModel::default());
    ui.global::<ui::Page>().set_rows(ModelRc::from(rows.clone()));
    let app = Rc::new(App {
        ui,
        controller: RefCell::new(controller),
        view: RefCell::new(View { applied: Model::default(), rows, timer_period: None, fresh: true }),
        timer: slint::Timer::default(),
        window_visible: RefCell::new(true),
    });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    callbacks(&app.ui);
    app.refresh();
    app
}

pub fn uninstall() {
    if let Some(app) = APP.with(|slot| slot.borrow_mut().take()) {
        app.timer.stop();
    }
}

impl App {
    #[cfg(target_os = "linux")]
    fn sync_tray(&self) {
        let Some(tx) = TRAY_TX.with(|s| s.borrow().clone()) else {
            return;
        };
        let visible = *self.window_visible.borrow();
        let next = self.controller.borrow().tray_snapshot(visible);
        tx.send_if_modified(|cur| {
            if *cur == next {
                false
            } else {
                *cur = next;
                true
            }
        });
    }

    #[cfg(not(target_os = "linux"))]
    fn sync_tray(&self) {}

    pub fn refresh(&self) {
        let (model, position, moving) = {
            let mut controller = self.controller.borrow_mut();
            (controller.model(), controller.position(), controller.moving())
        };
        let mut view = self.view.borrow_mut();
        self.apply(&mut view, model);
        self.apply_position(&position);
        self.schedule(&mut view, moving);
        self.sync_tray();
    }

    fn schedule(&self, view: &mut View, moving: bool) {
        let period = moving.then(|| if self.ui.window().is_minimized() { HIDDEN_TICK } else { TICK });
        if period == view.timer_period {
            return;
        }
        view.timer_period = period;
        match period {
            None => self.timer.stop(),
            Some(period) => self.timer.start(slint::TimerMode::Repeated, period, || {
                let Some(app) = current() else { return };
                let (position, moving) = {
                    let controller = app.controller.borrow();
                    (controller.position(), controller.moving())
                };
                app.apply_position(&position);
                app.schedule(&mut app.view.borrow_mut(), moving);
            }),
        }
    }

    fn apply_position(&self, position: &PositionModel) {
        let player = self.ui.global::<ui::Player>();
        player.set_progress(position.progress);
        player.set_position_text(position.position.as_str().into());
        player.set_line(position.line);
    }

    fn accent(&self) {
        self.paint(&self.view.borrow().applied);
    }

    /// Акцент берётся из обложки играющего трека.
    fn paint(&self, model: &Model) {
        let colors = model.settings.tint.then(|| covers::colors_of(model.player.cover)).flatten();
        let accent = colors.map_or(covers::DEFAULT_ACCENT, |c| c.accent);
        self.ui.global::<ui::Theme>().set_accent(covers::color(accent));
    }

    fn apply(&self, view: &mut View, model: Model) {
        let ui = &self.ui;
        let fresh = std::mem::take(&mut view.fresh);
        let old = std::mem::take(&mut view.applied);
        macro_rules! set {
            ($global:ident, $setter:ident, $($field:ident).+) => {
                if fresh || old.$($field).+ != model.$($field).+ {
                    ui.global::<ui::$global>().$setter(model.$($field).+.clone().into());
                }
            };
        }

        set!(Nav, set_screen, screen);
        set!(Nav, set_section, section);
        set!(Nav, set_opened_card, opened_card);
        set!(Nav, set_wide, wide);
        set!(Nav, set_side_player, side_player);
        set!(Nav, set_columns, columns);
        set!(Nav, set_player_open, player_open);
        set!(Nav, set_lyrics_expanded, lyrics_expanded);
        set!(Nav, set_has_library, has_library);
        set!(Nav, set_can_go_back, can_go_back);
        set!(Nav, set_service_name, service_name);
        set!(Nav, set_context, context);

        set!(Page, set_status, page.status);
        set!(Page, set_can_clear, page.can_clear);
        set!(Page, set_can_radio, page.can_radio);
        set!(Page, set_autoplay, page.autoplay);
        set!(Page, set_page_blocked, page.page_blocked);
        set!(Page, set_queue_len, page.queue_len);
        if fresh || old.page.failure != model.page.failure {
            let page = ui.global::<ui::Page>();
            let failure = model.page.failure.as_ref();
            page.set_error_kind(failure.map_or(ErrorKind::Other, |f| f.kind));
            page.set_error_fix(failure.map_or_else(Default::default, |f| f.fix));
            page.set_error_detail(failure.map_or("", |f| &f.detail).into());
        }

        // Только по номеру: место меняется и от самой прокрутки пальцем или колесом.
        let moved = old.scroll.0 != model.scroll.0;
        if moved {
            // Другая страница: список строится заново, чтобы не унаследовать высоты строк.
            view.rows = Rc::new(model.page.rows.iter().map(row).collect::<Vec<_>>().into());
            let page = ui.global::<ui::Page>();
            page.set_rows(ModelRc::from(view.rows.clone()));
            page.set_scroll_target(model.scroll.1);
            page.set_scroll_request(model.scroll.0);
        } else if old.page.rows != model.page.rows {
            let rows = &view.rows;
            for (i, spec) in model.page.rows.iter().enumerate() {
                match old.page.rows.get(i) {
                    Some(before) if before == spec => {}
                    Some(_) => rows.set_row_data(i, row(spec)),
                    None => rows.push(row(spec)),
                }
            }
            while rows.row_count() > model.page.rows.len() {
                rows.remove(rows.row_count() - 1);
            }
        }

        let search = ui.global::<ui::Search>();
        if old.query.0 != model.query.0 {
            search.set_query(model.query.1.as_str().into());
        }
        set!(Search, set_filter, search_filter);
        set!(Search, set_has_results, has_results);
        set!(Search, set_focus_request, search_focus);
        set!(Page, set_find_focus_request, find_focus);
        if fresh || old.home_chips != model.home_chips {
            ui.global::<ui::Home>().set_chips(chips(&model.home_chips));
        }
        set!(Library, set_tab, library_tab);

        set!(Player, set_has_track, player.has_track);
        set!(Player, set_id, player.id);
        set!(Player, set_title, player.title);
        set!(Player, set_artist, player.artist);
        set!(Player, set_album, player.album);
        if fresh || old.player.artists != model.player.artists {
            ui.global::<ui::Player>().set_artists(artists(&model.player.artists));
        }
        set!(Player, set_cover, player.cover);
        set!(Player, set_source, player.source);
        set!(Player, set_starting, player.starting);
        set!(Player, set_playing, player.playing);
        set!(Player, set_buffering, player.buffering);
        set!(Player, set_recommended, player.recommended);
        set!(Player, set_liked, player.liked);
        set!(Player, set_can_like, player.can_like);
        set!(Player, set_shuffle, player.shuffle);
        set!(Player, set_repeat, player.repeat);
        set!(Player, set_length_text, player.length);
        set!(Player, set_volume, player.volume);
        set!(Player, set_lyrics_state, player.lyrics_state);
        set!(Player, set_lyrics_source, player.lyrics_source);
        if fresh || old.player.lyrics != model.player.lyrics {
            ui.global::<ui::Player>().set_lyrics(strings(&model.player.lyrics));
        }

        if fresh || old.sidebar_pins != model.sidebar_pins {
            ui.global::<ui::Sidebar>().set_pins(playlists(&model.sidebar_pins));
        }
        if fresh || old.sidebar != model.sidebar {
            ui.global::<ui::Sidebar>().set_playlists(playlists(&model.sidebar));
        }

        let settings = ui.global::<ui::Settings>();
        if fresh || old.settings.services != model.settings.services {
            settings.set_services(services(&model.settings.services));
        }
        if fresh || old.settings.unconnected != model.settings.unconnected {
            settings.set_unconnected(services(&model.settings.unconnected));
        }
        if fresh || old.settings.accounts != model.settings.accounts {
            settings.set_accounts(services(&model.settings.accounts));
        }
        set!(Settings, set_tint, settings.tint);
        set!(Settings, set_words, settings.words);
        set!(Settings, set_netease, settings.netease);
        set!(Settings, set_has_lyrics, settings.has_lyrics);
        set!(Settings, set_language, settings.language);
        set!(Settings, set_close_action, settings.close_action);
        set!(Settings, set_has_tray, settings.has_tray);
        set!(Settings, set_block_featured, settings.block_featured);
        if fresh || old.settings.blocked_items != model.settings.blocked_items {
            settings.set_blocked_items(blocked(&model.settings.blocked_items));
        }
        set!(Settings, set_confirm_logout, settings.confirm_logout);
        set!(ClosePrompt, set_open, close_prompt);
        set!(Devices, set_playing, devices_playing);

        if fresh || old.locale != model.locale {
            if let Some(locale) = model.locale {
                apply_strings(ui, locale);
            }
        }

        let login = ui.global::<ui::Login>();
        if old.login.reset != model.login.reset {
            login.set_value(SharedString::new());
        }
        set!(Login, set_busy, login.busy);
        set!(Login, set_service_name, login.service_name);
        set!(Login, set_number, login.number);
        set!(Login, set_total, login.total);
        set!(Login, set_title, login.title);
        set!(Login, set_text, login.text);
        set!(Login, set_link_label, login.link_label);
        set!(Login, set_link_url, login.link_url);
        set!(Login, set_code, login.code);
        set!(Login, set_field_kind, login.field);
        set!(Login, set_field_label, login.field_label);
        set!(Login, set_placeholder, login.placeholder);
        set!(Login, set_note, login.note);
        set!(Login, set_action, login.action);
        set!(Login, set_waits, login.waits);
        set!(Login, set_type_path, login.type_path);
        if fresh || old.login.instructions != model.login.instructions {
            login.set_instructions(strings(&model.login.instructions));
        }
        if fresh || old.login.failure != model.login.failure {
            let failure = model.login.failure.as_ref();
            login.set_failed(failure.is_some());
            login.set_error_kind(failure.map_or(ErrorKind::Other, |f| f.kind));
            login.set_error_detail(failure.map_or("", |f| &f.detail).into());
        }

        set!(Menu, set_open, menu.open);
        set!(Menu, set_is_card, menu.is_card);
        set!(Menu, set_pinned, menu.pinned);
        set!(Menu, set_can_pin_up, menu.can_pin_up);
        set!(Menu, set_can_pin_down, menu.can_pin_down);
        set!(Menu, set_title, menu.title);
        set!(Menu, set_artist, menu.artist);
        set!(Menu, set_cover, menu.cover);
        set!(Menu, set_anchor_x, menu.x);
        set!(Menu, set_anchor_y, menu.y);
        set!(Menu, set_can_playlist, menu.can_playlist);
        set!(Menu, set_can_like, menu.can_like);
        set!(Menu, set_liked, menu.liked);
        set!(Menu, set_can_radio, menu.can_radio);
        set!(Menu, set_can_related, menu.can_related);
        set!(Menu, set_track_blocked, menu.track_blocked);
        set!(Menu, set_artist_blocked, menu.artist_blocked);
        set!(Menu, set_can_artist, menu.can_artist);
        set!(Menu, set_can_album, menu.can_album);
        set!(Menu, set_url, menu.url);
        set!(Menu, set_open_label, menu.open_label);
        set!(Menu, set_picking, menu.picking);
        set!(Menu, set_loading, menu.loading);
        if fresh || old.menu.playlists != model.menu.playlists {
            ui.global::<ui::Menu>().set_playlists(playlists(&model.menu.playlists));
        }

        set!(SortMenu, set_open, sort_menu.open);
        set!(SortMenu, set_collections, sort_menu.collections);
        set!(SortMenu, set_has_album, sort_menu.has_album);
        set!(SortMenu, set_has_added, sort_menu.has_added);
        set!(SortMenu, set_has_author, sort_menu.has_author);
        set!(SortMenu, set_active, sort_menu.active);
        set!(SortMenu, set_reversed, sort_menu.reversed);
        set!(SortMenu, set_anchor_x, sort_menu.x);
        set!(SortMenu, set_anchor_y, sort_menu.y);

        if fresh || old.toast != model.toast {
            let toast = ui.global::<ui::Toast>();
            toast.set_text(model.toast.text.as_str().into());
            toast.set_is_error(model.toast.error.is_some());
            toast.set_error_kind(model.toast.error.unwrap_or(ErrorKind::Other));
            toast.set_fix(model.toast.fix);
            toast.set_can_undo(model.toast.can_undo);
        }

        if fresh || old.next_cover != model.next_cover {
            covers::prefetch(model.next_cover, NEXT_COVER);
        }
        let recolor = fresh || old.player.cover != model.player.cover || old.settings.tint != model.settings.tint;
        view.applied = model;
        if recolor {
            self.paint(&view.applied);
        }
    }
}

fn strings(list: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(list.iter().map(SharedString::from).collect::<VecModel<_>>())
}

fn playlists(list: &[CardSpec]) -> ModelRc<ui::PlaylistItem> {
    ModelRc::new(
        list.iter()
            .map(|c| ui::PlaylistItem { key: c.key, title: c.title.as_str().into(), info: c.info.as_str().into(), cover: c.cover, round: c.round, pinned: c.pinned })
            .collect::<VecModel<_>>(),
    )
}

fn blocked(list: &[BlockedRowModel]) -> ModelRc<ui::BlockedItem> {
    ModelRc::new(
        list.iter()
            .map(|b| ui::BlockedItem { id: b.id.as_str().into(), name: b.name.as_str().into(), artist: b.artist })
            .collect::<VecModel<_>>(),
    )
}

fn chips(list: &[ChipSpec]) -> ModelRc<ui::ChipItem> {
    ModelRc::new(
        list.iter()
            .map(|c| ui::ChipItem { title: c.title.as_str().into(), token: c.token.as_str().into(), active: c.active })
            .collect::<VecModel<_>>(),
    )
}

fn services(list: &[ServiceRowModel]) -> ModelRc<ui::ServiceRow> {
    ModelRc::new(
        list.iter()
            .map(|s| ui::ServiceRow {
                id: s.id.as_str().into(),
                name: s.name.as_str().into(),
                info: s.info.as_str().into(),
                hint: s.hint.as_str().into(),
                active: s.active,
                signed_in: s.signed_in,
            })
            .collect::<VecModel<_>>(),
    )
}

fn artists(list: &[(String, bool)]) -> ModelRc<ui::ArtistLink> {
    ModelRc::new(list.iter().map(|(name, link)| ui::ArtistLink { name: name.as_str().into(), link: *link }).collect::<VecModel<_>>())
}

fn sort_key(key: i32) -> SortKey {
    match key {
        1 => SortKey::Title,
        2 => SortKey::Artist,
        3 => SortKey::Album,
        4 => SortKey::Added,
        5 => SortKey::Duration,
        _ => SortKey::Listed,
    }
}

/// В Slint альбом — это -1, исполнители — с нуля.
fn link(place: Place, to: i32) -> Action {
    Action::Link { place, to: usize::try_from(to).map_or(LinkTo::Album, |n| LinkTo::Artist(Some(n))) }
}

fn track_data(t: &TrackSpec) -> ui::TrackData {
    ui::TrackData {
        id: t.id.as_str().into(),
        index: t.index,
        title: t.title.as_str().into(),
        artist: t.artist.as_str().into(),
        artists: artists(&t.artists),
        album: t.album,
        album_name: t.album_name.as_str().into(),
        added: t.added.as_str().into(),
        length: t.length.as_str().into(),
        cover: t.cover,
        liked: t.liked,
        blocked: t.blocked,
        recommended: t.recommended,
    }
}

fn row(spec: &RowSpec) -> ui::Row {
    ui::Row {
        kind: spec.kind,
        title: spec.title.as_str().into(),
        info: spec.info.as_str().into(),
        cover: spec.cover,
        round: spec.round,
        boxed: spec.boxed,
        flag: spec.flag,
        index: spec.index,
        track: track_data(&spec.track),
        cards: ModelRc::new(
            spec.cards
                .iter()
                .map(|c| ui::CardData {
                    key: c.key,
                    title: c.title.as_str().into(),
                    info: c.info.as_str().into(),
                    cover: c.cover,
                    round: c.round,
                })
                .collect::<VecModel<_>>(),
        ),
        tracks: ModelRc::new(spec.tracks.iter().map(track_data).collect::<VecModel<_>>()),
        color: Default::default(),
    }
}

/// Действие уходит через цикл событий, чтобы не войти в контроллер повторно.
fn post(action: Action) {
    let _ = slint::invoke_from_event_loop(move || deliver(Msg::Ui(action)));
}

fn callbacks(ui: &AppWindow) {
    macro_rules! on {
        ($global:ident . $callback:ident ($($arg:ident),*) => $action:expr) => {
            ui.global::<ui::$global>().$callback(move |$($arg),*| post($action));
        };
    }
    on!(Nav.on_go(screen) => Action::Go(screen));
    on!(Nav.on_back() => Action::Back);
    on!(Nav.on_open_player(open) => Action::OpenPlayer(open));
    on!(Nav.on_toggle_lyrics_size() => Action::ToggleLyricsSize);
    ui.global::<ui::Nav>().on_resized(|width, height| {
        #[cfg(not(target_os = "android"))]
        if (width < crate::DESKTOP_MIN_WIDTH as f32 || height < crate::DESKTOP_MIN_HEIGHT as f32)
            && let Some(app) = current()
        {
            crate::apply_desktop_min_size(app.ui.window());
        }
        post(Action::Resized { width, height });
    });
    on!(Page.on_fix(fix) => Action::Fix(fix));
    // Прокрутка не меняет модель: обновляем позицию напрямую без пересборки списка.
    ui.global::<ui::Page>().on_scrolled(|y| {
        if let Some(app) = current() {
            app.controller.borrow_mut().set_scroll(y);
        }
    });
    on!(Page.on_open_card(key) => Action::OpenCard(key));
    on!(Page.on_play_card(key) => Action::PlayCard(key));
    on!(Page.on_play_track(index) => Action::PlayTrack(index));
    on!(Page.on_like_track(index) => Action::LikeTrack(index));
    on!(Page.on_menu(index, x, y) => Action::Menu { index, x, y });
    on!(Page.on_card_menu(key, x, y) => Action::CardMenu { key, x, y });
    on!(Page.on_play_all(shuffle) => Action::PlayAll { shuffle });
    on!(Page.on_load_more() => Action::LoadMore);
    on!(Page.on_queue_jump(i) => Action::QueueJump(i));
    on!(Page.on_queue_move(from, to) => Action::QueueMove { from, to });
    on!(Page.on_queue_remove(i) => Action::QueueRemove(i));
    on!(Page.on_queue_clear() => Action::QueueClear);
    on!(Page.on_recent(query) => Action::Recent(query.into()));
    on!(Page.on_clear_recent() => Action::ClearRecent);
    on!(Page.on_open_shelf(index) => Action::OpenShelf(index));
    on!(Search.on_edited(query) => Action::Query(query.into()));
    on!(Search.on_accepted() => Action::QueryAccepted);
    on!(Search.on_set_filter(filter) => Action::SearchFilter(filter));
    on!(Library.on_set_tab(tab) => Action::LibraryTab(tab));
    on!(Player.on_toggle() => Action::Toggle);
    on!(Player.on_next() => Action::Next);
    on!(Player.on_previous() => Action::Previous);
    on!(Player.on_seek(fraction) => Action::Seek(fraction));
    on!(Player.on_seek_by(seconds) => Action::SeekBy(seconds));
    on!(Player.on_like() => Action::Like);
    on!(Player.on_toggle_shuffle() => Action::Shuffle);
    on!(Player.on_cycle_repeat() => Action::Repeat);
    on!(Player.on_set_volume(volume) => Action::Volume(volume));
    on!(Player.on_line_clicked(line) => Action::LyricLine(line));
    on!(Settings.on_select(id) => Action::Select(id.into()));
    on!(Settings.on_connect(id) => Action::Connect(id.into()));
    on!(Settings.on_logout(id) => Action::Logout(id.into()));
    on!(Settings.on_toggle_tint() => Action::ToggleTint);
    on!(Settings.on_toggle_words() => Action::ToggleWords);
    on!(Settings.on_toggle_netease() => Action::ToggleNetease);
    on!(Settings.on_toggle_block_featured() => Action::ToggleBlockFeatured);
    on!(Settings.on_unblock(id) => Action::Unblock(id.into()));
    on!(Settings.on_set_language(lang) => Action::SetLanguage(lang));
    on!(Settings.on_set_close_action(action) => Action::SetCloseAction(action));
    ui.global::<ui::ClosePrompt>().on_minimize(|remember| {
        if remember {
            post(Action::SetCloseAction(CloseAction::Tray.to_index()));
        }
        post(Action::ClosePromptOpen(false));
        hide_window();
    });
    ui.global::<ui::ClosePrompt>().on_quit(|remember| {
        if remember {
            post(Action::SetCloseAction(CloseAction::Quit.to_index()));
        }
        post(Action::ClosePromptOpen(false));
        quit_app();
    });
    on!(ClosePrompt.on_cancel() => Action::ClosePromptOpen(false));
    on!(Login.on_back() => Action::LoginBack);
    on!(Menu.on_close() => Action::MenuClose);
    on!(Menu.on_play_next() => Action::PlayNext);
    on!(Menu.on_enqueue() => Action::Enqueue);
    on!(Menu.on_radio() => Action::MenuRadio);
    on!(Menu.on_related() => Action::MenuRelated);
    on!(Menu.on_toggle_like() => Action::MenuLike);
    on!(Menu.on_toggle_block_track() => Action::MenuBlockTrack);
    on!(Menu.on_toggle_block_artist() => Action::MenuBlockArtist);
    on!(Menu.on_choose_playlist() => Action::ChoosePlaylist);
    on!(Menu.on_filter_playlists(query) => Action::FilterPlaylists(query.into()));
    on!(Menu.on_add_to(key) => Action::AddTo(key));
    on!(Menu.on_open_artist() => Action::Link { place: Place::Menu, to: LinkTo::Artist(None) });
    on!(Menu.on_open_album() => Action::Link { place: Place::Menu, to: LinkTo::Album });
    on!(Menu.on_play_card() => Action::MenuPlayCard);
    on!(Menu.on_toggle_pin() => Action::MenuTogglePin);
    on!(Menu.on_move_pin(delta) => Action::MenuMovePin(delta));
    on!(Player.on_link(to) => link(Place::Player, to));
    on!(Page.on_pin() => Action::Pin);
    on!(Page.on_page_radio() => Action::PageRadio);
    on!(Page.on_block_page_artist() => Action::BlockPageArtist);
    on!(Home.on_select_chip(token) => Action::HomeChip(token.into()));
    on!(Page.on_toggle_autoplay() => Action::ToggleAutoplay);
    on!(Page.on_focus_find() => Action::FocusFind);
    on!(Page.on_find(query) => Action::Find(query.into()));
    on!(Page.on_sort(key) => Action::Sort(sort_key(key)));
    on!(SortMenu.on_open_at(x, y) => Action::SortMenuOpen { x, y });
    on!(SortMenu.on_pick(key) => Action::Sort(sort_key(key)));
    on!(SortMenu.on_close() => Action::SortMenuClose);
    on!(Page.on_link(index, to) => link(Place::Row(index), to));
    on!(Page.on_header_artist(to) => link(Place::Header, to));
    on!(Page.on_queue_link(index, to) => link(Place::Queue(index), to));
    on!(Toast.on_act(fix) => Action::ToastAct(fix));
    on!(Toast.on_undo() => Action::ToastUndo);
    let weak = ui.as_weak();
    ui.global::<ui::Login>().on_submit(move || {
        if let Some(ui) = weak.upgrade() {
            post(Action::LoginSubmit(ui.global::<ui::Login>().get_value().into()));
        }
    });
}

fn apply_strings(ui: &AppWindow, locale: Locale) {
    let cat = Arc::new(Catalog::new(locale));
    let s = ui.global::<ui::Strings>();
    let g = |k: &str| SharedString::from(cat.get(k));

    s.set_nav_home(g("nav-home"));
    s.set_nav_search(g("nav-search"));
    s.set_nav_library(g("nav-library"));
    s.set_nav_settings(g("nav-settings"));
    s.set_nav_queue(g("nav-queue"));
    s.set_nav_devices(g("nav-devices"));
    s.set_nav_back(g("nav-back"));
    s.set_nav_pinned(g("nav-pinned"));
    s.set_nav_playlists(g("nav-playlists"));

    s.set_search_placeholder(g("search-placeholder"));
    s.set_search_clear(g("search-clear"));
    s.set_search_filter_all(g("search-filter-all"));
    s.set_search_filter_tracks(g("search-filter-tracks"));
    s.set_search_filter_artists(g("search-filter-artists"));
    s.set_library_tab_playlists(g("library-tab-playlists"));
    s.set_library_tab_albums(g("library-tab-albums"));
    s.set_library_tab_artists(g("library-tab-artists"));
    s.set_library_tab_tracks(g("library-tab-tracks"));
    s.set_library_find_placeholder(g("library-find-placeholder"));

    s.set_list_find_label(g("list-find-label"));
    s.set_list_find_placeholder(g("list-find-placeholder"));
    s.set_list_sort_order(g("list-sort-order"));
    s.set_list_sort_title(g("list-sort-title"));
    s.set_list_sort_artist(g("list-sort-artist"));
    s.set_list_sort_album(g("list-sort-album"));
    s.set_list_sort_added(g("list-sort-added"));
    s.set_list_sort_duration(g("list-sort-duration"));
    s.set_list_sort_recent(g("list-sort-recent"));
    s.set_list_sort_author(g("list-sort-author"));
    s.set_list_loading_more(g("list-loading-more"));

    s.set_action_play(g("action-play"));
    s.set_action_listen(g("action-listen"));
    s.set_action_pause(g("action-pause"));
    s.set_action_shuffle_play(g("action-shuffle-play"));
    s.set_action_pin(g("action-pin"));
    s.set_action_unpin(g("action-unpin"));
    s.set_action_move_up(g("action-move-up"));
    s.set_action_move_down(g("action-move-down"));
    s.set_action_remove_queue(g("action-remove-queue"));
    s.set_action_track_actions(g("action-track-actions"));
    s.set_action_clear(g("action-clear"));
    s.set_action_show_all(g("action-show-all"));
    s.set_action_close(g("action-close"));
    s.set_action_like(g("action-like"));
    s.set_action_unlike(g("action-unlike"));
    s.set_action_play_next(g("action-play-next"));
    s.set_action_enqueue(g("action-enqueue"));
    s.set_action_to_playlist(g("action-to-playlist"));
    s.set_action_to_album(g("action-to-album"));
    s.set_action_to_artist(g("action-to-artist"));
    s.set_menu_loading_playlists(g("menu-loading-playlists"));
    s.set_menu_find_playlist(g("menu-find-playlist"));
    s.set_menu_no_playlists(g("menu-no-playlists"));

    s.set_player_no_lyrics(g("player-no-lyrics"));
    s.set_player_collapse_lyrics(g("player-collapse-lyrics"));
    s.set_player_expand_lyrics(g("player-expand-lyrics"));
    s.set_player_collapse(g("player-collapse"));
    s.set_player_expand(g("player-expand"));
    s.set_player_add_liked(g("player-add-liked"));
    s.set_player_remove_liked(g("player-remove-liked"));
    s.set_player_seek(g("player-seek"));
    s.set_player_shuffle(g("player-shuffle"));
    s.set_player_previous(g("player-previous"));
    s.set_player_next(g("player-next"));
    s.set_player_repeat_off(g("player-repeat-off"));
    s.set_player_repeat_all(g("player-repeat-all"));
    s.set_player_repeat_one(g("player-repeat-one"));
    s.set_player_volume(g("player-volume"));

    s.set_devices_this_phone(g("devices-this-phone"));
    s.set_devices_this_pc(g("devices-this-pc"));
    s.set_devices_playing_here(g("devices-playing-here"));

    s.set_settings_source(g("settings-source"));
    s.set_settings_source_note(g("settings-source-note"));
    s.set_settings_player(g("settings-player"));
    s.set_settings_tint_title(g("settings-tint-title"));
    s.set_settings_tint_info(g("settings-tint-info"));
    s.set_settings_words_title(g("settings-words-title"));
    s.set_settings_words_info(g("settings-words-info"));
    s.set_settings_netease_title(g("settings-netease-title"));
    s.set_settings_netease_info(g("settings-netease-info"));
    s.set_settings_language_title(g("settings-language-title"));
    s.set_settings_language_auto(g("settings-language-auto"));
    s.set_settings_language_ru(g("settings-language-ru"));
    s.set_settings_language_en(g("settings-language-en"));
    s.set_settings_close_title(g("settings-close-title"));
    s.set_settings_close_ask(g("settings-close-ask"));
    s.set_settings_close_tray(g("settings-close-tray"));
    s.set_settings_close_quit(g("settings-close-quit"));
    s.set_settings_accounts(g("settings-accounts"));
    s.set_settings_logout(g("settings-logout"));
    s.set_settings_logout_confirm(g("settings-logout-confirm"));

    s.set_welcome_title(g("welcome-title"));
    s.set_welcome_body(g("welcome-body"));
    s.set_login_code(g("login-code"));
    s.set_login_clipboard_empty(g("login-clipboard-empty"));
    s.set_login_paste(g("login-paste"));
    s.set_login_waiting(g("login-waiting"));
    s.set_login_checking(g("login-checking"));
    s.set_loading(g("loading"));

    s.set_error_auth_title(g("error-auth-title"));
    s.set_error_auth_text(g("error-auth-text"));
    s.set_error_premium_title(g("error-premium-title"));
    s.set_error_premium_text(g("error-premium-text"));
    s.set_error_unavailable_title(g("error-unavailable-title"));
    s.set_error_unavailable_text(g("error-unavailable-text"));
    s.set_error_rate_limited_title(g("error-rate-limited-title"));
    s.set_error_rate_limited_text(g("error-rate-limited-text"));
    s.set_error_offline_title(g("error-offline-title"));
    s.set_error_offline_text(g("error-offline-text"));
    s.set_error_outdated_title(g("error-outdated-title"));
    s.set_error_outdated_text(g("error-outdated-text"));
    s.set_error_service_changed_title(g("error-service-changed-title"));
    s.set_error_service_changed_text(g("error-service-changed-text"));
    s.set_error_unsupported_title(g("error-unsupported-title"));
    s.set_error_unsupported_text(g("error-unsupported-text"));
    s.set_error_invalid_title(g("error-invalid-title"));
    s.set_error_invalid_text(g("error-invalid-text"));
    s.set_error_other_title(g("error-other-title"));
    s.set_error_other_text(g("error-other-text"));
    s.set_fix_retry(g("fix-retry"));
    s.set_fix_login(g("fix-login"));
    s.set_fix_update(g("fix-update"));
    s.set_fix_settings(g("fix-settings"));
    s.set_fix_back(g("fix-back"));

    s.set_close_dialog_title(g("close-dialog-title"));
    s.set_close_dialog_text(g("close-dialog-text"));
    s.set_close_dialog_tray(g("close-dialog-tray"));
    s.set_close_dialog_quit(g("close-dialog-quit"));
    s.set_close_dialog_cancel(g("close-dialog-cancel"));
    s.set_close_dialog_remember(g("close-dialog-remember"));

    s.set_action_radio(g("action-radio"));
    s.set_action_radio_start(g("action-radio-start"));
    s.set_action_related(g("action-related"));
    s.set_action_block_track(g("action-block-track"));
    s.set_action_unblock_track(g("action-unblock-track"));
    s.set_action_block_artist(g("action-block-artist"));
    s.set_action_unblock_artist(g("action-unblock-artist"));
    s.set_action_undo(g("action-undo"));
    s.set_queue_autoplay(g("queue-autoplay"));
    s.set_queue_autoplay_info(g("queue-autoplay-info"));
    s.set_track_recommended(g("track-recommended"));
    s.set_settings_blocklist(g("settings-blocklist"));
    s.set_settings_blocklist_featured_title(g("settings-blocklist-featured-title"));
    s.set_settings_blocklist_featured_info(g("settings-blocklist-featured-info"));
    s.set_settings_blocklist_empty(g("settings-blocklist-empty"));
    s.set_settings_blocklist_unblock(g("settings-blocklist-unblock"));

    let c = cat.clone();
    s.on_fmt_listen_card(move |_, title| c.fmt("action-listen-card", &[("title", title.as_str())]).into());
    let c = cat.clone();
    s.on_fmt_connect(move |_, name| c.fmt("settings-connect", &[("service", name.as_str())]).into());
    let c = cat.clone();
    s.on_fmt_logout(move |_, name| c.fmt("settings-logout-label", &[("service", name.as_str())]).into());
    let c = cat.clone();
    s.on_fmt_open_player(move |_, title| c.fmt("player-open-track", &[("title", title.as_str())]).into());
    let c = cat.clone();
    s.on_fmt_login_step(move |_, service, number, total| {
        let n = number.to_string();
        let t = total.to_string();
        c.fmt("login-step", &[("service", service.as_str()), ("number", &n), ("total", &t)]).into()
    });
    let c = cat.clone();
    s.on_fmt_pasted(move |_, count| {
        let n = count.to_string();
        c.fmt("login-pasted-chars", &[("count", &n)]).into()
    });
    let c = cat.clone();
    s.on_fmt_rate_wait(move |_, secs| c.fmt("error-rate-limited-wait", &[("seconds", secs.as_str())]).into());

    s.set_generation(s.get_generation() + 1);
}
