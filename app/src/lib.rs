//! Интерфейс Kamerton. Сервисы и движки приносит вызывающий.

#[cfg(target_os = "android")]
mod android;
mod bind;
pub mod controller;
mod covers;
mod disk;
mod effects;
#[cfg(feature = "demo")]
pub mod demo;
mod errors;
pub mod i18n;
pub mod lyrics;
mod motion;
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(any(target_os = "linux", windows))]
mod single;
mod text;
#[cfg(target_os = "linux")]
mod tray;
pub mod updater;
mod video;

pub mod ui {
    slint::include_modules!();
}

use controller::{Action, CloseAction, Controller, FilePicker, LyricsFinder};
use covers::Registry;
use kamerton_core::{Backend, Session};
use slint::ComponentHandle;
use std::{
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::task::AbortHandle;

/// Заготовка HTTP-клиента с общими для программы настройками.
pub(crate) fn http() -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();
    // Системная проверка сертификатов на Android требует инициализации из Java.
    #[cfg(target_os = "android")]
    let builder =
        builder.tls_certs_only(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().filter_map(|der| reqwest::Certificate::from_der(der).ok()));
    builder
}

/// Общий HTTP-клиент для обложек, текстов и анимированных обложек: не дублирует TLS-хранилище сертификатов.
pub(crate) fn shared_http() -> Option<reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
            http()
                .user_agent(concat!("music-player/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(20))
                .pool_max_idle_per_host(4)
                .build()
                .ok()
        })
        .clone()
}

/// Вернуть системе освобождённые страницы кучи glibc на Linux (после сброса кэшей и пиков).
pub(crate) fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}

/// Сколько ждать движок при выходе.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);
/// Минимальный размер окна на десктопе (логические пиксели).
pub(crate) const DESKTOP_MIN_WIDTH: u32 = 760;
pub(crate) const DESKTOP_MIN_HEIGHT: u32 = 560;

/// Принудительно задать минимальный размер окна winit на десктопе.
///
/// В Slint 1.19 на Wayland скрытие в трей (`hide` -> `suspend`) пересоздаёт
/// `WindowAttributes` с пустым `min_inner_size`, при этом кеш ограничений
/// (`constraints`) не сбрасывается — после повторного показа ограничение
/// пропадает. Задаём `min_inner_size` напрямую на живом `winit::Window`.
#[cfg(not(target_os = "android"))]
pub(crate) fn apply_desktop_min_size(window: &slint::Window) {
    use slint::winit_030::{WinitWindowAccessor, winit::{dpi::LogicalSize, window::WindowId}};
    use std::cell::Cell;
    thread_local! {
        static APPLIED_TO: Cell<Option<WindowId>> = const { Cell::new(None) };
    }
    let min = LogicalSize::new(DESKTOP_MIN_WIDTH, DESKTOP_MIN_HEIGHT);
    window.with_winit_window(|winit_window| {
        let id = winit_window.id();
        let first_for_window = APPLIED_TO.with(|slot| slot.replace(Some(id)) != Some(id));
        winit_window.set_min_inner_size(Some(min));
        if first_for_window {
            let scale = winit_window.scale_factor();
            let current = winit_window.inner_size().to_logical::<u32>(scale);
            if current.width < DESKTOP_MIN_WIDTH || current.height < DESKTOP_MIN_HEIGHT {
                let _ = winit_window.request_inner_size(LogicalSize::new(
                    current.width.max(DESKTOP_MIN_WIDTH),
                    current.height.max(DESKTOP_MIN_HEIGHT),
                ));
            }
        }
    });
}

#[cfg(target_os = "android")]
pub(crate) fn apply_desktop_min_size(_window: &slint::Window) {}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// `software` или `femtovg`; пусто — `SLINT_BACKEND`, иначе GPU (`femtovg`) с откатом на `software`.
    pub renderer: Option<String>,
    /// Куда писать очередь и настройки. Без папки ничего не сохраняется.
    pub data_dir: Option<PathBuf>,
}

/// Открыть окно и работать, пока его не закроют.
pub fn run(backends: Vec<Backend>, options: Options) -> Result<(), slint::PlatformError> {
    run_with(options, move || backends)
}

/// То же, но сервисы создаются уже внутри tokio-рантайма.
pub fn run_with(options: Options, factory: impl FnOnce() -> Vec<Backend>) -> Result<(), slint::PlatformError> {
    // Второй запуск открывает уже работающее окно (Linux) или не запускает копию (Windows).
    #[cfg(any(target_os = "linux", windows))]
    if options.data_dir.is_some() && single::activate_existing() {
        return Ok(());
    }
    updater::cleanup_after_start(options.data_dir.as_deref());
    select_renderer(options.renderer.as_deref())?;
    let app = App::start(options.data_dir, factory, file_picker(), lyrics::finder())?;
    app.inner.ui.show()?;
    // Применяем min_inner_size сразу после того, как event loop создаст окно winit.
    let _ = slint::invoke_from_event_loop(bind::enforce_min_window_size);
    let result = slint::run_event_loop_until_quit();
    app.stop();
    updater::relaunch_if_requested();
    result
}

/// На ПК по умолчанию используется GPU-рендер (`femtovg`) с автоматическим откатом на `software`.
/// Явный выбор через `--renderer` или `SLINT_BACKEND` имеет приоритет.
fn select_renderer(choice: Option<&str>) -> Result<(), slint::PlatformError> {
    // На Android рендер задаёт сам бэкенд.
    if cfg!(target_os = "android") {
        return Ok(());
    }
    // Бэкенд нужен уже сейчас: `set_xdg_app_id` до первого окна сам его не создаёт.
    let selector = slint::BackendSelector::new();
    match choice {
        Some(name) => selector.renderer_name(name.to_owned()).select(),
        None => selector.select(),
    }
}

/// Всё, что живёт, пока открыто окно.
struct App {
    runtime: tokio::runtime::Runtime,
    inner: Rc<bind::App>,
    tasks: Vec<AbortHandle>,
    single_instance: bool,
}

impl App {
    fn start(
        data_dir: Option<PathBuf>,
        factory: impl FnOnce() -> Vec<Backend>,
        picker: Option<FilePicker>,
        finder: Option<LyricsFinder>,
    ) -> Result<Self, slint::PlatformError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| slint::PlatformError::Other(e.to_string()))?;
        let guard = runtime.enter();
        let single_instance = data_dir.is_some();
        let queue = data_dir.as_ref().map(|d| d.join("queue.json"));
        let session = Session::start(factory(), queue);

        // По этому имени Wayland находит ярлык, а в нём значок.
        #[cfg(target_os = "linux")]
        slint::set_xdg_app_id("kamerton")?;
        let ui = ui::AppWindow::new()?;
        #[cfg(target_os = "android")]
        android::keep_window(slint::ComponentHandle::as_weak(&ui));
        let registry = Arc::new(Mutex::new(Registry::default()));
        let motion = data_dir.as_ref().and_then(|d| motion::finder(d.join("cache/motion")));
        let saved = data_dir.as_ref().map(|d| d.join("cache/covers"));
        covers::install(&ui, registry.clone(), runtime.handle().clone(), saved, bind::cover_loaded);
        let mut controller = Controller::new(session.clone(), runtime.handle().clone(), bind::sink(), registry, data_dir, picker, finder);
        if let Some((w, h)) = controller.prefs.window_size {
            let (min_w, min_h) = if cfg!(target_os = "android") { (320, 480) } else { (DESKTOP_MIN_WIDTH, DESKTOP_MIN_HEIGHT) };
            ui.window().set_size(slint::LogicalSize::new(w.max(min_w) as f32, h.max(min_h) as f32));
        }
        controller.set_folder_picker(folder_picker());
        controller.set_video(video::available(), motion);
        let initial_locale = controller.catalog.locale();
        controller.start();
        let inner = bind::install(ui, controller);

        let inner_close = inner.clone();
        inner.ui.window().on_close_requested(move || {
            let (has_tray, close_action) = {
                let c = inner_close.controller.borrow();
                (c.has_tray(), c.prefs.close_action)
            };
            if !has_tray {
                bind::quit_app();
                return slint::CloseRequestResponse::HideWindow;
            }
            match close_action {
                CloseAction::Ask => {
                    bind::dispatch(Action::ClosePromptOpen(true));
                    slint::CloseRequestResponse::KeepWindowShown
                }
                CloseAction::Tray => {
                    bind::hide_window();
                    slint::CloseRequestResponse::KeepWindowShown
                }
                CloseAction::Quit => {
                    bind::quit_app();
                    slint::CloseRequestResponse::HideWindow
                }
            }
        });

        #[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(unused_mut))]
        let mut tasks = Vec::new();
        #[cfg(target_os = "linux")]
        if single_instance {
            tasks.push(single::listen(runtime.handle()));
            tasks.push(mpris::spawn(runtime.handle(), session.clone()));
            let initial_tray = inner.controller.borrow().tray_snapshot(true);
            let (tray_task, tray_tx) = tray::spawn(runtime.handle(), session, initial_tray, |ok| {
                bind::set_tray_available(ok);
            });
            bind::attach_tray(tray_tx);
            tasks.push(tray_task);
            let _ = initial_locale;
        }
        #[cfg(target_os = "android")]
        tasks.push(android::spawn(runtime.handle(), session.clone()));
        #[cfg(not(target_os = "linux"))]
        let _ = (session, initial_locale);

        drop(guard);
        Ok(Self { runtime, inner, tasks, single_instance })
    }

    fn stop(self) {
        for task in self.tasks {
            task.abort();
        }
        #[cfg(any(target_os = "linux", windows))]
        if self.single_instance {
            single::cleanup();
        }
        let session = {
            let controller = self.inner.controller.borrow();
            controller.save();
            controller.flush_downloads();
            controller.flush_pages();
            controller.session()
        };
        bind::uninstall();
        self.runtime.block_on(async {
            if tokio::time::timeout(SHUTDOWN_LIMIT, session.shutdown()).await.is_err() {
                tracing::warn!("движок не остановился вовремя");
            }
        });
        self.runtime.shutdown_timeout(Duration::from_secs(1));
    }
}

#[cfg(not(target_os = "android"))]
fn file_picker() -> Option<FilePicker> {
    Some(Arc::new(|| Box::pin(async { rfd::AsyncFileDialog::new().pick_file().await.map(|f| f.path().to_owned()) })))
}

#[cfg(target_os = "android")]
fn file_picker() -> Option<FilePicker> {
    None
}

#[cfg(not(target_os = "android"))]
fn folder_picker() -> Option<FilePicker> {
    Some(Arc::new(|| Box::pin(async { rfd::AsyncFileDialog::new().pick_folder().await.map(|f| f.path().to_owned()) })))
}

#[cfg(target_os = "android")]
fn folder_picker() -> Option<FilePicker> {
    None
}
