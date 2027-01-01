//! Запуск демонстрации и снимки экранов без окна.

use super::{Mode, SPOTIFY, Setup, YTMUSIC, backends, content};
use crate::{App, Options, bind, controller::{Action, LinkTo, Msg, Place, SIDE_FROM}, covers, ui};
use kamerton_core::Command;
use slint::{
    ComponentHandle, PhysicalSize, PlatformError,
    platform::{
        Clipboard, EventLoopProxy, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    },
};
use std::{
    collections::VecDeque,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Названия экранов для `--screenshot` и `--screen`.
pub const SCREENS: &[&str] = &[
    "home",
    "search",
    "search-results",
    "search-empty",
    "library",
    "library-albums",
    "library-artists",
    "library-tracks",
    "playlist",
    "playing-card",
    "pinned",
    "pinned-library",
    "album-from-track",
    "hover",
    "hover-button",
    "artist",
    "menu",
    "menu-own",
    "queue",
    "devices",
    "player",
    "lyrics",
    "player-lifted",
    "player-docking",
    "player-text",
    "player-pulled",
    "player-closed",
    "mini-swipe",
    "mini-next",
    "mini-save",
    "settings",
    "stats",
    "stats-week",
    "stats-quarter",
    "stats-empty",
    "start",
    "login-1",
    "login-2",
    "login-3",
    "login-4",
    "login-yt",
    "login-pasted",
    "loading",
    "offline",
    "outdated",
    "long",
    "shelves",
    "long-hover",
    "long-drag",
    "lyrics-hover",
    "settings-hover",
    "lyrics-shift",
    "lyrics-shift-side",
    "volume",
    "volume-wheel",
    "volume-player",
    "downloads",
    "downloads-playlist",
    "downloads-menu",
    "downloads-menu-done",
    "downloads-enable",
    "downloads-list",
    "downloads-remove",
    "downloads-settings",
    "downloads-fades",
    "downloads-offline",
    "clip",
    "motion",
    "settings-video",
    "effects",
    "effects-off",
    "effects-hover",
    "effects-row",
    "effects-back",
];

type Step = Box<dyn FnOnce(&bind::App)>;

fn setup_for(screen: &str) -> Setup {
    Setup {
        mode: match screen {
            "loading" => Mode::Loading,
            "offline" | "downloads-offline" => Mode::Offline,
            "outdated" => Mode::Outdated,
            _ => Mode::Normal,
        },
        signed_out: screen == "start" || screen.starts_with("login"),
        long: screen.starts_with("long"),
        shelves: screen == "shelves",
        downloads: screen.starts_with("downloads").then(|| std::env::temp_dir().join(format!("kamerton-demo-{}", std::process::id()))),
        history: screen.starts_with("stats") && screen != "stats-empty",
    }
}

fn act(action: Action) -> Step {
    Box::new(move |app| {
        app.controller.borrow_mut().handle(Msg::Ui(action));
        app.refresh();
    })
}

/// Действие, которому нужен номер из того, что уже на экране.
fn act_on(pick: impl FnOnce(&crate::controller::model::Model) -> Option<Action> + 'static) -> Step {
    Box::new(move |app| {
        let model = app.controller.borrow_mut().model();
        if let Some(action) = pick(&model) {
            app.controller.borrow_mut().handle(Msg::Ui(action));
            app.refresh();
        }
    })
}

/// Набранное в поле поиска: поле и контроллер узнают об этом вместе.
fn type_query(query: &'static str) -> Step {
    Box::new(move |app| {
        app.ui.global::<ui::Search>().set_query(query.into());
        act(Action::Query(query.into()))(app);
    })
}

fn open_playlist(index: usize) -> Step {
    act_on(move |m| m.sidebar.get(index).map(|c| Action::OpenCard(c.key)))
}

/// Начальное состояние, как на макетах.
fn begin(app: &bind::App, setup: &Setup) {
    let mut controller = app.controller.borrow_mut();
    let recents = ["Ночная смена", "Три волны", "Ток", "Лимонад 95"].map(String::from).to_vec();
    controller.prefs.recents.insert(SPOTIFY.into(), recents.clone());
    controller.prefs.recents.insert(YTMUSIC.into(), recents);
    controller.prefs.last.insert(YTMUSIC.into(), ("Три волны".into(), 96_000));
    if setup.signed_out {
        return;
    }
    // Скачивать умеет только YouTube Music.
    let service = if setup.downloads.is_some() { YTMUSIC } else { SPOTIFY };
    if setup.downloads.is_some() {
        for index in [0, 0, 0, 0, 1, 1, 1, 5, 5, 5, 7, 7, 7, 3, 3, 3, 2, 2, 2] {
            controller.listens.add(&content::track(service, index), crate::controller::listens::today());
        }
    }
    if setup.history {
        let today = crate::controller::listens::today();
        for (track, ago) in content::listening(service) {
            controller.listens.add(&track, today - ago);
        }
    }
    let session = controller.session();
    session.send(Command::Switch(service.into()));
    let tracks = [0, 1, 2, 3, 4, 5, 7].map(|i| content::track(service, i)).to_vec();
    controller.play("Любимое".into(), tracks, 0, None, None);
    session.send(Command::Seek(74_000));
    session.send(Command::SetRepeat(kamerton_core::Repeat::All));
}

/// Как дойти до экрана от начального состояния.
fn steps(screen: &str) -> Vec<Step> {
    use ui::Screen;
    let go = |screen| act(Action::Go(screen));
    let tab = |tab| vec![go(Screen::Library), act(Action::LibraryTab(tab))];
    let connect = |id: &str| act(Action::Connect(id.into()));
    let submit = || act(Action::LoginSubmit("demo".into()));
    match screen {
        "search" => vec![go(Screen::Search)],
        "search-results" => vec![go(Screen::Search), type_query("ночная")],
        "search-empty" => vec![go(Screen::Search), type_query("щщщ")],
        "library" => tab(0),
        "library-albums" => tab(1),
        "library-artists" => tab(2),
        "library-tracks" => tab(3),
        "album-from-track" => vec![act_on(|_| Some(Action::Link { place: Place::Player, to: LinkTo::Album }))],
        "playing-card" => vec![act_on(|m| m.page.rows.iter().find_map(|r| r.cards.first()).map(|c| Action::PlayCard(c.key)))],
        "playlist" => vec![go(Screen::Library), open_playlist(0)],
        "pinned" => vec![go(Screen::Library), open_playlist(2), act(Action::Pin)],
        "pinned-library" => vec![go(Screen::Library), open_playlist(2), act(Action::Pin), go(Screen::Library)],
        // Мышь над строкой и над её кнопкой «…».
        "hover" => vec![go(Screen::Library), open_playlist(0), hover(0.5)],
        "hover-button" => vec![go(Screen::Library), open_playlist(0), hover(0.0)],
        "downloads" => tab(4),
        "downloads-playlist" => vec![go(Screen::Library), open_playlist(0)],
        "downloads-menu" => vec![go(Screen::Library), open_playlist(0), act(Action::Menu { index: 7, x: 700.0, y: 330.0 })],
        "downloads-menu-done" => vec![go(Screen::Library), open_playlist(0), act(Action::Menu { index: 0, x: 700.0, y: 330.0 })],
        "downloads-enable" => vec![go(Screen::Settings), act(Action::DownloadsToggle), act(Action::DownloadsToggle)],
        "downloads-list" => vec![go(Screen::Library), open_playlist(1), act(Action::PageDownload)],
        "downloads-remove" => vec![go(Screen::Library), open_playlist(1), act(Action::PageDownload), act(Action::DownloadsAnswer(true)), act(Action::PageDownload)],
        "downloads-settings" => vec![go(Screen::Settings), act(Action::DownloadsAuto), scroll(900.0)],
        "downloads-fades" => vec![go(Screen::Settings), act(Action::SetCrossfade(5)), scroll(260.0)],
        "downloads-offline" => vec![go(Screen::Home)],
        "artist" => vec![
            go(Screen::Library),
            act(Action::LibraryTab(2)),
            act_on(|m| m.page.rows.iter().find_map(|r| r.cards.first()).map(|c| Action::OpenCard(c.key))),
        ],
        "menu" => vec![go(Screen::Library), open_playlist(0), act(Action::Menu { index: 2, x: 700.0, y: 330.0 })],
        "menu-own" => vec![go(Screen::Library), open_playlist(1), act(Action::Menu { index: 2, x: 700.0, y: 330.0 })],
        "queue" => vec![go(Screen::Queue)],
        "devices" => vec![go(Screen::Devices)],
        "player" => vec![act(Action::OpenPlayer(true))],
        "lyrics" => vec![act(Action::OpenPlayer(true)), act(Action::ToggleLyricsSize)],
        "settings" => vec![go(Screen::Settings)],
        "stats" | "stats-empty" => vec![go(Screen::Stats)],
        "stats-week" => vec![go(Screen::Stats), act(Action::StatsPeriod(0))],
        "stats-quarter" => vec![go(Screen::Stats), act(Action::StatsPeriod(2))],
        "login-1" => vec![connect(SPOTIFY)],
        "login-2" => vec![connect(SPOTIFY), submit()],
        "login-3" => vec![connect(SPOTIFY), submit(), submit()],
        "login-4" => vec![connect(SPOTIFY), submit(), submit(), submit()],
        "login-yt" => vec![connect(YTMUSIC)],
        // Настоящие cookie занимают несколько тысяч символов.
        "login-pasted" => vec![connect(YTMUSIC), act(Action::LoginSubmit("demo".into())), click(0.75, 0.505), paste("м")],
        "long" => {
            let mut steps: Vec<Step> = vec![go(Screen::Library), open_playlist(0)];
            // Прокрутить весь список, чтобы обложки прошли через кэш.
            for i in 1..=40 {
                steps.push(Box::new(move |app: &bind::App| {
                    let page = app.ui.global::<ui::Page>();
                    page.set_scroll_target(i as f32 * 330.0);
                    page.set_scroll_request(1000 + i);
                }));
            }
            steps
        }
        // Полоса прокрутки: мышь над списком и перетаскивание.
        "long-hover" => vec![go(Screen::Library), open_playlist(1), hover(0.5)],
        "long-drag" => vec![go(Screen::Library), open_playlist(1), drag_scrollbar()],
        // Жесты: обложка поднята и отпущена, на полпути в шапку, поднята совсем.
        "player-lifted" => with_drag(act(Action::OpenPlayer(true)), (0.5, 0.5), (0.5, 0.36), true),
        "player-docking" => with_drag(act(Action::OpenPlayer(true)), (0.5, 0.6), (0.5, 0.2), false),
        "player-text" => with_drag(act(Action::OpenPlayer(true)), (0.5, 0.6), (0.5, 0.18), true),
        // Плеер стянут вниз: ещё под пальцем и уже отпущен.
        "player-pulled" => with_drag(act(Action::OpenPlayer(true)), (0.5, 0.3), (0.5, 0.5), false),
        "player-closed" => with_drag(act(Action::OpenPlayer(true)), (0.5, 0.3), (0.5, 0.5), true),
        // Мини-плеер внизу телефона.
        "mini-swipe" => with_drag(go(Screen::Home), (0.5, 0.862), (0.25, 0.862), false),
        "mini-next" => with_drag(go(Screen::Home), (0.5, 0.862), (0.25, 0.862), true),
        "mini-save" => vec![act(Action::SaveCurrent { x: 700.0, y: 700.0 })],
        "lyrics-hover" => vec![act(Action::OpenPlayer(true)), act(Action::ToggleLyricsSize), hover(0.7)],
        "clip" => vec![act(Action::OpenPlayer(true)), film(640, 360, true)],
        "motion" => vec![act(Action::OpenPlayer(true)), film(480, 480, false)],
        "settings-video" => vec![go(Screen::Settings), scroll(500.0)],
        "lyrics-shift" => vec![
            act(Action::OpenPlayer(true)),
            act(Action::ToggleLyricsSize),
            act(Action::ShiftLyrics(3)),
            hover(0.7),
            // Настоящее нажатие на «+»: сдвиг станет на шаг больше.
            Box::new(|app| {
                let size = app.ui.window().size().to_logical(app.ui.window().scale_factor());
                let (x, y) = if size.width >= 720.0 { (60.0, 253.0) } else { (50.0, size.height - 38.0) };
                let (position, button) = (slint::LogicalPosition::new(size.width - x, y), PointerEventButton::Left);
                for event in [
                    WindowEvent::PointerMoved { position },
                    WindowEvent::PointerPressed { position, button },
                    WindowEvent::PointerReleased { position, button },
                ] {
                    app.ui.window().dispatch_event(event);
                }
            }),
        ],
        "lyrics-shift-side" => vec![Box::new(|app| {
            let size = app.ui.window().size().to_logical(app.ui.window().scale_factor());
            let position = slint::LogicalPosition::new(size.width - 200.0, size.height - 120.0);
            app.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        })],
        "volume" => volume(false, 0.0),
        "volume-wheel" => (0..3).flat_map(|_| volume(false, -120.0)).collect(),
        "volume-player" => volume(true, 0.0),
        "settings-hover" => vec![go(Screen::Settings), hover(0.4)],
        "effects" => vec![go(Screen::Settings), go(Screen::Effects)],
        "effects-off" => vec![go(Screen::Effects), act(Action::ToggleEffect("kiss".into())), act(Action::ToggleEffect("rain".into()))],
        // Мышь над плиткой второго ряда природы.
        "effects-hover" => vec![go(Screen::Settings), go(Screen::Effects), hover(0.3)],
        // Настоящие нажатия: строка в настройках, потом «назад» — на то же место.
        "effects-row" => vec![go(Screen::Settings), scroll(400.0)],
        "effects-back" => vec![go(Screen::Settings), scroll(400.0), click(0.42, 0.5), click(0.195, 0.048)],
        _ => Vec::new(),
    }
}

/// Выдуманный кадр: `whole` — клип целиком, иначе анимированная обложка.
fn film(width: u32, height: u32, whole: bool) -> Step {
    Box::new(move |app| {
        let mut frame = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
        for (i, pixel) in frame.make_mut_slice().iter_mut().enumerate() {
            let (x, y) = (i as u32 % width, i as u32 / width);
            let edge = x < 6 || y < 6 || x >= width - 6 || y >= height - 6;
            *pixel = if edge {
                slint::Rgba8Pixel::new(255, 80, 60, 255)
            } else {
                slint::Rgba8Pixel::new((x * 255 / width) as u8, (y * 255 / height) as u8, 160, 255)
            };
        }
        let video = app.ui.global::<ui::Video>();
        video.set_frame(slint::Image::from_rgba8(frame));
        video.set_whole(whole);
        video.set_on(true);
    })
}

/// Потянуть полосу прокрутки основного списка до середины и не отпускать.
fn drag_scrollbar() -> Step {
    Box::new(move |app| {
        let window = app.ui.window();
        let size = window.size().to_logical(window.scale_factor());
        let x = size.width - if size.width >= SIDE_FROM { 417.0 } else { 21.0 };
        let (at, button) = (|y: f32| slint::LogicalPosition::new(x, y), PointerEventButton::Left);
        window.dispatch_event(WindowEvent::PointerMoved { position: at(size.height * 0.3) });
        window.dispatch_event(WindowEvent::PointerPressed { position: at(size.height * 0.3), button });
        window.dispatch_event(WindowEvent::PointerMoved { position: at(size.height * 0.5) });
    })
}

/// Прокрутить колесом то, что под серединой окна.
fn scroll(by: f32) -> Step {
    Box::new(move |app| {
        let window = app.ui.window();
        let size = window.size().to_logical(window.scale_factor());
        let position = slint::LogicalPosition::new(size.width * 0.4, size.height * 0.5);
        window.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -by });
    })
}

/// Нажать на значок громкости или, если `wheel` не ноль, крутить над ним колесо.
fn volume(player: bool, wheel: f32) -> Vec<Step> {
    let mut steps: Vec<Step> = if player { vec![act(Action::OpenPlayer(true))] } else { Vec::new() };
    steps.push(Box::new(move |app| {
        let window = app.ui.window();
        let size = window.size().to_logical(window.scale_factor());
        let (right, bottom) = match (player, size.width >= SIDE_FROM) {
            (true, _) => (54.0, 54.0),
            (false, true) => (50.0, 46.0),
            (false, false) => (158.0, 50.0),
        };
        let (position, button) = (slint::LogicalPosition::new(size.width - right, size.height - bottom), PointerEventButton::Left);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        if wheel != 0.0 {
            window.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: wheel });
        } else {
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
        }
    }));
    steps
}

fn click(x: f32, y: f32) -> Step {
    Box::new(move |app| {
        let window = app.ui.window();
        let size = window.size().to_logical(window.scale_factor());
        let (position, button) = (slint::LogicalPosition::new(size.width * x, size.height * y), PointerEventButton::Left);
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    })
}

/// Шаг, а за ним — протянуть нажатие между точками (в долях окна) и отпустить, если нужно.
fn with_drag(first: Step, from: (f32, f32), to: (f32, f32), release: bool) -> Vec<Step> {
    let point = move |app: &bind::App, part: f32| {
        let window = app.ui.window();
        let size = window.size().to_logical(window.scale_factor());
        let (x, y) = (from.0 + (to.0 - from.0) * part, from.1 + (to.1 - from.1) * part);
        slint::LogicalPosition::new(size.width * x, size.height * y)
    };
    let button = PointerEventButton::Left;
    let mut steps: Vec<Step> = vec![first];
    steps.push(Box::new(move |app| {
        app.ui.window().dispatch_event(WindowEvent::PointerPressed { position: point(app, 0.0), button });
    }));
    for part in [0.1, 0.5, 1.0] {
        steps.push(Box::new(move |app| {
            app.ui.window().dispatch_event(WindowEvent::PointerMoved { position: point(app, part) });
        }));
    }
    if release {
        steps.push(Box::new(move |app| {
            app.ui.window().dispatch_event(WindowEvent::PointerReleased { position: point(app, 1.0), button });
        }));
    }
    steps
}

/// Ctrl и буква: на русской раскладке вместо `v` приходит `м`.
fn paste(letter: &'static str) -> Step {
    Box::new(move |app| {
        let window = app.ui.window();
        let control: slint::SharedString = Key::Control.into();
        window.dispatch_event(WindowEvent::KeyPressed { text: control.clone() });
        window.dispatch_event(WindowEvent::KeyPressed { text: letter.into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: letter.into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: control });
    })
}

/// Навести мышь: `0.0` — на кнопку справа, иначе на долю ширины окна.
fn hover(part: f32) -> Step {
    Box::new(move |app| {
        let window = app.ui.window();
        let size = window.size().to_logical(window.scale_factor());
        let wide = size.width >= 720.0;
        let x = if part > 0.0 { size.width * part } else { size.width - if wide { 440.0 } else { 38.0 } };
        let position = slint::LogicalPosition::new(x, size.height * 0.62);
        window.dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
    })
}

/// Обычный запуск демонстрации с окном.
pub fn run(options: Options, screen: Option<&str>) -> Result<(), PlatformError> {
    crate::select_renderer(options.renderer.as_deref())?;
    let screen = screen.unwrap_or("home").to_owned();
    let setup = setup_for(&screen);
    // Демонстрация ничего не пишет на диск.
    let app = App::start(None, || backends(&setup), crate::file_picker(), None)?;
    begin(&app.inner, &setup);
    let mut script: VecDeque<Step> = steps(&screen).into();
    let timer = Rc::new(slint::Timer::default());
    let (inner, own) = (app.inner.clone(), Rc::downgrade(&timer));
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        if let Some(step) = script.pop_front() {
            step(&inner);
        } else if let Some(timer) = own.upgrade() {
            // Сценарий кончился: лишний таймер не должен мешать замерам.
            timer.stop();
        }
    });
    let result = app.inner.ui.run();
    drop(timer);
    app.stop();
    clean(&setup);
    result
}

type Queue = Arc<Mutex<VecDeque<Box<dyn FnOnce() + Send>>>>;

/// Вместо настоящего буфера обмена: снимки не должны его читать.
const CLIPBOARD: &str = "SID=abc; ";

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    queue: Queue,
    started: Instant,
}

struct Proxy(Queue);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        Ok(())
    }

    fn invoke_from_event_loop(&self, event: Box<dyn FnOnce() + Send>) -> Result<(), slint::EventLoopError> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push_back(event);
        Ok(())
    }
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.started.elapsed()
    }

    fn clipboard_text(&self, _: Clipboard) -> Option<String> {
        Some(CLIPBOARD.repeat(900))
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.queue.clone())))
    }
}

struct Canvas {
    window: Rc<MinimalSoftwareWindow>,
    queue: Queue,
    pixels: Vec<slint::Rgb8Pixel>,
    width: usize,
}

impl Canvas {
    fn frame(&mut self) {
        loop {
            let next = self.queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
            match next {
                Some(event) => event(),
                None => break,
            }
        }
        slint::platform::update_timers_and_animations();
        // Отрисовка нужна и по ходу дела: она создаёт видимые строки, а те просят обложки.
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut self.pixels, self.width);
        });
    }

    /// Крутить цикл, пока всё не догрузится и не доиграют анимации.
    fn settle(&mut self) {
        let start = Instant::now();
        let mut quiet = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            self.frame();
            if covers::stats().0 > 0 {
                quiet = Instant::now();
            }
            if start.elapsed() > Duration::from_millis(500) && quiet.elapsed() > Duration::from_millis(200) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.window.request_redraw();
        self.frame();
    }
}

/// Пройти сценарий без окна.
fn play(screen: &str, width: u32, height: u32, script: Vec<Step>) -> Result<(App, Canvas), PlatformError> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let queue = Queue::default();
    slint::platform::set_platform(Box::new(Headless { window: window.clone(), queue: queue.clone(), started: Instant::now() }))
        .map_err(|e| PlatformError::Other(e.to_string()))?;
    let pixels = vec![slint::Rgb8Pixel::default(); width as usize * height as usize];
    let mut canvas = Canvas { window: window.clone(), queue, pixels, width: width as usize };

    let setup = setup_for(screen);
    let app = App::start(None, || backends(&setup), crate::file_picker(), None)?;
    app.inner.ui.show()?;
    // Размер задаём после показа: окно должно сообщить его интерфейсу.
    window.set_size(PhysicalSize::new(width, height));
    canvas.settle();
    begin(&app.inner, &setup);
    canvas.settle();
    for step in script {
        step(&app.inner);
        canvas.settle();
    }
    Ok((app, canvas))
}

/// Убрать выдуманные загрузки.
fn clean(setup: &Setup) {
    if let Some(dir) = &setup.downloads {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Нарисовать экран программным рендерером и сохранить в PNG. Окно не открывается.
pub fn screenshot(screen: &str, width: u32, height: u32, file: &Path) -> Result<(), PlatformError> {
    let mut script = steps(screen);
    // Программный рендер эффекты выключает, а на снимке они нужны (без поворотов).
    script.insert(0, Box::new(|app| app.ui.global::<ui::Fx>().set_supported(true)));
    let (app, canvas) = play(screen, width, height, script)?;
    let bytes: Vec<u8> = canvas.pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let saved =
        image::save_buffer(file, &bytes, width, height, image::ExtendedColorType::Rgb8).map_err(|e| PlatformError::Other(e.to_string()));
    app.stop();
    clean(&setup_for(screen));
    saved
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cookie вставляются целиком на обеих раскладках и кнопкой.
    /// Slint даёт одну платформу на процесс, поэтому всё в одном окне.
    #[test]
    fn pastes_long_text_on_any_layout() {
        let mut script = steps("login-pasted");
        script.pop();
        // Пустая строка — кнопка «Вставить».
        for letter in ["v", "V", "м", "М", ""] {
            script.push(Box::new(|app| app.ui.global::<ui::Login>().set_value("".into())));
            script.push(if letter.is_empty() { click(0.945, 0.505) } else { paste(letter) });
            script.push(Box::new(move |app| {
                let value = app.ui.global::<ui::Login>().get_value();
                assert!(value == CLIPBOARD.repeat(900), "Ctrl+{letter}: вставлено {}", value.len());
            }));
        }
        let (app, _canvas) = play("login-pasted", 1280, 800, script).unwrap();
        app.stop();
    }
}
