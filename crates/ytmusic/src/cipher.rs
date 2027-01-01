//! Адреса звука для вошедшего пользователя YouTube отдаёт с «загадкой» `n` и подписью `sig`:
//! решение считает скрипт самого плеера. Выполняем его во встроенном QuickJS, у которого нет
//! ни сети, ни файлов, с ограничением памяти и времени. Движок живёт только на время расчёта.

use crate::innertube::{Api, YOUTUBE, network};
use kamerton_core::{Error, Result};
use rquickjs::{Context, Function, Runtime};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};

const LIB: &str = include_str!("../js/yt.solver.lib.min.js");
const CORE: &str = include_str!("../js/yt.solver.core.min.js");
const GLUE: &str = include_str!("../js/glue.js");

/// YouTube выпускает новый плеер раз в несколько дней, старый ещё долго работает.
const REFRESH: Duration = Duration::from_secs(6 * 3600);
const MAX_SCRIPT: usize = 8 << 20;
const MEMORY: usize = 512 << 20;
const TIME: Duration = Duration::from_secs(60);
/// Разбор плеера рекурсивный, обычного стека потока ему мало.
const THREAD_STACK: usize = 16 << 20;
const JS_STACK: usize = 12 << 20;
/// Движок для подготовленных скриптов сам выгружается в простое. Стека ему хватает меньшего, а память нужна та же
/// (`MEMORY`): сколько займёт разбор, зависит от плеера, который отдал YouTube, и тесного лимита он не переживает.
const SOLVER_THREAD_STACK: usize = 4 << 20;
const SOLVER_JS_STACK: usize = 2 << 20;
const SOLVER_IDLE: Duration = Duration::from_secs(45);

/// Сборка плеера. Разным клиентам нужны разные; список — из yt-dlp (Unlicense).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Build {
    Web,
    Tv,
}

impl Build {
    fn name(self) -> &'static str {
        match self {
            Build::Web => "web",
            Build::Tv => "tv",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Build::Web => "tv-player-ias.vflset/tv-player-ias.js",
            Build::Tv => "tv-player-ias-tcl.vflset/tv-player-ias-tcl.js",
        }
    }
}

/// Плеер, под который просим адреса: в запросе нужна его метка `sts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Player {
    id: String,
    build: Build,
    pub sts: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Solved {
    pub n: Option<String>,
    pub sig: Option<String>,
}

enum Code {
    /// Скачан, но ещё не подготовлен: подготовка занимает секунды.
    Raw(Arc<str>),
    Prepared(Arc<str>),
    /// Подготовлен и лежит на диске: в ОЗУ не держим, читаем только при старте солвера.
    OnDisk,
}

#[derive(Default)]
struct Known {
    current: Option<(String, Instant)>,
    players: HashMap<(String, Build), (u64, Code)>,
}

struct SolveJob {
    key: String,
    code: Arc<str>,
    n: Option<String>,
    sig: Option<String>,
    reply: tokio::sync::oneshot::Sender<Result<Solved>>,
}

/// Тёплый поток QuickJS для уже подготовленных скриптов: держит скомпилированные функции `n`/`sig`
/// и завершается после простоя, освобождая память.
#[derive(Default)]
struct WarmSolver {
    tx: Mutex<Option<mpsc::Sender<SolveJob>>>,
}

impl WarmSolver {
    fn send(&self, mut job: SolveJob) -> Result<()> {
        let mut slot = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = slot.as_ref() {
            match sender.send(job) {
                Ok(()) => return Ok(()),
                Err(mpsc::SendError(returned)) => {
                    job = returned;
                    *slot = None;
                }
            }
        }
        let sender = spawn_solver()?;
        let sent = sender.send(job);
        *slot = Some(sender);
        sent.map_err(|_| broken("расчёт прервался"))
    }

    async fn solve(&self, key: String, code: Arc<str>, n: Option<String>, sig: Option<String>) -> Result<Solved> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.send(SolveJob { key, code, n, sig, reply: tx })?;
        rx.await.map_err(|_| broken("расчёт прервался"))?
    }
}

pub(crate) struct Cipher {
    /// Без папки подготовленный плеер держим в памяти.
    dir: Option<PathBuf>,
    /// Заодно не даёт готовить один и тот же плеер дважды.
    known: tokio::sync::Mutex<Known>,
    solver: WarmSolver,
}

impl Cipher {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { dir, known: Default::default(), solver: WarmSolver::default() }
    }

    fn file(&self, id: &str, build: Build) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join(format!("{id}-{}.js", build.name())))
    }

    pub async fn player(&self, api: &Api, build: Build) -> Result<Player> {
        let mut known = self.known.lock().await;
        let id = match &known.current {
            Some((id, at)) if at.elapsed() < REFRESH => id.clone(),
            old => match (current_id(api).await, old) {
                (Ok(id), _) => id,
                (Err(_), Some((id, _))) => id.clone(),
                (Err(error), None) => return Err(error),
            },
        };
        if known.current.as_ref().is_none_or(|(old, at)| *old != id || at.elapsed() >= REFRESH) {
            known.players.retain(|(old, _), _| *old == id);
            known.current = Some((id.clone(), Instant::now()));
        }
        let key = (id.clone(), build);
        if let Some((sts, _)) = known.players.get(&key) {
            return Ok(Player { id, build, sts: *sts });
        }
        let saved = match self.file(&id, build) {
            Some(file) => tokio::fs::read_to_string(file)
                .await
                .ok()
                .and_then(|text| unpack(&text).map(|(sts, _)| sts)),
            None => None,
        };
        let (sts, code) = match saved {
            Some(sts) => (sts, Code::OnDisk),
            None => {
                let script = download(api, &format!("/s/player/{id}/{}", build.path())).await?;
                let sts = timestamp(&script).ok_or_else(|| Error::ServiceChanged("в плеере YouTube нет метки подписи".into()))?;
                (sts, Code::Raw(script.into()))
            }
        };
        known.players.insert(key, (sts, code));
        Ok(Player { id, build, sts })
    }

    /// Подготовить скрипты заранее: после обновления плеера YouTube это занимает секунды.
    pub async fn warm_up(&self, api: &Api, builds: &[Build]) {
        for &build in builds {
            let ready = async {
                let player = self.player(api, build).await?;
                let raw = matches!(self.known.lock().await.players.get(&(player.id.clone(), build)), Some((_, Code::Raw(_))));
                if raw {
                    self.solve(&player, Some("ZdZIqFPQK-Ty8wId".into()), None).await?;
                }
                Ok::<_, Error>(())
            };
            if let Err(error) = ready.await {
                tracing::debug!(?build, %error, "скрипт плеера YouTube не подготовлен заранее");
            }
        }
    }

    pub async fn solve(&self, player: &Player, n: Option<String>, sig: Option<String>) -> Result<Solved> {
        if n.is_none() && sig.is_none() {
            return Ok(Solved::default());
        }
        let key = (player.id.clone(), player.build);
        let lost = || Error::Unavailable("плеер YouTube обновился, попробуй ещё раз".into());
        let file = self.file(&player.id, player.build);
        let prepared = {
            let mut known = self.known.lock().await;
            match known.players.get(&key) {
                Some((_, Code::Prepared(code))) => code.clone(),
                Some((_, Code::OnDisk)) => {
                    let text = match &file {
                        Some(path) => tokio::fs::read_to_string(path).await.ok(),
                        None => None,
                    };
                    match text.as_deref().and_then(unpack) {
                        Some((_, code)) => Arc::<str>::from(code),
                        None => {
                            known.players.remove(&key);
                            return Err(lost());
                        }
                    }
                }
                Some((_, Code::Raw(script))) => {
                    let script = script.clone();
                    match in_thread(move || prepare_script(&script)).await {
                        Ok(code) => {
                            let stored = if let Some(file) = &file { self.save(file, player, &code).await.is_ok() } else { false };
                            let prepared: Arc<str> = code.into();
                            let entry = if stored { Code::OnDisk } else { Code::Prepared(prepared.clone()) };
                            known.players.insert(key.clone(), (player.sts, entry));
                            prepared
                        }
                        Err(error) => {
                            known.players.remove(&key);
                            if let Some(file) = &file {
                                let _ = tokio::fs::remove_file(file).await;
                            }
                            return Err(error);
                        }
                    }
                }
                None => return Err(lost()),
            }
        };
        let cache_key = format!("{}-{}", player.id, player.build.name());
        match self.solver.solve(cache_key, prepared, n, sig).await {
            Ok(solved) => Ok(solved),
            Err(error) => {
                // Испорченный файл не должен ломать звук навсегда: в следующий раз скачаем заново.
                self.known.lock().await.players.remove(&key);
                if let Some(file) = file {
                    let _ = tokio::fs::remove_file(file).await;
                }
                Err(error)
            }
        }
    }

    async fn save(&self, file: &std::path::Path, player: &Player, code: &str) -> std::io::Result<()> {
        let Some(dir) = &self.dir else { return Ok(()) };
        tokio::fs::create_dir_all(dir).await?;
        let draft = file.with_extension("tmp");
        tokio::fs::write(&draft, format!("//{}\n{code}", player.sts)).await?;
        tokio::fs::rename(&draft, file).await?;
        // Прежние версии той же сборки больше не понадобятся.
        let ending = format!("-{}.js", player.build.name());
        let mut list = tokio::fs::read_dir(dir).await?;
        while let Ok(Some(entry)) = list.next_entry().await {
            let old = entry.file_name().to_str().is_some_and(|name| name.strip_suffix(&ending).is_some_and(is_id));
            if old && entry.path() != file {
                let _ = tokio::fs::remove_file(entry.path()).await;
            }
        }
        Ok(())
    }
}

fn unpack(text: &str) -> Option<(u64, &str)> {
    let (sts, code) = text.strip_prefix("//")?.split_once('\n')?;
    Some((sts.parse().ok()?, code))
}

fn is_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn current_id(api: &Api) -> Result<String> {
    let page = download(api, "/iframe_api").await?.replace("\\/", "/");
    page.split("/player/")
        .skip(1)
        .find_map(|rest| rest.get(..8).filter(|id| is_id(id)))
        .map(str::to_owned)
        .ok_or_else(|| Error::ServiceChanged("не нашлась версия плеера YouTube".into()))
}

/// Скрипты общие для всех, поэтому запрос всегда без cookie.
async fn download(api: &Api, path: &str) -> Result<String> {
    let mut response = api.http().get(format!("{}{path}", api.host(YOUTUBE))).send().await.map_err(network)?;
    match response.status().as_u16() {
        200 => {}
        429 => return Err(Error::RateLimited { retry_after_secs: None }),
        status => return Err(Error::ServiceChanged(format!("скрипт плеера YouTube: ответ {status}"))),
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if bytes.len() + chunk.len() > MAX_SCRIPT {
            return Err(Error::ServiceChanged("скрипт плеера YouTube слишком большой".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| Error::ServiceChanged("скрипт плеера YouTube не читается".into()))
}

fn timestamp(script: &str) -> Option<u64> {
    script.split("signatureTimestamp").skip(1).find_map(|rest| {
        let rest = rest.trim_start().strip_prefix(':')?.trim_start();
        let digits = &rest[..rest.bytes().take_while(u8::is_ascii_digit).count()];
        (5..=8).contains(&digits.len()).then(|| digits.parse().ok())?
    })
}

#[cfg(test)]
enum Source {
    Raw(Arc<str>),
    Prepared(Arc<str>),
}

async fn in_thread<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let (done, wait) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("youtube-js".into())
        .stack_size(THREAD_STACK)
        .spawn(move || {
            let _ = done.send(work());
        })
        .map_err(|_| Error::Other("не удалось запустить расчёт адреса".into()))?;
    wait.await.map_err(|_| broken("расчёт прервался"))?
}

fn broken(what: &str) -> Error {
    Error::ServiceChanged(format!("не удалось открыть адрес звука YouTube: {what}"))
}

fn prepare_script(script: &str) -> Result<String> {
    let result = sandbox(&[LIB, GLUE, CORE], |ctx| ctx.globals().get::<_, Function>("prepare")?.call((script,)));
    trim_heap();
    result
}

/// Вернуть системе освобождённые страницы кучи glibc на Linux после выгрузки QuickJS.
fn trim_heap() {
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

fn parse_solved(json: &str, n: Option<&str>, sig: Option<&str>) -> Result<Solved> {
    let json: Value = serde_json::from_str(json).map_err(|_| broken("непонятный ответ"))?;
    let answer = |key: &str, question: Option<&str>| -> Result<Option<String>> {
        let Some(question) = question else { return Ok(None) };
        match json[key].as_str() {
            // Сломанная функция плеера возвращает вопрос с припиской впереди.
            Some(value) if !value.is_empty() && !value.ends_with(question) => Ok(Some(value.to_owned())),
            _ => Err(broken("плеер изменился")),
        }
    };
    Ok(Solved { n: answer("n", n)?, sig: answer("sig", sig)? })
}

fn spawn_solver() -> Result<mpsc::Sender<SolveJob>> {
    let (tx, rx) = mpsc::channel::<SolveJob>();
    std::thread::Builder::new()
        .name("youtube-js-warm".into())
        .stack_size(SOLVER_THREAD_STACK)
        .spawn(move || solver_loop(rx))
        .map_err(|_| Error::Other("не удалось запустить расчёт адреса".into()))?;
    Ok(tx)
}

fn make_warm_vm(epoch: Instant, deadline: &Arc<AtomicU64>) -> Option<(Runtime, Context)> {
    let runtime = Runtime::new().ok()?;
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(SOLVER_JS_STACK);
    let check = deadline.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || epoch.elapsed().as_millis() as u64 > check.load(Relaxed))));
    let context = Context::full(&runtime).ok()?;
    context.with(|ctx| ctx.eval::<(), _>(GLUE)).ok()?;
    Some((runtime, context))
}

fn solver_loop(rx: mpsc::Receiver<SolveJob>) {
    let epoch = Instant::now();
    let deadline = Arc::new(AtomicU64::new(u64::MAX));
    let mut vm: Option<(Runtime, Context)> = None;
    // Ключ скрипта, который уже разобран в движке.
    let mut loaded: Option<String> = None;
    while let Ok(job) = rx.recv_timeout(SOLVER_IDLE) {
        if vm.is_none() {
            vm = make_warm_vm(epoch, &deadline);
        }
        let Some((_, context)) = &vm else {
            let _ = job.reply.send(Err(broken("не запустился QuickJS")));
            continue;
        };
        let limit = epoch.elapsed().as_millis() as u64 + TIME.as_millis() as u64;
        deadline.store(limit, Relaxed);
        let compiled = loaded.as_deref() != Some(job.key.as_str());
        let raw = context.with(|ctx| {
            ctx.globals()
                .get::<_, Function>("solve")
                .and_then(|f| f.call::<_, String>((job.key.as_str(), &*job.code, job.n.as_deref(), job.sig.as_deref())))
                .map_err(|error| {
                    let detail = ctx.catch().as_exception().and_then(|e| e.message()).unwrap_or_default();
                    tracing::warn!(%error, %detail, "скрипт плеера YouTube не выполнился");
                    broken("плеер изменился")
                })
        });
        deadline.store(u64::MAX, Relaxed);
        let failed = raw.is_err();
        let result = raw.and_then(|json| parse_solved(&json, job.n.as_deref(), job.sig.as_deref()));
        // После ошибки JS сбрасываем движок: следующий вызов создаст чистый.
        if failed {
            vm = None;
        }
        loaded = (!failed).then_some(job.key);
        let _ = job.reply.send(result);
        // Разбор скрипта оставляет в куче около сотни мегабайт освобождённой памяти, и сама она
        // системе не вернётся. Отдаём уже после ответа, чтобы не задерживать запуск трека.
        if compiled {
            if let Some((runtime, _)) = &vm {
                runtime.run_gc();
            }
            trim_heap();
        }
    }
    drop(vm);
    trim_heap();
}

/// Решить загадки. Для нового плеера вернуть и подготовленный код, чтобы не готовить его снова.
#[cfg(test)]
fn run(source: Source, n: Option<&str>, sig: Option<&str>) -> Result<(Solved, Option<String>)> {
    let (prepared, fresh): (Arc<str>, _) = match source {
        Source::Prepared(code) => (code, None),
        Source::Raw(script) => {
            let code = prepare_script(&script)?;
            (code.as_str().into(), Some(code))
        }
    };
    let json: String = sandbox(&[GLUE], |ctx| {
        ctx.globals().get::<_, Function>("solve")?.call((Option::<&str>::None, &*prepared, n, sig))
    })?;
    Ok((parse_solved(&json, n, sig)?, fresh))
}

fn sandbox<T>(scripts: &[&str], work: impl for<'js> FnOnce(&rquickjs::Ctx<'js>) -> rquickjs::Result<T>) -> Result<T> {
    let failed = |_| broken("не запустился QuickJS");
    let runtime = Runtime::new().map_err(failed)?;
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(JS_STACK);
    let deadline = Instant::now() + TIME;
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline)));
    let context = Context::full(&runtime).map_err(failed)?;
    context.with(|ctx| {
        let result = scripts.iter().try_for_each(|s| ctx.eval::<(), _>(*s)).and_then(|()| work(&ctx));
        result.map_err(|error| {
            let detail = ctx.catch().as_exception().and_then(|e| e.message()).unwrap_or_default();
            tracing::warn!(%error, %detail, "скрипт плеера YouTube не выполнился");
            broken("плеер изменился")
        })
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Устроен как настоящий плеер: `n` и подпись считает класс адреса.
    pub(crate) const PLAYER: &str = r#"var _yt_player={};(function(g){var window=this;
class U{constructor(u,p,s){this.m={s:s}}set(k,v){this.m[k]=v}get(k){return this.m[k]}clone(){return this}
go(){if(this.m.n)this.m.n=this.m.n.split("").reverse().join("");if(this.m.s)this.m.s=this.m.s.slice(1)}}
var cfg={signatureTimestamp:20810001};
g.build=function(u,p,s){var a=new U(u,p,s);a.set("alr","yes");return a};
g.unused=function(){return document.body.style};
document.body.append("не должно выполниться");
})(_yt_player);"#;

    fn raw() -> Source {
        Source::Raw(PLAYER.into())
    }

    #[test]
    fn solves_and_reuses_prepared_code() {
        let want = Solved { n: Some("cba".into()), sig: Some("bc=/+".into()) };
        let (solved, code) = run(raw(), Some("abc"), Some("abc=/+")).unwrap();
        assert_eq!(solved, want);
        let (again, none) = run(Source::Prepared(code.unwrap().into()), Some("abc"), Some("abc=/+")).unwrap();
        assert_eq!(again, want);
        assert!(none.is_none());
    }

    #[test]
    fn broken_scripts_are_errors() {
        for code in ["", "это не js", "_result.n = (n) => 'enhanced_except_' + n", "_result.n = () => { throw 1 }"] {
            assert!(matches!(run(Source::Prepared(code.into()), Some("abc"), None), Err(Error::ServiceChanged(_))), "{code}");
        }
        assert!(run(Source::Raw("var a = 1;".into()), Some("abc"), None).is_err());
    }

    #[test]
    fn scripts_see_neither_files_nor_network() {
        let code = "_result.n = () => ['fetch','std','os','process','Deno'].filter((x) => x in globalThis).join() || 'пусто'";
        assert_eq!(run(Source::Prepared(code.into()), Some("abc"), None).unwrap().0.n.as_deref(), Some("пусто"));
    }

    #[test]
    fn reads_the_timestamp() {
        assert_eq!(timestamp(PLAYER), Some(20_810_001));
        assert_eq!(timestamp("a.signatureTimestamp=b;c={signatureTimestamp: 20810}"), Some(20810));
        assert_eq!(timestamp("нет"), None);
    }

    #[tokio::test]
    async fn warm_solver_reuses_and_switches_keys() {
        let solver = WarmSolver::default();
        let (_, code) = run(raw(), Some("abc"), Some("abc=/+")).unwrap();
        let code: Arc<str> = code.unwrap().into();
        for (key, n, want_n) in [("p1-web", "abcd", "dcba"), ("p1-web", "1234", "4321"), ("p1-tv", "xyz", "zyx")] {
            let solved = solver.solve(key.into(), code.clone(), Some(n.into()), Some("xSIG".into())).await.unwrap();
            assert_eq!(solved, Solved { n: Some(want_n.into()), sig: Some("SIG".into()) });
        }
        // После сломанного скрипта движок пересоздаётся и продолжает работать.
        assert!(solver.solve("bad".into(), "это не js".into(), Some("abc".into()), None).await.is_err());
        let recovered = solver.solve("p1-web".into(), code, Some("hi".into()), None).await.unwrap();
        assert_eq!(recovered, Solved { n: Some("ih".into()), sig: None });
    }

    /// Без аккаунта: только общедоступные скрипты.
    /// `cargo test -p kamerton-ytmusic current_player -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "ходит в YouTube"]
    async fn current_player_still_opens() {
        let api = Api::new(crate::innertube::ORIGIN).unwrap();
        let cipher = Cipher::new(None);
        for build in [Build::Web, Build::Tv] {
            let player = cipher.player(&api, build).await.unwrap();
            let sig: String = (b'0'..=b'z').map(char::from).collect();
            for _ in 0..2 {
                let started = Instant::now();
                let solved = cipher.solve(&player, Some("ZdZIqFPQK-Ty8wId".into()), Some(sig.clone())).await.unwrap();
                println!("{player:?} {solved:?} {:?}", started.elapsed());
            }
        }
    }
}
