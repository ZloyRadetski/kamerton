//! Android: запуск, секреты, окно входа и системный плеер. Вторая половина — в `packaging/android/java`.

use crate::Options;
use jni::{
    EnvUnowned, JavaVM, jni_sig, jni_str,
    objects::{JClass, JObject, JString, JValue},
    refs::Global,
    signature::MethodSignature,
    strings::JNIStr,
    sys::{jint, jlong},
};
use kamerton_core::{Backend, Command, Error, PlayerState, Result, SecretStore, SessionHandle, downloads::Store};
use kamerton_player::{StreamEngine, download_in_background, download_in_background_with_client};
use kamerton_ytmusic::{LoginWindow, YtMusic};
use slint::{
    ComponentHandle, Timer, Weak,
    android::{
        AndroidApp,
        android_activity::{MainEvent, PollEvent},
    },
};
use std::{
    cell::RefCell,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::task::AbortHandle;

static BRIDGE: OnceLock<(JavaVM, Global<JClass<'static>>)> = OnceLock::new();
/// Кому передавать команды системного плеера.
static SESSION: Mutex<Option<SessionHandle>> = Mutex::new(None);

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    if let Err(error) = start(app) {
        eprintln!("Kamerton не запустился: {error}");
    }
    // Slint нельзя запустить в одном процессе дважды, а окно система может открыть снова.
    std::process::exit(0);
}

fn start(app: AndroidApp) -> std::result::Result<(), String> {
    connect(&app).map_err(|e| e.to_string())?;
    let dir = app.internal_data_path().ok_or("не найдена папка для данных")?.join("kamerton");
    slint::android::init_with_event_listener(app, |event| {
        if matches!(event, PollEvent::Main(MainEvent::InitWindow { .. } | MainEvent::GainedFocus)) {
            redraw_soon();
        }
        match event {
            PollEvent::Main(MainEvent::Resume { .. }) => crate::bind::set_foreground(true),
            PollEvent::Main(MainEvent::Stop) => crate::bind::set_foreground(false),
            _ => {}
        }
    })
    .map_err(|e| e.to_string())?;
    let options = Options { renderer: None, data_dir: Some(dir.clone()) };
    crate::run_with(options, move || services(&dir)).map_err(|e| e.to_string())
}

thread_local! {
    static WINDOW: RefCell<Option<Weak<crate::ui::AppWindow>>> = const { RefCell::new(None) };
}

/// Запомнить окно, чтобы перерисовывать его после возврата в приложение.
pub fn keep_window(window: Weak<crate::ui::AppWindow>) {
    WINDOW.set(Some(window));
}

/// Первый кадр после возврата изредка не доходит до экрана, а неподвижное окно само больше не рисуется.
fn redraw_soon() {
    for delay in [100, 600] {
        Timer::single_shot(Duration::from_millis(delay), || {
            WINDOW.with_borrow(|w| {
                if let Some(ui) = w.as_ref().and_then(Weak::upgrade) {
                    ui.window().request_redraw();
                }
            });
        });
    }
}

fn services(dir: &Path) -> Vec<Backend> {
    let window: LoginWindow = Arc::new(|| {
        Box::pin(async {
            tokio::task::spawn_blocking(|| text(jni_str!("login"), jni_sig!("()Ljava/lang/String;"), &[]))
                .await
                .map_err(|_| Error::Other("окно входа не открылось".into()))?
                .map_err(|_| Error::Other("окно входа не открылось".into()))
        })
    });
    match YtMusic::with_login_window(Arc::new(Secrets), Some(dir.join("ytmusic")), window) {
        Ok(service) => {
            let store = Store::open(dir);
            let engine = Arc::new(StreamEngine::new(service.clone(), Some(store.clone())));
            match engine.media_client() {
                Ok(client) => {
                    service.use_media_client(client.clone());
                    download_in_background_with_client(store.clone(), service.clone(), client);
                }
                Err(_) => download_in_background(store.clone(), service.clone()),
            }
            vec![Backend { engine, service, downloads: Some(store) }]
        }
        Err(error) => {
            eprintln!("YouTube Music недоступен: {error}");
            Vec::new()
        }
    }
}

/// Найти класс `Bridge`. Из нативного потока он виден только через загрузчик окна.
fn connect(app: &AndroidApp) -> jni::errors::Result<()> {
    // Указатели живы, пока выполняется `android_main`.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let class = vm.attach_current_thread(|env| {
        let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
        let loader = env.call_method(&activity, jni_str!("getClassLoader"), jni_sig!("()Ljava/lang/ClassLoader;"), &[])?.l()?;
        let name = env.new_string("com.radetski.kamerton.Bridge")?;
        let class = env
            .call_method(&loader, jni_str!("loadClass"), jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"), &[JValue::Object(&name)])?
            .l()?;
        env.new_cast_global_ref::<JClass>(class)
    })?;
    let _ = BRIDGE.set((vm, class));
    Ok(())
}

pub(crate) fn bridge() -> jni::errors::Result<&'static (JavaVM, Global<JClass<'static>>)> {
    BRIDGE.get().ok_or(jni::errors::Error::NullPtr("Bridge"))
}

/// Метод со строками на входе, который ничего не возвращает.
fn call(name: &JNIStr, sig: MethodSignature<'_, '_>, args: &[&str]) -> jni::errors::Result<()> {
    let (vm, class) = bridge()?;
    vm.attach_current_thread(|env| {
        let args = args.iter().map(|a| env.new_string(a)).collect::<jni::errors::Result<Vec<_>>>()?;
        let args: Vec<JValue> = args.iter().map(|a| JValue::Object(a)).collect();
        env.call_static_method(class, name, sig, &args)?.v()
    })
}

/// То же, но метод возвращает строку или `null`.
fn text(name: &JNIStr, sig: MethodSignature<'_, '_>, args: &[&str]) -> jni::errors::Result<Option<String>> {
    let (vm, class) = bridge()?;
    vm.attach_current_thread(|env| {
        let args = args.iter().map(|a| env.new_string(a)).collect::<jni::errors::Result<Vec<_>>>()?;
        let args: Vec<JValue> = args.iter().map(|a| JValue::Object(a)).collect();
        let value = env.call_static_method(class, name, sig, &args)?.l()?;
        if value.is_null() {
            return Ok(None);
        }
        env.cast_local::<JString>(value)?.try_to_string(env).map(Some)
    })
}

pub(crate) fn language() -> String {
    text(jni_str!("language"), jni_sig!("()Ljava/lang/String;"), &[]).ok().flatten().unwrap_or_default()
}

pub(crate) fn to_background() {
    let _ = call(jni_str!("toBackground"), jni_sig!("()V"), &[]);
}

pub(crate) fn open_url(url: &str) {
    let _ = call(jni_str!("openUrl"), jni_sig!("(Ljava/lang/String;)V"), &[url]);
}

pub(crate) fn haptic() {
    let _ = call(jni_str!("haptic"), jni_sig!("()V"), &[]);
}

pub(crate) enum ApkInstall {
    Prompted,
    PermissionNeeded,
}

pub(crate) fn install_apk(path: &Path) -> std::result::Result<ApkInstall, String> {
    let (vm, class) = bridge().map_err(|e| format!("нет связи с Android Bridge: {e}"))?;
    let path_str = path.to_str().ok_or_else(|| "некорректный путь к APK".to_owned())?;
    let code = vm
        .attach_current_thread(|env| {
            let arg = env.new_string(path_str)?;
            env.call_static_method(class, jni_str!("installApk"), jni_sig!("(Ljava/lang/String;)I"), &[JValue::Object(&arg)])?.i()
        })
        .map_err(|e| format!("не удалось запустить установку APK: {e}"))?;
    match code {
        0 => Ok(ApkInstall::Prompted),
        1 => Ok(ApkInstall::PermissionNeeded),
        other => Err(format!("ошибка установщика Android ({other})")),
    }
}

/// Секреты в личной папке приложения, зашифрованные ключом из хранилища ключей телефона.
struct Secrets;

/// Текст ошибки может содержать сам секрет, поэтому показываем только вид.
fn locked(_: jni::errors::Error) -> Error {
    Error::Other("защищённое хранилище телефона не ответило".into())
}

impl SecretStore for Secrets {
    fn get(&self, key: &str) -> Result<Option<String>> {
        text(jni_str!("secretGet"), jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"), &[key]).map_err(locked)
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        call(jni_str!("secretSet"), jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"), &[key, value]).map_err(locked)
    }

    fn delete(&self, key: &str) -> Result<()> {
        call(jni_str!("secretDelete"), jni_sig!("(Ljava/lang/String;)V"), &[key]).map_err(locked)
    }
}

/// Команда из уведомления, с экрана блокировки или наушников. Номера — как в `Bridge.java`.
#[unsafe(no_mangle)]
extern "system" fn Java_com_radetski_kamerton_Bridge_onCommand(_env: EnvUnowned<'_>, _class: JClass<'_>, command: jint, argument: jlong) {
    let command = match command {
        0 => Command::Play,
        1 => Command::Pause,
        2 => Command::Next,
        3 => Command::Previous,
        4 => Command::Seek(argument.max(0) as u64),
        _ => return,
    };
    if let Some(session) = &*SESSION.lock().unwrap_or_else(|e| e.into_inner()) {
        session.send(command);
    }
}

/// Рассказывать системе, что играет.
pub(crate) fn spawn(runtime: &tokio::runtime::Handle, session: SessionHandle) -> AbortHandle {
    let mut states = session.state();
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
    runtime
        .spawn(async move {
            let mut shown: Option<PlayerState> = None;
            loop {
                let state = states.borrow_and_update().clone();
                if state.closed {
                    break;
                }
                if shown.as_ref().is_none_or(|s| differs(s, &state)) {
                    if let Err(error) = update(&state) {
                        tracing::warn!("системный плеер не обновился: {error}");
                    }
                    shown = Some(state);
                }
                if states.changed().await.is_err() {
                    break;
                }
            }
        })
        .abort_handle()
}

/// Обычный ход времени система считает сама.
fn differs(old: &PlayerState, new: &PlayerState) -> bool {
    old.current.as_ref().map(|c| c.uid) != new.current.as_ref().map(|c| c.uid)
        || old.playing != new.playing
        || old.buffering != new.buffering
        || old.duration_ms != new.duration_ms
        || old.position_now().abs_diff(new.position_now()) > 1500
}

fn update(state: &PlayerState) -> jni::errors::Result<()> {
    let (vm, class) = bridge()?;
    let track = state.current.as_ref().map(|c| &c.track);
    let artists = track.map(|t| t.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    let duration = state.duration_ms.or(track.and_then(|t| t.duration_ms)).unwrap_or(0);
    vm.attach_current_thread(|env| {
        let title = env.new_string(track.map_or("", |t| t.title.as_str()))?;
        let artist = env.new_string(&artists)?;
        let album = env.new_string(track.and_then(|t| t.album.as_deref()).unwrap_or(""))?;
        let artwork = env.new_string(track.and_then(|t| t.artwork.best(512)).unwrap_or(""))?;
        env.call_static_method(
            class,
            jni_str!("update"),
            jni_sig!("(ZZZLjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;JJ)V"),
            &[
                JValue::Bool(track.is_some()),
                JValue::Bool(state.playing),
                JValue::Bool(state.buffering),
                JValue::Object(&title),
                JValue::Object(&artist),
                JValue::Object(&album),
                JValue::Object(&artwork),
                JValue::Long(duration as jlong),
                JValue::Long(state.position_now() as jlong),
            ],
        )?
        .v()
    })
}

/// «Назад», который не дошёл до окна: например, фокус пропал вместе с полем поиска.
#[unsafe(no_mangle)]
extern "system" fn Java_com_radetski_kamerton_Bridge_onBack(_env: EnvUnowned<'_>, _class: JClass<'_>) {
    let _ = slint::invoke_from_event_loop(|| {
        WINDOW.with_borrow(|w| {
            if let Some(ui) = w.as_ref().and_then(Weak::upgrade) {
                ui.global::<crate::ui::Nav>().invoke_back();
            }
        });
    });
}

/// Итог системной установки APK: 0 — успех, 1 — отменено пользователем, 2 — ошибка.
#[unsafe(no_mangle)]
extern "system" fn Java_com_radetski_kamerton_Bridge_onUpdateResult(
    mut env: EnvUnowned<'_>,
    _class: JClass<'_>,
    status: jint,
    message: JString<'_>,
) {
    let text = match env.with_env(|env| message.try_to_string(env)).into_outcome() {
        jni::Outcome::Ok(s) => s,
        _ => String::new(),
    };
    crate::bind::dispatch(crate::controller::Action::AndroidUpdateResult { status, message: text });
}
