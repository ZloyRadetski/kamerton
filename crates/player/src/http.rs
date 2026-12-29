//! Чтение потока по HTTP диапазонами в короткий буфер. Адреса и заголовки в журнал не попадают.

use bytes::Bytes;
use kamerton_core::{
    AudioStream, Error, MediaId, StreamResolver,
    downloads::{Local, Store},
};
use reqwest::{StatusCode, header};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime},
};
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    task::{AbortHandle, JoinHandle},
};

/// Размеры запросов растут: заголовок читается мелкими кусками, дальше — крупными.
const CHUNKS: [usize; 3] = [64 * 1024, 256 * 1024, 512 * 1024];
const CHUNK_MAX: usize = CHUNKS[2];
/// Столько сжатых данных держим впереди.
pub(crate) const BUFFER: usize = 2 * CHUNK_MAX;
/// Ближе этого вперёд выгоднее дочитать, чем открывать новый запрос.
const SKIP: u64 = 256 * 1024;
const RESOLVE_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub(crate) struct Tuning {
    /// Паузы перед повторами после сбоя сети.
    pub backoff: Vec<Duration>,
    pub read_timeout: Duration,
    /// За сколько до конца готовить следующий трек.
    pub prefetch_ms: u64,
    /// Через сколько простоя закрыть устройство.
    pub idle_close: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            backoff: [250, 500, 1000, 2000, 4000].map(Duration::from_millis).to_vec(),
            read_timeout: Duration::from_secs(10),
            prefetch_ms: 20_000,
            idle_close: Duration::from_secs(5),
        }
    }
}

pub(crate) fn client(tuning: &Tuning) -> Result<reqwest::Client, Error> {
    // Провайдер уже мог выбрать кто-то другой — это не ошибка.
    // `ring` собирается под все платформы без cmake; устаревшим он помечен из-за отсутствия постквантового обмена.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let builder =
        reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).read_timeout(tuning.read_timeout).pool_max_idle_per_host(2);
    // Системная проверка сертификатов на Android требует инициализации из Java.
    #[cfg(target_os = "android")]
    let builder =
        builder.tls_certs_only(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().filter_map(|der| reqwest::Certificate::from_der(der).ok()));
    #[cfg(test)]
    let builder = builder.no_proxy();
    builder.build().map_err(|_| Error::Other("не удалось создать HTTP-клиент".into()))
}

#[derive(Clone)]
pub(crate) struct Cancel(pub watch::Receiver<bool>);

impl Cancel {
    pub fn is_set(&self) -> bool {
        *self.0.borrow()
    }
    pub async fn wait(&mut self) {
        // Отправитель пропал — тоже отмена.
        let _ = self.0.wait_for(|c| *c).await;
    }
}

pub(crate) struct AbortOnDrop<T>(pub JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Без срока от сервиса адрес держим недолго.
const FRESH: Duration = Duration::from_secs(5 * 60);
const REMEMBER: usize = 64;

/// Место под адрес трека. Пока его добывает один, остальные ждут, а не спрашивают ещё раз.
type Slot = Arc<tokio::sync::Mutex<Option<(AudioStream, SystemTime)>>>;

/// Недавние адреса: повтор, «назад» и заранее узнанный следующий трек начинаются без ожидания.
#[derive(Clone, Default)]
pub(crate) struct Addresses(Arc<Mutex<HashMap<MediaId, Slot>>>);

impl Addresses {
    fn slot(&self, id: &MediaId) -> Slot {
        let mut slots = lock(&self.0);
        if slots.len() >= REMEMBER && !slots.contains_key(id) {
            // Занятые сейчас не трогаем.
            let now = SystemTime::now();
            slots.retain(|_, slot| slot.try_lock().map_or(true, |s| s.as_ref().is_some_and(|(_, until)| *until > now)));
            if slots.len() >= REMEMBER {
                slots.retain(|_, slot| Arc::strong_count(slot) > 1);
            }
        }
        slots.entry(id.clone()).or_default().clone()
    }
}

/// Откуда берётся трек: адрес от сервиса и то, что о нём уже известно.
pub(crate) struct Origin {
    id: MediaId,
    resolver: Arc<dyn StreamResolver>,
    /// Адрес добываем в runtime приложения: там живут соединения сервиса.
    app: Handle,
    client: reqwest::Client,
    tuning: Arc<Tuning>,
    stream: Mutex<Option<AudioStream>>,
    addresses: Addresses,
    len: Mutex<Option<u64>>,
    /// Скачанный файл: пока он цел, сеть не нужна.
    local: Mutex<Option<(Local, Arc<Store>)>>,
}

/// Почему поток перестал читаться.
#[derive(Debug, Clone)]
pub(crate) enum Fail {
    /// Новый адрес ведёт на другой файл: открывать трек заново.
    Changed,
    Error(Error),
}

impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        Fail::Error(e)
    }
}

impl Origin {
    pub fn new(
        id: MediaId,
        resolver: Arc<dyn StreamResolver>,
        app: Handle,
        client: reqwest::Client,
        tuning: Arc<Tuning>,
        known: Option<AudioStream>,
        addresses: Addresses,
    ) -> Self {
        Self { id, resolver, app, client, tuning, stream: Mutex::new(known), addresses, len: Mutex::new(None), local: Mutex::new(None) }
    }

    /// Играть с диска, если трек скачан.
    pub fn with_store(self, store: Option<&Arc<Store>>) -> Self {
        *lock(&self.local) = store.and_then(|s| Some((s.file(&self.id)?, s.clone())));
        self
    }

    pub fn local(&self) -> Option<Local> {
        lock(&self.local).as_ref().map(|(l, _)| l.clone())
    }

    /// Скачанный файл не читается: дальше играем из сети, а его скачаем заново.
    pub fn drop_local(&self) {
        if let Some((_, store)) = lock(&self.local).take() {
            store.broken(&self.id);
        }
    }

    pub fn known(&self) -> Option<AudioStream> {
        lock(&self.stream).clone()
    }

    pub fn len(&self) -> Option<u64> {
        *lock(&self.len)
    }

    pub fn set_len(&self, len: Option<u64>) {
        *lock(&self.len) = len;
    }

    /// Забыть длину: после смены файла она другая.
    pub fn reset_len(&self) {
        self.set_len(None);
    }

    /// Адрес больше не работает: забыть его везде.
    async fn forget(&self) {
        let old = lock(&self.stream).take();
        let slot = self.addresses.slot(&self.id);
        let mut saved = slot.lock().await;
        if saved.as_ref().map(|(s, _)| s) == old.as_ref() {
            *saved = None;
        }
    }

    pub async fn stream(&self) -> Result<AudioStream, Error> {
        if let Some(stream) = self.known() {
            return Ok(stream);
        }
        let slot = self.addresses.slot(&self.id);
        let mut saved = slot.lock().await;
        if let Some((stream, _)) = saved.as_ref().filter(|(_, until)| *until > SystemTime::now()) {
            *lock(&self.stream) = Some(stream.clone());
            return Ok(stream.clone());
        }
        let mut retries = self.tuning.backoff.iter();
        loop {
            let (resolver, id) = (self.resolver.clone(), self.id.clone());
            let mut task = AbortOnDrop(self.app.spawn(async move { resolver.resolve(&id).await }));
            let done = tokio::time::timeout(RESOLVE_LIMIT, &mut task.0).await;
            let result = match done {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(Error::Other("сервис не отдал адрес".into())),
                Err(_) => Err(Error::Offline),
            };
            match result {
                Ok(stream) => {
                    *lock(&self.stream) = Some(stream.clone());
                    let until = stream.expires.unwrap_or_else(|| SystemTime::now() + FRESH);
                    *saved = Some((stream.clone(), until));
                    return Ok(stream);
                }
                Err(Error::Offline) => match retries.next() {
                    Some(&pause) => tokio::time::sleep(pause).await,
                    None => return Err(Error::Offline),
                },
                Err(e) => return Err(e),
            }
        }
    }
}

pub(crate) enum Msg {
    Data(Bytes, OwnedSemaphorePermit),
    Eof,
    Fail(Fail),
}

/// `bytes 0-99/1000` → (0, Some(1000)).
fn content_range(value: Option<&header::HeaderValue>) -> Option<(u64, Option<u64>)> {
    let (range, total) = value?.to_str().ok()?.strip_prefix("bytes ")?.split_once('/')?;
    Some((range.split_once('-')?.0.parse().ok()?, total.parse().ok()))
}

/// Качать файл с места `offset`, пока получатель берёт.
pub(crate) async fn fetch(origin: Arc<Origin>, mut offset: u64, mut size: usize, tx: mpsc::UnboundedSender<Msg>, budget: Arc<Semaphore>) {
    let last = match download(&origin, &mut offset, &mut size, &tx, &budget).await {
        Ok(()) => Msg::Eof,
        Err(fail) => Msg::Fail(fail),
    };
    let _ = tx.send(last);
}

async fn download(
    origin: &Origin,
    offset: &mut u64,
    size: &mut usize,
    tx: &mpsc::UnboundedSender<Msg>,
    budget: &Arc<Semaphore>,
) -> Result<(), Fail> {
    let closed = || Fail::Error(Error::Other("чтение прервано".into()));
    let mut attempt = 0;
    let mut refreshed = false;
    loop {
        let len = origin.len();
        if len.is_some_and(|len| *offset >= len) {
            return Ok(());
        }
        let chunk = CHUNKS[(*size).min(CHUNKS.len() - 1)];
        // Место резервируем до запроса: начатый ответ читается без остановок.
        let mut permit = budget.clone().acquire_many_owned(chunk as u32).await.map_err(|_| closed())?;
        let stream = origin.stream().await?;
        let end = len.map_or(*offset + chunk as u64, |len| len.min(*offset + chunk as u64));
        let mut request = origin.client.get(&stream.url).header(header::RANGE, format!("bytes={}-{}", offset, end - 1));
        for (name, value) in &stream.headers {
            request = request.header(name, value);
        }
        let offline = |_: reqwest::Error| Error::Offline;
        let failure = match request.send().await {
            Err(e) if e.is_builder() => {
                return Err(Error::Other("неверный адрес или заголовки потока".into()).into());
            }
            Err(e) => offline(e),
            Ok(mut response) => match response.status() {
                StatusCode::PARTIAL_CONTENT => {
                    let Some((start, total)) = content_range(response.headers().get(header::CONTENT_RANGE)) else {
                        return Err(Error::Other("сервер не назвал диапазон".into()).into());
                    };
                    if start != *offset {
                        return Err(Error::Other("сервер вернул не тот диапазон".into()).into());
                    }
                    if let Some(total) = total {
                        let mut known = lock(&origin.len);
                        if known.is_some_and(|k| k != total) {
                            return Err(Fail::Changed);
                        }
                        *known = Some(total);
                    }
                    refreshed = false;
                    let before = *offset;
                    let mut left = end - *offset;
                    let broken = loop {
                        match response.chunk().await {
                            Ok(Some(mut data)) => {
                                data.truncate(left as usize);
                                if data.is_empty() {
                                    break false;
                                }
                                let n = data.len();
                                let part = permit.split(n).ok_or_else(closed)?;
                                tx.send(Msg::Data(data, part)).map_err(|_| closed())?;
                                *offset += n as u64;
                                left -= n as u64;
                            }
                            Ok(None) => break false,
                            Err(_) => break true,
                        }
                    };
                    if *offset > before {
                        attempt = 0;
                    }
                    if !broken {
                        *size += 1;
                        // Короткий ответ без общей длины — это конец файла.
                        if total.is_none() && left > 0 {
                            return Ok(());
                        }
                        if *offset > before {
                            continue;
                        }
                    }
                    Error::Offline
                }
                StatusCode::OK => {
                    // Сервер не умеет диапазоны: пропускаем начало и читаем всё подряд.
                    drop(permit);
                    let total = response.content_length();
                    if let Some(total) = total {
                        let mut known = lock(&origin.len);
                        if known.is_some_and(|k| k != total) {
                            return Err(Fail::Changed);
                        }
                        *known = Some(total);
                    }
                    let mut skip = *offset;
                    let broken = loop {
                        match response.chunk().await {
                            Ok(Some(mut data)) => {
                                let drop_now = skip.min(data.len() as u64);
                                let _ = data.split_to(drop_now as usize);
                                skip -= drop_now;
                                while !data.is_empty() {
                                    let part = data.split_to(data.len().min(CHUNKS[0]));
                                    let permit = budget.clone().acquire_many_owned(part.len() as u32).await.map_err(|_| closed())?;
                                    *offset += part.len() as u64;
                                    tx.send(Msg::Data(part, permit)).map_err(|_| closed())?;
                                    attempt = 0;
                                }
                            }
                            Ok(None) => break false,
                            Err(_) => break true,
                        }
                    };
                    if !broken && total.is_none_or(|t| *offset >= t) {
                        return Ok(());
                    }
                    Error::Offline
                }
                StatusCode::RANGE_NOT_SATISFIABLE => return Ok(()),
                status @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::GONE) => {
                    if !refreshed {
                        // Адрес протух: берём новый и продолжаем с того же места.
                        refreshed = true;
                        origin.forget().await;
                        continue;
                    }
                    return Err(match status {
                        StatusCode::UNAUTHORIZED => Error::AuthRequired,
                        _ => Error::Unavailable("нет доступа к потоку".into()),
                    }
                    .into());
                }
                StatusCode::TOO_MANY_REQUESTS => {
                    let secs = response.headers().get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()?.parse().ok());
                    let limited = Error::RateLimited { retry_after_secs: secs };
                    if secs.is_some_and(|s| s > 5) {
                        return Err(limited.into());
                    }
                    limited
                }
                status if status.is_server_error() => Error::Other(format!("сервер отвечает ошибкой {}", status.as_u16())),
                status => {
                    return Err(Error::Unavailable(format!("поток не отдаётся ({})", status.as_u16())).into());
                }
            },
        };
        let Some(&pause) = origin.tuning.backoff.get(attempt) else {
            return Err(failure.into());
        };
        attempt += 1;
        tokio::time::sleep(pause).await;
    }
}

struct Feed {
    rx: mpsc::UnboundedReceiver<Msg>,
    task: AbortHandle,
    /// Место в файле, с которого начнётся следующая порция.
    next: u64,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Файл по HTTP как обычный источник для декодера. Читать только из обычного потока, не из async.
pub(crate) struct Remote {
    origin: Arc<Origin>,
    io: Handle,
    cancel: Cancel,
    pos: u64,
    piece: Bytes,
    piece_at: u64,
    permit: Option<OwnedSemaphorePermit>,
    feed: Option<Feed>,
    pub failed: Arc<Mutex<Option<Fail>>>,
}

impl Remote {
    pub fn new(origin: Arc<Origin>, io: Handle, cancel: Cancel) -> Self {
        Self { origin, io, cancel, pos: 0, piece: Bytes::new(), piece_at: 0, permit: None, feed: None, failed: Arc::default() }
    }

    pub fn len(&self) -> Option<u64> {
        self.origin.len()
    }

    /// Получить первую порцию, чтобы узнать длину.
    pub fn prime(&mut self) -> io::Result<()> {
        self.fill().map(|_| ())
    }

    fn fail(&self, fail: Fail) -> io::Error {
        *lock(&self.failed) = Some(fail);
        // Не `UnexpectedEof`: его разборщик mp4 принимает за конец файла.
        io::Error::other("поток оборвался")
    }

    /// Добиться, чтобы байт `pos` был в `piece`. `false` — файл кончился.
    fn fill(&mut self) -> io::Result<bool> {
        loop {
            if lock(&self.failed).is_some() || self.cancel.is_set() {
                return Err(io::Error::other("поток оборвался"));
            }
            if self.pos >= self.piece_at && self.pos - self.piece_at < self.piece.len() as u64 {
                return Ok(true);
            }
            if self.len().is_some_and(|len| self.pos >= len) {
                return Ok(false);
            }
            // Старую порцию отдаём сразу: иначе запрос на крупный кусок ждал бы сам себя.
            self.piece = Bytes::new();
            self.permit = None;
            if !self.feed.as_ref().is_some_and(|f| self.pos >= f.next && self.pos - f.next < SKIP) {
                let size = usize::from(self.feed.is_some());
                self.feed = None;
                let (tx, rx) = mpsc::unbounded_channel();
                let budget = Arc::new(Semaphore::new(BUFFER));
                let task = self.io.spawn(fetch(self.origin.clone(), self.pos, size, tx, budget)).abort_handle();
                self.feed = Some(Feed { rx, task, next: self.pos });
            }
            let Some(feed) = &mut self.feed else { continue };
            let mut cancel = self.cancel.clone();
            let msg = self.io.block_on(async {
                tokio::select! {
                    biased;
                    _ = cancel.wait() => None,
                    msg = feed.rx.recv() => msg,
                }
            });
            match msg {
                Some(Msg::Data(data, permit)) => {
                    self.piece_at = feed.next;
                    feed.next += data.len() as u64;
                    self.piece = data;
                    self.permit = Some(permit);
                }
                Some(Msg::Eof) => {
                    self.feed = None;
                    return Ok(false);
                }
                Some(Msg::Fail(fail)) => return Err(self.fail(fail)),
                None => return Err(self.fail(Fail::Error(Error::Other("чтение прервано".into())))),
            }
        }
    }
}

impl io::Read for Remote {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || !self.fill()? {
            return Ok(0);
        }
        let from = (self.pos - self.piece_at) as usize;
        let n = out.len().min(self.piece.len() - from);
        out[..n].copy_from_slice(&self.piece[from..from + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl io::Seek for Remote {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let target = match to {
            io::SeekFrom::Start(p) => Some(p),
            io::SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            io::SeekFrom::End(d) => self.len().and_then(|len| len.checked_add_signed(d)),
        };
        // Сам запрос уйдёт при следующем чтении.
        self.pos = target.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}
