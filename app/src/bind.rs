//! Переносит модель в свойства Slint и обратные вызовы — в действия контроллера.

use crate::{
    controller::{Action, CloseAction, Controller, LinkTo, Msg, Place, Sink, model::*},
    covers,
    i18n::{Catalog, Locale},
    ui::{self, AppWindow, ErrorKind, Screen},
    video::{self, Moving, Shown},
};
use kamerton_core::{arrange::SortKey, effects::Group};
use slint::{ComponentHandle, Model as _, ModelRc, SharedString, VecModel};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// Как часто двигать полосу, пока музыка играет.
const TICK: Duration = Duration::from_millis(200);
/// Сколько строк боковой панели может смениться за раз, чтобы это выглядело движением.
const SIDE_STEP: usize = 2;
/// Чуть дольше, чем складывается строка в `SidebarRow`.
const SIDE_LEAVE: Duration = Duration::from_millis(230);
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
    side_pins: Rc<VecModel<ui::PlaylistItem>>,
    side_lists: Rc<VecModel<ui::PlaylistItem>>,
    timer_period: Option<Duration>,
    fresh: bool,
    last_progress: f32,
    last_position: String,
    last_line: i32,
    last_lyrics_ms: i32,
}

pub struct App {
    pub ui: AppWindow,
    pub controller: RefCell<Controller>,
    view: RefCell<View>,
    timer: slint::Timer,
    window_visible: RefCell<bool>,
    /// На телефоне: приложение на экране.
    foreground: Cell<bool>,
    /// Идущая картинка и её номер.
    show: RefCell<Option<(u64, video::Show)>>,
    /// Строки текущего текста с пословными таймингами для переноса слов.
    lyrics_lines: Rc<RefCell<Vec<kamerton_core::LyricLine>>>,
    effects: Rc<RefCell<crate::effects::Engine>>,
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
            covers::restore_images();
            let _ = app.ui.show();
            let _ = slint::invoke_from_event_loop(enforce_min_window_size);
            app.refresh();
        }
    });
}

/// Спрятать окно в трей и освободить память обложек и последнего кадра видео.
pub fn hide_window() {
    let _ = slint::invoke_from_event_loop(|| {
        if let Some(app) = current() {
            *app.window_visible.borrow_mut() = false;
            app.show.take();
            let video = app.ui.global::<ui::Video>();
            video.set_on(false);
            video.set_frame(slint::Image::default());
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
                app.show.take();
                let video = app.ui.global::<ui::Video>();
                video.set_on(false);
                video.set_frame(slint::Image::default());
                let _ = app.ui.hide();
                covers::drop_images();
                app.sync_tray();
            } else {
                *app.window_visible.borrow_mut() = true;
                covers::restore_images();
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
            let mut view = app.view.borrow_mut();
            app.apply_position(&mut view, &position);
            app.schedule(&mut view, moving);
        }
    }
}

fn paint_film(seq: u64, whole: bool, shown: Shown) {
    let Some(app) = current() else { return };
    if app.show.borrow().as_ref().is_none_or(|s| s.0 != seq) {
        return;
    }
    let global = app.ui.global::<ui::Video>();
    match shown {
        Shown::Frame(frame) => {
            global.set_whole(whole);
            // Кадр непрозрачный, поэтому умножать цвет на прозрачность не нужно.
            global.set_frame(slint::Image::from_rgba8_premultiplied(frame));
            global.set_on(true);
        }
        Shown::Nothing => global.set_on(false),
        Shown::Failed => {
            global.set_on(false);
            global.set_frame(slint::Image::default());
            deliver(Msg::FilmFailed(seq));
        }
    }
}

/// Приложение ушло с экрана телефона или вернулось.
#[cfg(target_os = "android")]
pub fn set_foreground(on: bool) {
    if let Some(app) = current() {
        app.foreground.set(on);
        if on {
            covers::restore_images();
        } else {
            app.show.take();
            let video = app.ui.global::<ui::Video>();
            video.set_on(false);
            video.set_frame(slint::Image::default());
            covers::drop_images();
        }
        app.sync_film(&app.view.borrow());
    }
}

/// Обложка доехала: перекрашиваем акцент, только если это обложка играющего трека.
pub fn cover_loaded(id: i32) {
    if let Some(app) = current()
        && app.view.borrow().applied.player.cover == id
    {
        app.accent();
    }
}

pub fn install(ui: AppWindow, controller: Controller) -> Rc<App> {
    let rows = Rc::new(VecModel::default());
    ui.global::<ui::Page>().set_rows(ModelRc::from(rows.clone()));
    let (side_pins, side_lists) = (Rc::new(VecModel::default()), Rc::new(VecModel::default()));
    ui.global::<ui::Sidebar>().set_pins(ModelRc::from(side_pins.clone()));
    ui.global::<ui::Sidebar>().set_playlists(ModelRc::from(side_lists.clone()));
    let effects = Rc::new(RefCell::new(crate::effects::Engine::new(controller.matcher.clone())));
    let app = Rc::new(App {
        effects: effects.clone(),
        ui,
        controller: RefCell::new(controller),
        view: RefCell::new(View {
            applied: Model::default(),
            rows,
            side_pins,
            side_lists,
            timer_period: None,
            fresh: true,
            last_progress: -1.0,
            last_position: String::new(),
            last_line: i32::MIN,
            last_lyrics_ms: i32::MIN,
        }),
        timer: slint::Timer::default(),
        window_visible: RefCell::new(true),
        foreground: Cell::new(true),
        show: RefCell::new(None),
        lyrics_lines: Rc::new(RefCell::new(Vec::new())),
    });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    callbacks(&app.ui, app.lyrics_lines.clone());
    crate::effects::install(&app.ui, effects, app.lyrics_lines.clone());
    app.refresh();
    app
}

pub fn uninstall() {
    if let Some(app) = APP.with(|slot| slot.borrow_mut().take()) {
        app.timer.stop();
        app.show.take();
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
            controller.set_scale(self.ui.window().scale_factor());
            (controller.model(), controller.position(), controller.moving())
        };
        let mut view = self.view.borrow_mut();
        self.apply(&mut view, model);
        self.apply_position(&mut view, &position);
        self.schedule(&mut view, moving);
        self.sync_film(&view);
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
                let mut view = app.view.borrow_mut();
                app.apply_position(&mut view, &position);
                app.schedule(&mut view, moving);
                app.sync_film(&view);
            }),
        }
    }

    /// Показывать картинку, только пока её видно.
    fn sync_film(&self, view: &View) {
        let seen = *self.window_visible.borrow() && self.foreground.get() && !self.ui.window().is_minimized();
        let film = view.applied.film.as_ref().filter(|_| seen);
        let mut show = self.show.borrow_mut();
        if film.map(|f| f.seq) == show.as_ref().map(|s| s.0) {
            return;
        }
        *show = None;
        let global = self.ui.global::<ui::Video>();
        let Some(film) = film else {
            global.set_on(false);
            global.set_frame(slint::Image::default());
            return;
        };
        let (seq, track) = (film.seq, film.track.clone());
        let states = self.controller.borrow().session().state();
        let clock: video::Clock = Box::new(move || {
            let state = states.borrow();
            let same = state.current.as_ref().is_some_and(|i| i.track.id == track) && !state.closed;
            same.then(|| (state.position_now(), state.playing && !state.buffering))
        });
        let whole = matches!(*film.moving, Moving::Clip(_));
        // Окно не успевает рисовать — кадры пропускаем, а не копим.
        let busy = Arc::new(AtomicBool::new(false));
        *show = video::start(film.moving.clone(), clock, move |shown| {
            if matches!(shown, Shown::Frame(_)) && busy.swap(true, Ordering::SeqCst) {
                return false;
            }
            let busy = busy.clone();
            slint::invoke_from_event_loop(move || {
                let frame = matches!(shown, Shown::Frame(_));
                paint_film(seq, whole, shown);
                if frame {
                    busy.store(false, Ordering::SeqCst);
                }
            })
            .is_ok()
        })
        .map(|s| (seq, s));
    }

    fn apply_position(&self, view: &mut View, position: &PositionModel) {
        let player = self.ui.global::<ui::Player>();
        if (view.last_progress - position.progress).abs() >= 1e-5 {
            view.last_progress = position.progress;
            player.set_progress(position.progress);
        }
        if view.last_position != position.position {
            view.last_position.clone_from(&position.position);
            player.set_position_text(position.position.as_str().into());
        }
        if view.last_line != position.line {
            view.last_line = position.line;
            player.set_line(position.line);
        }
        let synced = view.applied.player.lyrics_state == ui::LyricsState::Synced;
        if synced && (view.last_lyrics_ms != position.lyrics_time_ms || view.applied.player.playing) {
            view.last_lyrics_ms = position.lyrics_time_ms;
            player.invoke_sync_lyrics_time(position.lyrics_time_ms);
        }
    }

    /// Боковая панель: одна-две строки появляются и уходят плавно, другой список встаёт сразу.
    fn sync_side(&self, rows: &Rc<VecModel<ui::PlaylistItem>>, next: &[CardSpec]) {
        let live: Vec<i32> = rows.iter().filter(|r| !r.leaving).map(|r| r.key).collect();
        let gone = live.iter().filter(|k| !next.iter().any(|c| c.key == **k)).count();
        let new = next.iter().filter(|c| !live.contains(&c.key)).count();
        if gone > SIDE_STEP || new > SIDE_STEP {
            rows.set_vec(next.iter().map(playlist).collect::<Vec<_>>());
            return;
        }
        self.ui.global::<ui::Nav>().invoke_stir();
        let (_, leaving) = sync_items(rows, next);
        if leaving > 0 {
            let rows = Rc::downgrade(rows);
            slint::Timer::single_shot(SIDE_LEAVE, move || {
                if let Some(rows) = rows.upgrade() {
                    for i in (0..rows.row_count()).rev() {
                        if rows.row_data(i).is_some_and(|r| r.leaving) {
                            rows.remove(i);
                        }
                    }
                }
            });
        }
    }

    fn accent(&self) {
        self.paint(&self.view.borrow().applied);
    }

    /// Акцент берётся из обложки играющего трека.
    fn paint(&self, model: &Model) {
        let colors = model.settings.tint.then(|| covers::colors_of(model.player.cover)).flatten();
        let accent = colors.map_or(covers::DEFAULT_ACCENT, |c| c.accent);
        self.ui.global::<ui::Theme>().set_cover_accent(covers::color(accent));
    }

    fn apply(&self, view: &mut View, mut model: Model) {
        let ui = &self.ui;
        let fresh = std::mem::take(&mut view.fresh);
        let old = std::mem::take(&mut view.applied);
        keep_closing(&old, &mut model);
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
        set!(Page, set_page_blocked, page.page_blocked);
        set!(Page, set_can_download, page.can_download);
        set!(Page, set_kept, page.kept);
        set!(Page, set_unfinished, page.unfinished);
        set!(Page, set_queue_len, page.queue_len);
        set!(Page, set_hide_album, page.hide_album);
        set!(Page, set_round_head, page.round_head);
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
                    Some(before) => {
                        let mut next = row(spec);
                        if before.kind == spec.kind && spec.kind == ui::RowKind::Cards {
                            next.cards = cards(&spec.cards, Some(&before.cards));
                            if next.cards.iter().any(|c| c.fresh) {
                                ui.global::<ui::Nav>().invoke_stir();
                            }
                        }
                        rows.set_row_data(i, next);
                    }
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

        // Раньше полей плеера: уезжает то, что показано сейчас.
        if !fresh && old.swap.0 != model.swap.0 && old.player.has_track && model.player.has_track {
            ui.global::<ui::Swap>().invoke_begin(model.swap.1);
        }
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
        set!(Player, set_can_save, player.can_save);
        set!(Player, set_shuffle, player.shuffle);
        set!(Player, set_repeat, player.repeat);
        set!(Player, set_length_text, player.length);
        set!(Player, set_volume, player.volume);
        set!(Player, set_lyrics_state, player.lyrics_state);
        set!(Player, set_lyrics_source, player.lyrics_source);
        set!(Player, set_lyrics_shift, player.lyrics_shift);
        if fresh || old.player.lyrics_lines != model.player.lyrics_lines {
            let has_words = model.player.lyrics_lines.iter().any(|l| !l.words.is_empty());
            *self.lyrics_lines.borrow_mut() = model.player.lyrics_lines.clone();
            let player = ui.global::<ui::Player>();
            player.set_has_word_lyrics(has_words);
            player.set_lyrics(lyric_lines(&model.player.lyrics_lines));
            player.set_lyrics_stamp(player.get_lyrics_stamp().wrapping_add(1));
        }
        let settings_effects = (model.settings.effects, &model.settings.effect_list);
        let effects_changed = fresh || (old.settings.effects, &old.settings.effect_list) != settings_effects;
        if effects_changed || old.player.lyrics_lines != model.player.lyrics_lines {
            let off: Vec<String> = model.settings.effect_list.iter().filter(|e| !e.enabled).map(|e| e.id.clone()).collect();
            crate::effects::reload(ui, &self.effects, &model.player.lyrics_lines, model.settings.effects, &off);
        }
        if effects_changed {
            let fx = ui.global::<ui::Fx>();
            fx.set_enabled(model.settings.effects);
            fx.set_summary(model.settings.effects_summary.as_str().into());
            fx.set_hint(model.settings.effects_hint.as_str().into());
        }
        let picking = model.screen == Screen::Effects;
        if picking && (effects_changed || old.screen != Screen::Effects) {
            effect_groups(ui, &model.settings.effect_list);
        } else if !picking && (fresh || old.screen == Screen::Effects) {
            ui.global::<ui::Fx>().set_groups(ModelRc::default());
        }

        if fresh || old.sidebar_pins != model.sidebar_pins {
            self.sync_side(&view.side_pins, &model.sidebar_pins);
        }
        if fresh || old.sidebar != model.sidebar {
            self.sync_side(&view.side_lists, &model.sidebar);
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
        set!(Settings, set_autoplay, settings.autoplay);
        set!(Settings, set_words, settings.words);
        set!(Settings, set_has_fades, settings.has_fades);
        set!(Settings, set_no_fades, settings.no_fades);
        set!(Settings, set_smooth, settings.smooth);
        set!(Settings, set_crossfade, settings.crossfade);
        set!(Settings, set_crossfade_text, settings.crossfade_text);
        set!(Settings, set_has_clips, settings.has_clips);
        set!(Settings, set_clips, settings.clips);
        set!(Settings, set_motion, settings.motion);
        if fresh || old.settings.lyrics_providers != model.settings.lyrics_providers {
            settings.set_lyrics_providers(lyrics_providers(&model.settings.lyrics_providers));
        }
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

        // Вне вкладки цифры не обновляем и не стираем.
        if let Some(next) = &model.stats
            && (fresh || old.stats.as_ref() != Some(next))
        {
            apply_stats(ui, next);
        }

        set!(Downloads, set_available, downloads.available);
        set!(Downloads, set_tab, downloads.tab);
        set!(Downloads, set_enabled, downloads.enabled);
        set!(Downloads, set_auto, downloads.auto);
        set!(Downloads, set_count, downloads.count);
        set!(Downloads, set_limit, downloads.limit);
        if fresh || old.downloads.limits != model.downloads.limits {
            ui.global::<ui::Downloads>().set_limits(strings(&model.downloads.limits));
        }
        set!(Downloads, set_paused, downloads.paused);
        set!(Downloads, set_waiting, downloads.waiting);
        set!(Downloads, set_failed, downloads.failed);
        set!(Downloads, set_any, downloads.any);
        set!(Downloads, set_stuck, downloads.stuck);
        set!(Downloads, set_moving, downloads.moving);
        set!(Downloads, set_title, downloads.title);
        set!(Downloads, set_size, downloads.size);
        set!(Downloads, set_used, downloads.used);
        set!(Downloads, set_note, downloads.note);
        set!(Downloads, set_folder, downloads.folder);
        set!(Downloads, set_can_folder, downloads.can_folder);
        set!(Downloads, set_confirm_clear, downloads.confirm_clear);
        set!(Downloads, set_prompt, downloads.prompt);
        set!(Downloads, set_prompt_title, downloads.prompt_title);
        set!(Downloads, set_prompt_text, downloads.prompt_text);
        set!(Downloads, set_prompt_action, downloads.prompt_action);
        set!(Downloads, set_prompt_discard, downloads.prompt_discard);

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
        set!(Menu, set_can_remove, menu.can_remove);
        set!(Menu, set_picking, menu.picking);
        set!(Menu, set_saving, menu.saving);
        set!(Menu, set_loading, menu.loading);
        set!(Menu, set_can_download, menu.can_download);
        set!(Menu, set_load, menu.load);
        set!(Menu, set_kept, menu.kept);
        set!(Menu, set_unfinished, menu.unfinished);
        if fresh || old.menu.playlists != model.menu.playlists {
            ui.global::<ui::Menu>().set_playlists(playlists(&model.menu.playlists));
        }

        set!(SortMenu, set_open, sort_menu.open);
        set!(SortMenu, set_collections, sort_menu.collections);
        set!(SortMenu, set_has_album, sort_menu.has_album);
        set!(SortMenu, set_has_added, sort_menu.has_added);
        set!(SortMenu, set_has_plays, sort_menu.has_plays);
        set!(SortMenu, set_has_author, sort_menu.has_author);
        set!(SortMenu, set_active, sort_menu.active);
        set!(SortMenu, set_reversed, sort_menu.reversed);
        set!(SortMenu, set_anchor_x, sort_menu.x);
        set!(SortMenu, set_anchor_y, sort_menu.y);

        set!(TrackColumns, set_show_artist, track_columns.show_artist);
        set!(TrackColumns, set_show_album, track_columns.show_album);
        set!(TrackColumns, set_show_added, track_columns.show_added);
        set!(TrackColumns, set_show_duration, track_columns.show_duration);
        set!(TrackColumns, set_show_plays, track_columns.show_plays);
        set!(TrackColumns, set_w_title, track_columns.w_title);
        set!(TrackColumns, set_w_artist, track_columns.w_artist);
        set!(TrackColumns, set_w_album, track_columns.w_album);
        set!(TrackColumns, set_w_added, track_columns.w_added);
        set!(TrackColumns, set_w_duration, track_columns.w_duration);
        set!(TrackColumns, set_w_plays, track_columns.w_plays);
        set!(TrackColumns, set_menu_open, track_columns.menu_open);
        set!(TrackColumns, set_anchor_x, track_columns.x);
        set!(TrackColumns, set_anchor_y, track_columns.y);

        if fresh || old.toast != model.toast {
            let toast = ui.global::<ui::Toast>();
            toast.set_open(model.toast.open);
            toast.set_text(model.toast.text.as_str().into());
            toast.set_is_error(model.toast.error.is_some());
            toast.set_error_kind(model.toast.error.unwrap_or(ErrorKind::Other));
            toast.set_fix(model.toast.fix);
            toast.set_can_undo(model.toast.can_undo);
        }

        if fresh || old.update != model.update {
            let u = ui.global::<ui::Update>();
            u.set_title(model.update.title.as_str().into());
            u.set_current_version(model.update.current_version.as_str().into());
            u.set_auto_check(model.update.auto_check);
            u.set_badge(model.update.badge);
            u.set_checking(model.update.checking);
            u.set_downloading(model.update.downloading);
            u.set_progress(model.update.progress);
            u.set_ready_restart(model.update.ready_restart);
            u.set_available_version(model.update.available_version.as_str().into());
            u.set_release_url(model.update.release_url.as_str().into());
            u.set_repo_url(model.update.repo_url.as_str().into());
            u.set_can_install(model.update.can_install);
            u.set_status_text(model.update.status_text.as_str().into());
            u.set_is_error(model.update.is_error);
            u.set_can_skip(model.update.can_skip);
        }

        if fresh || old.next_cover != model.next_cover {
            covers::prefetch(model.next_cover, NEXT_COVER);
        }
        let recolor = fresh || old.player.cover != model.player.cover || old.settings.tint != model.settings.tint;
        // Последним: к этому времени страница уже на месте.
        if !fresh && old.turn.0 != model.turn.0 {
            ui.global::<ui::Nav>().invoke_begin_turn(model.turn.1);
        }
        view.applied = model;
        if recolor {
            self.paint(&view.applied);
        }
    }
}

/// Просьба подождать словами: 42589 секунд никто не переведёт в часы в уме.
pub(crate) fn rate_wait(c: &Catalog, secs: &str) -> String {
    let (key, name, value) = match secs.parse::<u64>() {
        Ok(s) if s >= 3600 => ("error-rate-limited-wait-hours", "hours", s.div_ceil(3600).to_string()),
        Ok(s) if s >= 60 => ("error-rate-limited-wait-minutes", "minutes", s.div_ceil(60).to_string()),
        _ => ("error-rate-limited-wait", "seconds", secs.to_owned()),
    };
    c.fmt(key, &[(name, value.as_str())])
}

fn strings(list: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(list.iter().map(SharedString::from).collect::<VecModel<_>>())
}

fn playlists(list: &[CardSpec]) -> ModelRc<ui::PlaylistItem> {
    ModelRc::new(list.iter().map(playlist).collect::<VecModel<_>>())
}

fn playlist(c: &CardSpec) -> ui::PlaylistItem {
    ui::PlaylistItem {
        key: c.key,
        title: c.title.as_str().into(),
        info: c.info.as_str().into(),
        cover: c.cover,
        round: c.round,
        pinned: c.pinned,
        added: c.added,
        fresh: false,
        leaving: false,
    }
}

/// Карточки строки. Те, которых на этом месте раньше не было, помечены новыми.
fn cards(list: &[CardSpec], before: Option<&[CardSpec]>) -> ModelRc<ui::CardData> {
    ModelRc::new(
        list.iter()
            .enumerate()
            .map(|(i, c)| ui::CardData {
                key: c.key,
                title: c.title.as_str().into(),
                info: c.info.as_str().into(),
                cover: c.cover,
                round: c.round,
                fresh: before.is_some_and(|b| b.get(i).is_none_or(|b| b.key != c.key)),
            })
            .collect::<VecModel<_>>(),
    )
}

/// Закрытое ещё доигрывает уход, поэтому остаётся с прежним содержимым.
fn keep_closing(old: &Model, model: &mut Model) {
    if !model.menu.open {
        model.menu = MenuModel { open: false, ..old.menu.clone() };
    }
    if !model.sort_menu.open {
        model.sort_menu = SortMenuModel { open: false, ..old.sort_menu.clone() };
    }
    if !model.track_columns.menu_open {
        model.track_columns.x = old.track_columns.x;
        model.track_columns.y = old.track_columns.y;
    }
    if !model.toast.open {
        model.toast = ToastModel { open: false, ..old.toast.clone() };
    }
    if !model.downloads.prompt {
        let (next, old) = (&mut model.downloads, &old.downloads);
        next.prompt_title = old.prompt_title.clone();
        next.prompt_text = old.prompt_text.clone();
        next.prompt_action = old.prompt_action.clone();
        next.prompt_discard = old.prompt_discard;
    }
}

/// Привести строки боковой панели к новому списку, не пересоздавая уцелевшие.
/// Ушедшие остаются с пометкой; возвращает, сколько строк появилось и сколько уходит.
fn sync_items(rows: &VecModel<ui::PlaylistItem>, next: &[CardSpec]) -> (usize, usize) {
    let (mut added, mut at) = (0, 0);
    for spec in next {
        // Пропускаем уходящих и помечаем тех, кого в новом списке уже нет.
        while let Some(mut item) = rows.row_data(at) {
            if !item.leaving {
                if next.iter().any(|c| c.key == item.key) {
                    break;
                }
                item.leaving = true;
                rows.set_row_data(at, item);
            }
            at += 1;
        }
        let mut item = playlist(spec);
        match (at..rows.row_count()).find(|&i| rows.row_data(i).is_some_and(|r| !r.leaving && r.key == spec.key)) {
            Some(from) => {
                item.fresh = rows.row_data(from).is_some_and(|r| r.fresh);
                if from == at {
                    if rows.row_data(at).as_ref() != Some(&item) {
                        rows.set_row_data(at, item);
                    }
                } else {
                    rows.remove(from);
                    rows.insert(at, item);
                }
            }
            None => {
                item.fresh = true;
                rows.insert(at, item);
                added += 1;
            }
        }
        at += 1;
    }
    for i in at..rows.row_count() {
        if let Some(mut item) = rows.row_data(i).filter(|r| !r.leaving) {
            item.leaving = true;
            rows.set_row_data(i, item);
        }
    }
    (added, rows.iter().filter(|r| r.leaving).count())
}

fn blocked(list: &[BlockedRowModel]) -> ModelRc<ui::BlockedItem> {
    ModelRc::new(
        list.iter()
            .map(|b| ui::BlockedItem { id: b.id.as_str().into(), name: b.name.as_str().into(), artist: b.artist })
            .collect::<VecModel<_>>(),
    )
}

fn lyric_lines(list: &[kamerton_core::LyricLine]) -> ModelRc<ui::LyricLineItem> {
    let items: Vec<ui::LyricLineItem> = list
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let at_ms = line.at_ms.map_or(0, |ms| ms.min(i32::MAX as u64) as i32);
            let next_at_ms = list
                .get(i + 1)
                .and_then(|next| next.at_ms)
                .map_or(i32::MAX, |ms| ms.min(i32::MAX as u64) as i32);
            ui::LyricLineItem {
                text: line.text.as_str().into(),
                at_ms,
                next_at_ms,
                has_words: !line.words.is_empty(),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn lyrics_providers(list: &[LyricsProviderRowModel]) -> ModelRc<ui::LyricsProviderRow> {
    ModelRc::new(
        list.iter()
            .map(|p| ui::LyricsProviderRow {
                id: p.id.as_str().into(),
                name: p.name.as_str().into(),
                info: p.info.as_str().into(),
                enabled: p.enabled,
            })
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
        6 => SortKey::Plays,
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
        plays: t.plays.as_str().into(),
        my_plays: t.my_plays,
        length: t.length.as_str().into(),
        cover: t.cover,
        liked: t.liked,
        blocked: t.blocked,
        recommended: t.recommended,
        load: t.load,
        percent: t.percent,
    }
}

fn apply_stats(ui: &AppWindow, model: &StatsModel) {
    let stats = ui.global::<ui::Stats>();
    stats.set_period(model.period);
    stats.set_hours(model.hours);
    stats.set_minutes(model.minutes);
    stats.set_range(model.range.as_str().into());
    stats.set_compare(model.compare.as_str().into());
    stats.set_can_play(model.can_play);
    stats.set_chart_title(model.chart_title.as_str().into());
    stats.set_streak(model.streak.as_str().into());
    stats.set_scale_top(model.scale_top.as_str().into());
    stats.set_scale_half(model.scale_half.as_str().into());
    stats.set_loudest(model.loudest);
    stats.set_loudest_title(model.loudest_title.as_str().into());
    let facts = model.facts.iter().map(|f| ui::StatsFact {
        value: f.value.as_str().into(),
        suffix: f.suffix.as_str().into(),
        label: f.label.as_str().into(),
    });
    stats.set_facts(ModelRc::new(facts.collect::<VecModel<_>>()));
    let bars = model.bars.iter().map(|b| ui::StatsBar {
        share: b.share,
        tick: b.tick.as_str().into(),
        name: b.name.as_str().into(),
        value: b.value.as_str().into(),
    });
    stats.set_bars(ModelRc::new(bars.collect::<VecModel<_>>()));
    stats.set_tracks(ranks(&model.tracks));
    stats.set_artists(ranks(&model.artists));
}

fn ranks(list: &[RankSpec]) -> ModelRc<ui::StatsRank> {
    let ranks = list.iter().map(|r| ui::StatsRank {
        index: r.index,
        title: r.title.as_str().into(),
        info: r.info.as_str().into(),
        count: r.count.as_str().into(),
        unit: r.unit.as_str().into(),
        cover: r.cover,
        share: r.share,
    });
    ModelRc::new(ranks.collect::<VecModel<_>>())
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
        cards: cards(&spec.cards, None),
        tracks: ModelRc::new(spec.tracks.iter().map(track_data).collect::<VecModel<_>>()),
        color: Default::default(),
    }
}

/// Действие уходит через цикл событий, чтобы не войти в контроллер повторно.
fn post(action: Action) {
    let _ = slint::invoke_from_event_loop(move || deliver(Msg::Ui(action)));
}

fn callbacks(ui: &AppWindow, lyrics_lines: Rc<RefCell<Vec<kamerton_core::LyricLine>>>) {
    macro_rules! on {
        ($global:ident . $callback:ident ($($arg:ident),*) => $action:expr) => {
            ui.global::<ui::$global>().$callback(move |$($arg),*| post($action));
        };
    }
    on!(Nav.on_go(screen) => Action::Go(screen));
    on!(Nav.on_back() => Action::Back);
    on!(Nav.on_open_player(open) => Action::OpenPlayer(open));
    #[cfg(target_os = "android")]
    {
        ui.global::<ui::Nav>().on_open_external(|url| crate::android::open_url(&url));
        ui.global::<ui::Nav>().on_haptic(crate::android::haptic);
    }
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
    on!(Page.on_save_track(index, x, y) => Action::SaveTrack { index, x, y });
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
    on!(Stats.on_set_period(index) => Action::StatsPeriod(index));
    on!(Player.on_toggle() => Action::Toggle);
    on!(Player.on_next() => Action::Next);
    on!(Player.on_previous() => Action::Previous);
    on!(Player.on_seek(fraction) => Action::Seek(fraction));
    on!(Player.on_seek_by(seconds) => Action::SeekBy(seconds));
    on!(Player.on_like() => Action::Like);
    on!(Player.on_previous_track() => Action::PreviousTrack);
    on!(Player.on_save(x, y) => Action::SaveCurrent { x, y });
    on!(Player.on_toggle_shuffle() => Action::Shuffle);
    on!(Player.on_cycle_repeat() => Action::Repeat);
    on!(Player.on_set_volume(volume) => Action::Volume(volume));
    on!(Player.on_toggle_mute() => Action::ToggleMute);
    on!(Player.on_line_clicked(line) => Action::LyricLine(line));
    on!(Player.on_shift_lyrics(steps) => Action::ShiftLyrics(steps));
    ui.global::<ui::Player>().on_wrap_lyric_line(move |_stamp, line_idx, width_px, font_size_px, want_rows| {
        let lines = lyrics_lines.borrow();
        let Some(line) = usize::try_from(line_idx).ok().and_then(|i| lines.get(i)) else {
            return ui::LyricWrapped::default();
        };
        let (text, rows) = crate::lyrics::wrap_words(&crate::effects::worded(line), width_px, font_size_px, want_rows);
        let mut units = 0i32..;
        let rows: Vec<ui::LyricWordRow> = rows
            .into_iter()
            .map(|row| {
                let words: Vec<ui::LyricWordItem> = row
                    .into_iter()
                    .zip(units.by_ref())
                    .map(|((word_text, space, at_ms, end_ms), unit)| ui::LyricWordItem {
                        unit,
                        text: word_text.into(),
                        space,
                        at_ms,
                        end_ms,
                    })
                    .collect();
                ui::LyricWordRow { words: ModelRc::new(VecModel::from(words)) }
            })
            .collect();
        ui::LyricWrapped { text: text.into(), rows: ModelRc::new(VecModel::from(rows)) }
    });
    on!(Settings.on_select(id) => Action::Select(id.into()));
    on!(Settings.on_connect(id) => Action::Connect(id.into()));
    on!(Settings.on_logout(id) => Action::Logout(id.into()));
    on!(Settings.on_toggle_tint() => Action::ToggleTint);
    on!(Fx.on_toggle() => Action::ToggleEffects);
    on!(Fx.on_toggle_one(id) => Action::ToggleEffect(id.into()));
    on!(Fx.on_set_group(group, on) => Action::SetEffectGroup(Group::ALL[(group.max(0) as usize).min(Group::ALL.len() - 1)], on));
    on!(Settings.on_toggle_smooth() => Action::ToggleSmooth);
    on!(Settings.on_set_crossfade(seconds) => Action::SetCrossfade(seconds));
    on!(Settings.on_toggle_autoplay() => Action::ToggleAutoplay);
    on!(Settings.on_toggle_words() => Action::ToggleWords);
    on!(Settings.on_toggle_clips() => Action::ToggleClips);
    on!(Settings.on_toggle_motion() => Action::ToggleMotion);
    on!(Settings.on_toggle_lyrics_provider(id) => Action::ToggleLyricsProvider(id.into()));
    on!(Settings.on_move_lyrics_provider(id, delta) => Action::MoveLyricsProvider { id: id.into(), delta });
    on!(Settings.on_toggle_block_featured() => Action::ToggleBlockFeatured);
    on!(Settings.on_unblock(id) => Action::Unblock(id.into()));
    on!(Settings.on_set_language(lang) => Action::SetLanguage(lang));
    on!(Settings.on_set_close_action(action) => Action::SetCloseAction(action));
    on!(Update.on_toggle_auto() => Action::UpdateToggleAuto);
    on!(Update.on_check() => Action::UpdateCheck);
    on!(Update.on_install() => Action::UpdateInstall);
    on!(Update.on_cancel() => Action::UpdateCancel);
    on!(Update.on_restart() => Action::UpdateRestart);
    on!(Update.on_skip() => Action::UpdateSkip);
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
    on!(Downloads.on_toggle() => Action::DownloadsToggle);
    on!(Downloads.on_pause() => Action::DownloadsPause);
    on!(Downloads.on_retry() => Action::DownloadsRetry);
    on!(Downloads.on_clear() => Action::DownloadsClear);
    on!(Downloads.on_toggle_auto() => Action::DownloadsAuto);
    on!(Downloads.on_set_count(n) => Action::DownloadsCount(n));
    on!(Downloads.on_set_limit(n) => Action::DownloadsLimit(n));
    on!(Downloads.on_choose_folder() => Action::DownloadsFolder);
    on!(Downloads.on_reset_folder() => Action::DownloadsFolderReset);
    on!(Downloads.on_answer(yes) => Action::DownloadsAnswer(yes));
    on!(Downloads.on_discard() => Action::DownloadsDiscard);
    on!(Menu.on_download() => Action::MenuDownload);
    on!(Menu.on_undownload() => Action::MenuUndownload);
    on!(Menu.on_retry_download() => Action::MenuRetryDownload);
    on!(Page.on_download() => Action::PageDownload);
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
    on!(Menu.on_remove() => Action::MenuRemove);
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
    on!(Page.on_focus_find() => Action::FocusFind);
    on!(Page.on_find(query) => Action::Find(query.into()));
    on!(Page.on_sort(key) => Action::Sort(sort_key(key)));
    on!(SortMenu.on_open_at(x, y) => Action::SortMenuOpen { x, y });
    on!(SortMenu.on_pick(key) => Action::Sort(sort_key(key)));
    on!(SortMenu.on_close() => Action::SortMenuClose);
    on!(TrackColumns.on_open_menu(x, y) => Action::ColumnsMenuOpen { x, y });
    on!(TrackColumns.on_close_menu() => Action::ColumnsMenuClose);
    on!(TrackColumns.on_toggle(col) => Action::ColumnToggle(col));
    on!(TrackColumns.on_reset() => Action::ColumnsReset);
    on!(TrackColumns.on_save_widths(w0, w1, w2, w3, w4, w5) => Action::ColumnsSaveWidths([w0, w1, w2, w3, w4, w5]));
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
    s.set_nav_stats(g("nav-stats"));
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
    s.set_list_sort_plays(g("list-sort-plays"));
    s.set_list_sort_recent(g("list-sort-recent"));
    s.set_list_sort_author(g("list-sort-author"));
    s.set_list_col_artist(g("list-col-artist"));
    s.set_list_columns(g("list-columns"));
    s.set_list_columns_reset(g("list-columns-reset"));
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
    s.set_action_remove_from_playlist(g("action-remove-from-playlist"));
    s.set_menu_already_added(g("menu-already-added"));
    s.set_action_to_album(g("action-to-album"));
    s.set_action_to_artist(g("action-to-artist"));
    s.set_menu_loading_playlists(g("menu-loading-playlists"));
    s.set_menu_find_playlist(g("menu-find-playlist"));
    s.set_menu_no_playlists(g("menu-no-playlists"));

    s.set_player_no_lyrics(g("player-no-lyrics"));
    s.set_player_collapse_lyrics(g("player-collapse-lyrics"));
    s.set_player_expand_lyrics(g("player-expand-lyrics"));
    s.set_player_lyrics_earlier(g("player-lyrics-earlier"));
    s.set_player_lyrics_later(g("player-lyrics-later"));
    s.set_player_lyrics_reset(g("player-lyrics-reset"));
    s.set_player_collapse(g("player-collapse"));
    s.set_player_expand(g("player-expand"));
    s.set_player_save(g("player-save"));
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
    s.set_player_mute(g("tray-mute"));
    s.set_player_unmute(g("tray-unmute"));

    s.set_devices_this_phone(g("devices-this-phone"));
    s.set_devices_this_pc(g("devices-this-pc"));
    s.set_devices_playing_here(g("devices-playing-here"));

    s.set_settings_source(g("settings-source"));
    s.set_settings_source_note(g("settings-source-note"));
    s.set_settings_player(g("settings-player"));
    s.set_settings_smooth_title(g("settings-smooth-title"));
    s.set_settings_smooth_info(g("settings-smooth-info"));
    s.set_settings_crossfade_title(g("settings-crossfade-title"));
    s.set_settings_crossfade_info(g("settings-crossfade-info"));
    s.set_settings_fades_title(g("settings-fades-title"));
    s.set_settings_fades_info(g("settings-fades-info"));
    s.set_settings_tint_title(g("settings-tint-title"));
    s.set_settings_tint_info(g("settings-tint-info"));
    s.set_settings_effects_title(g("settings-effects-title"));
    s.set_effects_master(g("effects-master"));
    s.set_effects_group_feelings(g("effects-group-feelings"));
    s.set_effects_group_nature(g("effects-group-nature"));
    s.set_effects_group_life(g("effects-group-life"));
    s.set_effects_group_own(g("effects-group-own"));
    s.set_effects_group_on(g("effects-group-on"));
    s.set_effects_group_off(g("effects-group-off"));
    s.set_settings_words_title(g("settings-words-title"));
    s.set_settings_words_info(g("settings-words-info"));
    s.set_settings_clips_title(g("settings-clips-title"));
    s.set_settings_clips_info(g("settings-clips-info"));
    s.set_settings_motion_title(g("settings-motion-title"));
    s.set_settings_motion_info(g("settings-motion-info"));
    s.set_settings_lyrics_providers(g("settings-lyrics-providers"));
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

    s.set_library_tab_downloads(g("library-tab-downloads"));
    s.set_action_download(g("action-download"));
    s.set_action_undownload(g("action-undownload"));
    s.set_action_finish_download(g("action-finish-download"));
    s.set_downloads_discard(g("downloads-discard"));
    s.set_action_cancel_download(g("action-cancel-download"));
    s.set_action_retry_download(g("action-retry-download"));
    s.set_action_cancel(g("action-cancel"));
    s.set_downloads_open(g("downloads-open"));
    s.set_downloads_pause(g("downloads-pause"));
    s.set_downloads_resume(g("downloads-resume"));
    s.set_downloads_retry(g("downloads-retry"));
    s.set_downloads_clear(g("downloads-clear"));
    s.set_downloads_clear_confirm(g("downloads-clear-confirm"));
    s.set_downloads_state_queued(g("downloads-state-queued"));
    s.set_downloads_state_done(g("downloads-state-done"));
    s.set_downloads_state_failed(g("downloads-state-failed"));
    s.set_settings_downloads(g("settings-downloads"));
    s.set_settings_downloads_title(g("settings-downloads-title"));
    s.set_settings_downloads_info(g("settings-downloads-info"));
    s.set_settings_downloads_auto_title(g("settings-downloads-auto-title"));
    s.set_settings_downloads_auto_info(g("settings-downloads-auto-info"));
    s.set_settings_downloads_count(g("settings-downloads-count"));
    s.set_settings_downloads_limit(g("settings-downloads-limit"));
    s.set_settings_downloads_folder(g("settings-downloads-folder"));
    s.set_settings_downloads_folder_default(g("settings-downloads-folder-default"));
    s.set_settings_downloads_choose(g("settings-downloads-choose"));
    s.set_settings_downloads_reset(g("settings-downloads-reset"));
    s.set_settings_downloads_used(g("settings-downloads-used"));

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
    s.on_fmt_rate_wait(move |_, secs| rate_wait(&c, secs.as_str()).into());

    s.set_generation(s.get_generation() + 1);

    s.set_stats_week(g("stats-week"));
    s.set_stats_month(g("stats-month"));
    s.set_stats_quarter(g("stats-quarter"));
    s.set_stats_hours(g("stats-hours"));
    s.set_stats_minutes(g("stats-minutes"));
    s.set_stats_play(g("stats-play"));
    s.set_stats_tracks(g("stats-tracks"));
    s.set_stats_artists(g("stats-artists"));
    s.set_stats_note(g("stats-note"));
    s.set_stats_empty_title(g("stats-empty-title"));
    s.set_stats_empty_hint(g("stats-empty-hint"));
    s.set_stats_home(g("stats-home"));

    s.set_settings_updates(g("settings-updates"));
    s.set_settings_updates_auto_title(g("settings-updates-auto-title"));
    s.set_settings_updates_auto_info(g("settings-updates-auto-info"));
    s.set_settings_updates_check(g("settings-updates-check"));
    s.set_settings_updates_install(g("settings-updates-install"));
    s.set_settings_updates_open_github(g("settings-updates-open-github"));
    s.set_settings_updates_notes(g("settings-updates-notes"));
    s.set_settings_updates_skip(g("settings-updates-skip"));
    s.set_settings_updates_cancel(g("settings-updates-cancel"));
    s.set_settings_updates_restart(g("settings-updates-restart"));
    s.set_settings_updates_about_title(g("settings-updates-about-title"));
    s.set_settings_updates_about_info(g("settings-updates-about-info"));
    s.set_settings_updates_open_repo(g("settings-updates-open-repo"));
}

/// Плитки выбора эффектов. Уже показанные обновляются на месте, чтобы не пересоздаваться под пальцем.
fn effect_groups(ui: &AppWindow, effects: &[EffectRowModel]) {
    let fx = ui.global::<ui::Fx>();
    let side = (48.0 * ui.window().scale_factor()).ceil() as u32;
    let groups: Vec<(i32, Vec<ui::FxRow>)> = Group::ALL
        .iter()
        .enumerate()
        .map(|(i, group)| {
            let rows = effects.iter().filter(|e| e.group == *group).map(|e| ui::FxRow {
                id: e.id.as_str().into(),
                name: e.name.as_str().into(),
                words: e.words.as_str().into(),
                enabled: e.enabled,
                icon: crate::effects::icon(e.motion, &e.colors, side, !e.enabled),
            });
            (i as i32, rows.collect::<Vec<_>>())
        })
        .filter(|(_, rows)| !rows.is_empty())
        .collect();
    let all_off = |rows: &[ui::FxRow]| rows.iter().all(|r| !r.enabled);
    let shown = fx.get_groups();
    let same = shown.row_count() == groups.len()
        && shown.iter().zip(&groups).all(|(old, (group, rows))| old.group == *group && old.items.row_count() == rows.len());
    if same {
        for (i, (group, rows)) in groups.into_iter().enumerate() {
            let Some(old) = shown.row_data(i) else { continue };
            let off = all_off(&rows);
            for (at, row) in rows.into_iter().enumerate() {
                old.items.set_row_data(at, row);
            }
            if old.all_off != off {
                shown.set_row_data(i, ui::FxGroup { group, all_off: off, items: old.items });
            }
        }
        return;
    }
    let groups: Vec<ui::FxGroup> = groups
        .into_iter()
        .map(|(group, rows)| ui::FxGroup { group, all_off: all_off(&rows), items: ModelRc::new(VecModel::from(rows)) })
        .collect();
    fx.set_groups(ModelRc::new(VecModel::from(groups)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn specs(keys: &[i32]) -> Vec<CardSpec> {
        keys.iter().map(|&key| CardSpec { key, ..CardSpec::default() }).collect()
    }

    /// Ключи по порядку: `+` — новая строка, `-` — уходящая.
    fn state(rows: &VecModel<ui::PlaylistItem>) -> String {
        let one = |r: ui::PlaylistItem| {
            format!(
                "{}{}",
                if r.leaving {
                    "-"
                } else if r.fresh {
                    "+"
                } else {
                    ""
                },
                r.key
            )
        };
        rows.iter().map(one).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn side_rows_grow_leave_and_return() {
        let rows = VecModel::from(specs(&[1, 2, 3]).iter().map(playlist).collect::<Vec<_>>());
        assert_eq!(sync_items(&rows, &specs(&[1, 2, 3])), (0, 0));
        assert_eq!(sync_items(&rows, &specs(&[1, 4, 2, 3])), (1, 0));
        assert_eq!(state(&rows), "1 +4 2 3");
        assert_eq!(sync_items(&rows, &specs(&[1, 4, 3])), (0, 1));
        assert_eq!(state(&rows), "1 +4 -2 3");
        // Закрепили снова, пока строка складывалась: новая встаёт рядом с уходящей.
        assert_eq!(sync_items(&rows, &specs(&[1, 4, 2, 3])), (1, 1));
        assert_eq!(state(&rows).replace("-2 ", ""), "1 +4 +2 3");
        // Порядок поменялся, ничего не появилось.
        assert_eq!(sync_items(&rows, &specs(&[3, 1, 4, 2])).0, 0);
        assert_eq!(state(&rows).replace("-2 ", "").replace(" -2", ""), "3 1 +4 +2");
        assert_eq!(sync_items(&rows, &specs(&[])).0, 0);
        assert!(rows.iter().all(|r| r.leaving));
    }

    #[test]
    fn closing_popups_keep_their_text() {
        let old = Model {
            menu: MenuModel { open: true, title: "Песня".into(), ..MenuModel::default() },
            toast: ToastModel { open: true, text: "Готово".into(), ..ToastModel::default() },
            ..Model::default()
        };
        let mut next = Model::default();
        keep_closing(&old, &mut next);
        assert!(!next.menu.open && !next.toast.open);
        assert_eq!((next.menu.title.as_str(), next.toast.text.as_str()), ("Песня", "Готово"));
    }
}
