//! Загрузка треков на диск. Каждый кусок сразу пишется в файл, целиком трек в памяти не держится.

use crate::http::{self, AbortOnDrop, Addresses, BUFFER, Fail, Msg, Origin, Tuning, fetch};
use kamerton_core::{
    Error, StreamResolver,
    downloads::{Flow, Halt, Job, Outcome, Store},
};
use std::{
    io::{self, ErrorKind},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    fs::{self, File, OpenOptions},
    io::AsyncWriteExt,
    runtime::Handle,
    sync::{Semaphore, mpsc},
    task::JoinSet,
    time::sleep,
};

/// Отчитываемся о ходе не чаще, чем раз в столько байт.
const REPORT: u64 = 128 * 1024;
const COVER_MAX: usize = 4 * 1024 * 1024;

/// Качать всё, что попросят у `store`, пока жив runtime. Звать внутри tokio.
pub fn download_in_background(store: Arc<Store>, resolver: Arc<dyn StreamResolver>) {
    spawn(store, resolver, Tuning::default(), Duration::from_secs(1));
}

/// То же, но с уже готовым HTTP-клиентом (например `StreamEngine::media_client`), чтобы не дублировать TLS-хранилище.
pub fn download_in_background_with_client(store: Arc<Store>, resolver: Arc<dyn StreamResolver>, client: reqwest::Client) {
    spawn_with_client(store, resolver, client, Tuning::default(), Duration::from_secs(1));
}

/// `pause` — передышка перед каждым треком, чтобы не частить запросами.
pub(crate) fn spawn(store: Arc<Store>, resolver: Arc<dyn StreamResolver>, tuning: Tuning, pause: Duration) {
    let client = match http::client(&tuning) {
        Ok(client) => client,
        Err(error) => {
            tracing::error!(%error, "загрузки не работают");
            return;
        }
    };
    spawn_with_client(store, resolver, client, tuning, pause);
}

fn spawn_with_client(store: Arc<Store>, resolver: Arc<dyn StreamResolver>, client: reqwest::Client, tuning: Tuning, pause: Duration) {
    let app = Handle::current();
    let worker = Arc::new(Worker { store, resolver, client, tuning: Arc::new(tuning), app, pause, offline: AtomicU32::new(0) });
    tokio::spawn(worker.run());
}

struct Worker {
    store: Arc<Store>,
    resolver: Arc<dyn StreamResolver>,
    client: reqwest::Client,
    tuning: Arc<Tuning>,
    app: Handle,
    pause: Duration,
    /// Сколько раз подряд не было сети.
    offline: AtomicU32,
}

enum Stop {
    /// Остановили или удалили.
    Paused,
    Disk(io::Error),
    Net(Fail),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Stop::Disk(error)
    }
}

impl Worker {
    async fn run(self: Arc<Self>) {
        let mut changed = self.store.subscribe();
        let mut tasks = JoinSet::new();
        loop {
            changed.mark_unchanged();
            while let Some(job) = self.store.claim() {
                let worker = self.clone();
                tasks.spawn(async move { worker.one(job).await });
            }
            let poll = !tasks.is_empty() || self.store.needs_poll();
            tokio::select! {
                Some(_) = tasks.join_next() => {}
                // О ходе загрузки сообщают часто, просыпаться на каждое не нужно.
                res = changed.changed() => {
                    if res.is_err() {
                        break;
                    }
                    sleep(Duration::from_millis(200)).await;
                }
                _ = sleep(Duration::from_secs(3)), if poll => {}
            }
            if self.store.is_dirty() {
                let store = self.store.clone();
                let _ = tokio::task::spawn_blocking(move || store.flush(false)).await;
            }
        }
    }

    async fn one(&self, job: Job) {
        sleep(self.pause).await;
        let id = &job.track.id;
        if let Some((url, path)) = &job.cover {
            // Без обложки обойдёмся, ошибка не важна.
            let _ = self.cover(url, path, &job.part).await;
        }
        let origin = Arc::new(Origin::new(
            id.clone(),
            self.resolver.clone(),
            self.app.clone(),
            self.client.clone(),
            self.tuning.clone(),
            None,
            Addresses::default(),
        ));
        origin.set_len(job.len);
        let mut result = self.save(&job, &origin).await;
        if matches!(result, Err(Stop::Net(Fail::Changed))) {
            // У сервиса теперь другой файл: старое начало к нему не подходит.
            let _ = fs::remove_file(&job.part).await;
            self.store.restart(id);
            origin.reset_len();
            result = self.save(&job, &origin).await;
        }
        let outcome = match result {
            Ok(()) => {
                self.offline.store(0, Relaxed);
                Outcome::Done
            }
            Err(stop) => self.give_up(stop),
        };
        let (mime, duration) = origin.known().map_or_else(Default::default, |s| (s.mime, s.duration_ms));
        let (store, id) = (self.store.clone(), id.clone());
        let _ = tokio::task::spawn_blocking(move || store.release(&id, outcome, &mime, duration)).await;
    }

    fn give_up(&self, stop: Stop) -> Outcome {
        let minute = Duration::from_secs(60);
        let (halt, pause) = match stop {
            Stop::Paused => return Outcome::Again,
            Stop::Disk(e) if matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded | ErrorKind::FileTooLarge) => {
                (Halt::DiskFull, None)
            }
            Stop::Disk(e) if e.kind() == ErrorKind::NotFound => (Halt::Folder, None),
            Stop::Net(Fail::Error(Error::Offline)) => {
                let times = self.offline.fetch_add(1, Relaxed).min(3);
                (Halt::Offline, Some(Duration::from_secs(15) * 2u32.pow(times)))
            }
            Stop::Net(Fail::Error(Error::RateLimited { retry_after_secs })) => {
                (Halt::RateLimited, Some(Duration::from_secs(retry_after_secs.unwrap_or(0)).clamp(minute * 2, minute * 60)))
            }
            Stop::Net(Fail::Error(Error::AuthRequired)) => (Halt::SignedOut, Some(minute * 5)),
            Stop::Net(Fail::Error(error)) => {
                tracing::warn!(%error, "трек не скачался");
                return Outcome::Failed;
            }
            Stop::Net(Fail::Changed) => return Outcome::Failed,
            Stop::Disk(error) => {
                tracing::warn!(%error, "трек не записался");
                return Outcome::Failed;
            }
        };
        self.store.halt(halt, pause);
        Outcome::Again
    }

    /// Дописать недокачанный файл до конца.
    async fn save(&self, job: &Job, origin: &Arc<Origin>) -> Result<(), Stop> {
        let mut file = OpenOptions::new().create(true).append(true).open(&job.part).await?;
        let mut got = file.metadata().await?.len();
        // Начало без известной длины проверить нечем.
        if got > 0 && origin.len().is_none_or(|len| got > len) {
            file.set_len(0).await?;
            got = 0;
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let budget = Arc::new(Semaphore::new(BUFFER));
        let _task = AbortOnDrop(tokio::spawn(fetch(origin.clone(), got, 1, tx, budget)));
        let mut reported = None;
        loop {
            // Место в буфере освобождается после записи: сеть не обгоняет диск.
            let _permit = match rx.recv().await {
                Some(Msg::Data(data, permit)) => {
                    file.write_all(&data).await?;
                    got += data.len() as u64;
                    permit
                }
                Some(Msg::Eof) => break,
                Some(Msg::Fail(fail)) => {
                    let _ = file.flush().await;
                    return Err(Stop::Net(fail));
                }
                None => return Err(Stop::Net(Fail::Error(Error::Other("загрузка прервана".into())))),
            };
            if reported.is_some_and(|at| got < at + REPORT) {
                continue;
            }
            reported = Some(got);
            loop {
                match self.store.progress(&job.track.id, got, origin.len()) {
                    Flow::Go => break,
                    Flow::Wait => sleep(Duration::from_millis(300)).await,
                    Flow::Stop => {
                        file.flush().await?;
                        return Err(Stop::Paused);
                    }
                }
            }
        }
        file.flush().await?;
        file.sync_all().await?;
        if got == 0 || origin.len().is_some_and(|len| len != got) {
            return Err(Stop::Net(Fail::Error(Error::Other("файл пришёл не целиком".into()))));
        }
        match self.store.progress(&job.track.id, got, Some(got)) {
            Flow::Stop if self.store.status(&job.track.id).is_none() => Err(Stop::Paused),
            _ => Ok(()),
        }
    }

    async fn cover(&self, url: &str, path: &Path, part: &Path) -> Option<()> {
        if !url.starts_with("http") {
            return None;
        }
        let mut response = self.client.get(url).send().await.ok()?.error_for_status().ok()?;
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            data.extend_from_slice(&chunk);
            if data.len() > COVER_MAX {
                return None;
            }
        }
        let temp = part.with_extension("cover");
        let mut file = File::create(&temp).await.ok()?;
        let written = async {
            file.write_all(&data).await?;
            file.flush().await
        };
        if written.await.is_err() {
            let _ = fs::remove_file(&temp).await;
            return None;
        }
        fs::rename(temp, path).await.ok()
    }
}
