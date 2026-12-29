//! Вход в четыре шага. Всё, что ждёт пользователя, живёт в своей задаче:
//! интерфейс может бросить `Wait` и позвать его снова.

use crate::{
    Spotify,
    api::Api,
    auth::{Attempt, REGISTER_URI, WAIT_LIMIT},
    soloist::{self, Soloist},
    store,
};
use kamerton_core::{AuthState, Engine, Error, LoginField, LoginInput, LoginProgress, LoginStep, Result};
use reqwest::Method;
use std::{sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, timeout, timeout_at},
};

const DASHBOARD: &str = "https://developer.spotify.com/dashboard";
const DOWNLOADS: &str = "https://developer.spotify.com/documentation/soloist/reference/downloads-and-updates";
const KEYS: &str = "https://developer.spotify.com/dashboard/soloist";
const PAIR_LIMIT: Duration = Duration::from_secs(600);

type Outcomes = Arc<tokio::sync::Mutex<mpsc::Receiver<Result<()>>>>;

/// Задача входа: шлёт итоги, пока её не остановят.
struct Job {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
    outcomes: Outcomes,
}

impl Job {
    async fn cancel(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

#[derive(Default)]
struct Pending {
    browser: Option<(Job, String)>,
    pairing: Option<Job>,
    /// Вход по сохранённому Client ID уже пробовали: в другой раз спросим его снова.
    retried: bool,
}

#[derive(Default)]
pub struct Login {
    pending: tokio::sync::Mutex<Pending>,
}

impl Login {
    /// Остановить всё начатое и дождаться этого.
    pub async fn cancel(&self) {
        let (browser, pairing) = {
            let mut pending = self.pending.lock().await;
            pending.retried = false;
            (pending.browser.take(), pending.pairing.take())
        };
        if let Some((job, _)) = browser {
            job.cancel().await;
        }
        if let Some(job) = pairing {
            job.cancel().await;
        }
    }
}

fn step(id: &'static str, number: u8, title: &str, text: &str, action: &str) -> LoginStep {
    LoginStep {
        id,
        number,
        total: 4,
        title: title.into(),
        text: text.into(),
        instructions: Vec::new(),
        link: None,
        code: None,
        field: None,
        note: None,
        action: action.into(),
        waits: false,
    }
}

fn link(label: &str, url: &str) -> Option<(String, String)> {
    Some((label.into(), url.into()))
}

fn client_id_step() -> LoginStep {
    let mut s = step("client_id", 1, "Доступ к библиотеке", "Нужен для поиска и твоих плейлистов.", "Войти через браузер");
    s.instructions = [
        "Открой сайт Spotify для разработчиков",
        "Создай приложение с любым названием",
        "Добавь в Redirect URIs адрес, показанный ниже",
        "Скопируй Client ID и вставь сюда",
    ]
    .map(String::from)
    .into();
    s.link = link("Открыть сайт Spotify", DASHBOARD);
    s.code = Some(REGISTER_URI.into());
    s.field = Some(LoginField::Text { label: "Client ID".into(), placeholder: "Вставь Client ID".into() });
    s
}

fn browser_step(url: &str) -> LoginStep {
    let mut s = step("browser", 1, "Доступ к библиотеке", "Подтверди доступ в браузере и вернись в Kamerton.", "Проверить вход");
    s.link = link("Открыть вход в Spotify", url);
    s.note = Some("Ждём подтверждения".into());
    s.waits = true;
    s
}

fn soloist_step() -> LoginStep {
    let mut s = step(
        "soloist",
        2,
        "Скачай Soloist",
        "Это официальный плеер Spotify без окна. Он играет звук, а управляешь ты из Kamerton.",
        "Выбрать файл",
    );
    s.instructions = ["Скачай Soloist с сайта Spotify", "Распакуй архив и выбери здесь файл soloist"].map(String::from).into();
    s.link = link("Открыть страницу загрузки", DOWNLOADS);
    s.field = Some(LoginField::File { label: "Файл soloist".into() });
    s.note = Some("Каждая сборка работает 90 дней. Напомним заранее.".into());
    s
}

fn key_step() -> LoginStep {
    let mut s = step("key", 3, "Вставь ключ", "Личный ключ Soloist создаётся на том же сайте. Никому его не показывай.", "Продолжить");
    s.link = link("Получить ключ", KEYS);
    s.field = Some(LoginField::Secret { label: "Ключ Soloist".into(), placeholder: "Вставь ключ".into() });
    s.note = Some("Ключ хранится в защищённом хранилище этого устройства.".into());
    s
}

fn pair_step() -> LoginStep {
    let mut s = step(
        "pair",
        4,
        "Выбери Kamerton в Spotify",
        "Последний шаг, нужен один раз. Потом приложение Spotify можно закрыть.",
        "Проверить подключение",
    );
    s.instructions =
        ["Открой Spotify на любом устройстве в этой же сети", "Включи любой трек", "Нажми на значок устройств и выбери Kamerton"]
            .map(String::from)
            .into();
    s.note = Some("Ждём подключения".into());
    s.waits = true;
    s
}

fn done_step() -> LoginStep {
    step("done", 4, "Всё готово", "Spotify уже подключён.", "Продолжить")
}

/// Имя аккаунта. Заодно проверяет, пускает ли Spotify этого пользователя.
async fn account_name(api: &Api) -> Result<String> {
    let me = api.request(Method::GET, "/me", &[], None).await?;
    let name = ["display_name", "id"].iter().find_map(|k| me[*k].as_str().filter(|s| !s.is_empty()));
    Ok(name.unwrap_or("Spotify").to_owned())
}

/// Сохранить удачный вход.
async fn save_login(api: &Api, client_id: &str, tokens: crate::api::Tokens) -> Result<()> {
    api.store().set(store::CLIENT_ID, client_id).await?;
    api.remember(tokens).await?;
    match account_name(api).await {
        Ok(name) => api.store().set(store::ACCOUNT, name).await,
        // Вход уже есть, имя не так важно.
        Err(Error::Offline | Error::RateLimited { .. }) => Ok(()),
        Err(e) => {
            // Без Premium или вне списка пользователей такой вход бесполезен.
            api.store().delete(store::TOKENS).await?;
            Err(e)
        }
    }
}

/// Начать вход в браузере. Приёмник живёт, только пока идёт вход.
async fn browser_job(api: Api, client_id: String) -> Result<(Job, String)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| Error::Other(format!("не открыть порт для входа: {e}")))?;
    let port = listener.local_addr().map_err(|e| Error::Other(e.to_string()))?.port();
    let attempt = Attempt::new(client_id, port)?;
    let url = attempt.url(&api.config().accounts)?;
    let (stop, stopped) = oneshot::channel();
    let (done, outcomes) = mpsc::channel(4);
    let task = tokio::spawn(async move {
        let mut stopped = stopped;
        let deadline = Instant::now() + WAIT_LIMIT;
        loop {
            // Ожидание браузера можно оборвать в любой момент, а сохранение — нет,
            // чтобы выход не разминулся с записью токенов.
            let tokens = tokio::select! {
                _ = &mut stopped => break,
                tokens = timeout_at(deadline, attempt.serve(&listener, &api)) => match tokens {
                    Ok(tokens) => tokens,
                    Err(_) => break,
                },
            };
            let result = match tokens {
                Ok(tokens) => save_login(&api, &attempt.client_id, tokens).await,
                Err(e) => Err(e),
            };
            let finished = result.is_ok();
            // Никто не слушает — не ждём, чтобы приёмник не застрял.
            let _ = done.try_send(result);
            if finished {
                break;
            }
        }
    });
    Ok((Job { stop, task, outcomes: Arc::new(tokio::sync::Mutex::new(outcomes)) }, url))
}

/// Ждать, пока Kamerton выберут в приложении Spotify. Процесс принадлежит задаче.
async fn pairing_job(soloist: Arc<Soloist>) -> Result<Job> {
    let path = soloist.store.get(store::SOLOIST_PATH).await?.ok_or_else(|| Error::InvalidInput("Сначала выбери файл Soloist".into()))?;
    let key = soloist.store.get(store::SOLOIST_KEY).await?.ok_or_else(|| Error::InvalidInput("Сначала вставь ключ".into()))?;
    // Подключению нужен сохранённый ключ, а папку Soloist могли удалить.
    soloist.save_key(&path, &key).await?;
    let mut process = soloist.pair(&path).await?;
    let (stop, stopped) = oneshot::channel();
    let (done, outcomes) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        let exited = tokio::select! {
            _ = stopped => None,
            exited = timeout(PAIR_LIMIT, process.wait()) => Some(exited),
        };
        let result = match exited {
            Some(Ok(Ok(status))) => match soloist::exit_error(status) {
                None => {
                    let paired = soloist.store.set(store::PAIRED, "1").await;
                    paired.and(soloist.store.delete(store::REPAIR).await)
                }
                Some(e) => {
                    soloist.note(&e).await;
                    Err(e)
                }
            },
            other => {
                process.stop(Duration::from_secs(2)).await;
                // Отменили: сообщать некому.
                if other.is_none() {
                    return;
                }
                Err(Error::InvalidInput("Подключения так и не было. Попробуй ещё раз".into()))
            }
        };
        let _ = done.try_send(result);
    });
    Ok(Job { stop, task, outcomes: Arc::new(tokio::sync::Mutex::new(outcomes)) })
}

fn expired_wait() -> Error {
    Error::InvalidInput("Время вышло, начни вход заново".into())
}

impl Spotify {
    pub(crate) async fn restore_state(&self) -> Result<AuthState> {
        let store = self.api.store();
        for key in [store::TOKENS, store::SOLOIST_PATH, store::SOLOIST_KEY, store::PAIRED] {
            if !store.has(key).await? {
                return Ok(AuthState::SignedOut);
            }
        }
        // Без сети: имя берём сохранённое, отозванный вход всплывёт при первом запросе.
        let account = store.get(store::ACCOUNT).await?.unwrap_or_else(|| "Spotify".into());
        // Был ли Premium, Web API больше не говорит.
        Ok(AuthState::SignedIn { account, premium: None })
    }

    /// Первый незавершённый шаг после входа в браузере.
    async fn unfinished(&self) -> Result<Option<LoginStep>> {
        let store = self.api.store();
        let file_gone = match store.get(store::SOLOIST_PATH).await? {
            Some(path) => !tokio::fs::try_exists(path).await.unwrap_or(false),
            None => true,
        };
        Ok(if file_gone || store.has(store::EXPIRED).await? {
            Some(soloist_step())
        } else if !store.has(store::SOLOIST_KEY).await? {
            Some(key_step())
        } else if !store.has(store::PAIRED).await? || store.has(store::REPAIR).await? {
            Some(pair_step())
        } else {
            None
        })
    }

    async fn progress(&self) -> Result<LoginProgress> {
        if let Some(step) = self.unfinished().await? {
            return Ok(LoginProgress::Next(Box::new(step)));
        }
        let state = self.restore_state().await?;
        self.set_auth(state.clone());
        Ok(LoginProgress::Done(state))
    }

    pub(crate) async fn begin_login(&self) -> Result<LoginStep> {
        let retried = self.login.pending.lock().await.retried;
        self.login.cancel().await;
        let store = self.api.store();
        if !store.has(store::TOKENS).await? || !store.has(store::CLIENT_ID).await? {
            if let Some(client_id) = store.get(store::CLIENT_ID).await?
                && !retried
            {
                let (job, url) = browser_job(self.api.clone(), client_id).await?;
                let mut pending = self.login.pending.lock().await;
                let step = browser_step(&url);
                pending.browser = Some((job, url));
                pending.retried = true;
                return Ok(step);
            }
            return Ok(client_id_step());
        }
        Ok(self.unfinished().await?.unwrap_or_else(done_step))
    }

    /// Запустить ожидание подключения, если оно ещё не идёт.
    async fn start_pairing(&self) -> Result<Outcomes> {
        let mut pending = self.login.pending.lock().await;
        if let Some(job) = &pending.pairing {
            return Ok(job.outcomes.clone());
        }
        // Два процесса в одной папке данных Soloist не запустит.
        self.engine.release().await?;
        let job = match pairing_job(self.soloist.clone()).await {
            Ok(job) => job,
            Err(e) => {
                self.soloist.note(&e).await;
                return Err(e);
            }
        };
        let outcomes = job.outcomes.clone();
        pending.pairing = Some(job);
        Ok(outcomes)
    }

    pub(crate) async fn submit_login(&self, step: &str, input: LoginInput) -> Result<LoginProgress> {
        match (step, input) {
            ("client_id", LoginInput::Value(value)) => self.submit_client_id(value.trim()).await,
            ("client_id", _) => Err(Error::InvalidInput("Вставь Client ID".into())),
            ("browser", LoginInput::Wait) => self.await_browser(true).await,
            ("browser", LoginInput::Continue) => self.await_browser(false).await,
            ("soloist", LoginInput::Value(path)) => self.submit_soloist(path.trim()).await,
            ("soloist", _) => Err(Error::InvalidInput("Выбери файл Soloist".into())),
            ("key", LoginInput::Value(key)) => self.submit_key(key.trim()).await,
            ("key", _) => Err(Error::InvalidInput("Вставь ключ Soloist".into())),
            ("pair", LoginInput::Wait) => self.await_pairing(true).await,
            ("pair", LoginInput::Continue) => self.await_pairing(false).await,
            ("done", _) => self.progress().await,
            _ => Err(Error::InvalidInput("Этого шага нет, начни вход заново".into())),
        }
    }

    async fn submit_client_id(&self, client_id: &str) -> Result<LoginProgress> {
        if client_id.len() != 32 || !client_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(Error::InvalidInput("Client ID — это 32 латинские буквы и цифры. Скопируй его целиком".into()));
        }
        self.login.cancel().await;
        let (job, url) = browser_job(self.api.clone(), client_id.to_owned()).await?;
        let step = browser_step(&url);
        self.login.pending.lock().await.browser = Some((job, url));
        Ok(LoginProgress::Next(Box::new(step)))
    }

    /// `wait` — ждать браузер; иначе только посмотреть, что уже пришло.
    async fn await_browser(&self, wait: bool) -> Result<LoginProgress> {
        let outcomes = self.login.pending.lock().await.browser.as_ref().map(|(job, _)| job.outcomes.clone());
        if let Some(outcomes) = outcomes {
            // Пока задача идёт, токены в хранилище ещё не значат, что вход принят.
            let got = if wait {
                outcomes.lock().await.recv().await
            } else {
                let not_yet = || Error::InvalidInput("Вход в браузере ещё не закончен".into());
                match outcomes.try_lock().map_err(|_| not_yet())?.try_recv() {
                    Ok(result) => Some(result),
                    Err(mpsc::error::TryRecvError::Empty) => return Err(not_yet()),
                    Err(mpsc::error::TryRecvError::Disconnected) => None,
                }
            };
            if let Some(result) = got {
                result?;
            }
        }
        if !self.api.store().has(store::TOKENS).await? {
            return Err(expired_wait());
        }
        self.login.cancel().await;
        self.progress().await
    }

    async fn submit_soloist(&self, path: &str) -> Result<LoginProgress> {
        if path.is_empty() {
            return Err(Error::InvalidInput("Выбери файл Soloist".into()));
        }
        self.login.cancel().await;
        self.engine.release().await?;
        if let Err(e) = soloist::check_build(path).await {
            self.soloist.note(&e).await;
            return Err(e);
        }
        let store = self.api.store();
        store.set(store::SOLOIST_PATH, path).await?;
        store.delete(store::EXPIRED).await?;
        self.progress().await
    }

    async fn submit_key(&self, key: &str) -> Result<LoginProgress> {
        if key.is_empty() || key.len() > 4096 || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::InvalidInput("Ключ — это одна строка латиницей без пробелов. Скопируй его целиком".into()));
        }
        let store = self.api.store();
        let path = store.get(store::SOLOIST_PATH).await?.ok_or_else(|| Error::InvalidInput("Сначала выбери файл Soloist".into()))?;
        self.login.cancel().await;
        self.engine.release().await?;
        if let Err(e) = self.soloist.save_key(&path, key).await {
            self.soloist.note(&e).await;
            return Err(e);
        }
        store.set(store::SOLOIST_KEY, key).await?;
        self.progress().await
    }

    async fn await_pairing(&self, wait: bool) -> Result<LoginProgress> {
        let store = self.api.store();
        if store.has(store::PAIRED).await? && !store.has(store::REPAIR).await? {
            return self.progress().await;
        }
        let outcomes = self.start_pairing().await?;
        let waiting = || Error::InvalidInput("Пока не вижу подключения. Выбери Kamerton в приложении Spotify".into());
        let result = if wait {
            outcomes.lock().await.recv().await.unwrap_or_else(|| Err(expired_wait()))
        } else {
            match outcomes.try_lock() {
                Ok(mut o) => match o.try_recv() {
                    Ok(result) => result,
                    Err(mpsc::error::TryRecvError::Empty) => return Err(waiting()),
                    Err(mpsc::error::TryRecvError::Disconnected) => Err(waiting()),
                },
                // Итог уже ждёт другой вызов.
                Err(_) => return Err(waiting()),
            }
        };
        // Задача своё отработала, в следующий раз начнём новую.
        let finished = self.login.pending.lock().await.pairing.take();
        if let Some(job) = finished {
            job.cancel().await;
        }
        result?;
        self.progress().await
    }
}
