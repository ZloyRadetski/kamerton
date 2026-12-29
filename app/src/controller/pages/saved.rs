//! Страницы на диске: после перезапуска открываются так же сразу, как из памяти.

use super::{Body, Key, What};
use crate::disk::Folder;
use kamerton_core::MediaId;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::JoinHandle,
    time::{Duration, SystemTime},
};

/// Меняем, когда у страниц меняется смысл полей: старые файлы станут не нужны.
const VERSION: u32 = 1;
const LIMIT: u64 = 40 * 1024 * 1024;
/// Длинный плейлист растёт порциями: пишем не каждую, а раз за это время.
const CALM: Duration = Duration::from_millis(500);

#[derive(Serialize, Deserialize)]
struct Page<K, B> {
    version: u32,
    key: K,
    at: SystemTime,
    partial: bool,
    body: B,
}

#[derive(Clone)]
struct Job {
    key: Key,
    at: SystemTime,
    partial: bool,
    body: Arc<Body>,
}

#[derive(Default)]
struct Queue {
    jobs: HashMap<String, Job>,
    closed: bool,
}

struct Shared {
    folder: Folder,
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Записывает страницы, пока программа не закроется. Оставшиеся в очереди дописывает.
    fn work(&self) {
        loop {
            let mut queue = self.queue();
            while queue.jobs.is_empty() && !queue.closed {
                queue = self.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
            if !queue.closed {
                queue = self.wake.wait_timeout_while(queue, CALM, |q| !q.closed).unwrap_or_else(|e| e.into_inner()).0;
            }
            let jobs: Vec<(String, Job)> = queue.jobs.iter().map(|(n, j)| (n.clone(), j.clone())).collect();
            if jobs.is_empty() && queue.closed {
                return;
            }
            drop(queue);
            for (name, job) in jobs {
                let page = Page { version: VERSION, key: &job.key, at: job.at, partial: job.partial, body: &*job.body };
                let bytes = serde_json::to_vec(&page).unwrap_or_default();
                // Пока писали, страницу могли забыть или заменить: тогда этот файл не нужен.
                let current = || {
                    let mut queue = self.queue();
                    let same = queue.jobs.get(&name).is_some_and(|j| Arc::ptr_eq(&j.body, &job.body));
                    if same {
                        queue.jobs.remove(&name);
                    }
                    same
                };
                self.folder.write(&name, &bytes, current);
                // Диск не принял файл (нет места или прав): не пытаемся бесконечно.
                current();
            }
        }
    }
}

pub(super) struct Saved {
    shared: Arc<Shared>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

fn hash(value: &impl Hash) -> String {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Сервис и страница видны в имени, чтобы забывать их, не читая файлы.
fn name(key: &Key) -> String {
    format!("{}-{}-{}.json", key.service, hash(&key.account), hash(&key.what))
}

impl Saved {
    pub fn new(dir: PathBuf) -> Self {
        let shared = Arc::new(Shared { folder: Folder::new(dir, LIMIT), queue: Mutex::default(), wake: Condvar::new() });
        let worker = shared.clone();
        let writer = std::thread::Builder::new().name("pages".into()).spawn(move || worker.work()).ok();
        Self { shared, writer: Mutex::new(writer) }
    }

    pub fn load(&self, key: &Key) -> Option<(Body, SystemTime, bool)> {
        // Историю поиска на диске не держим.
        if matches!(key.what, What::Search(_)) {
            return None;
        }
        let bytes = self.shared.folder.read(&name(key))?;
        let page: Page<Key, Body> = serde_json::from_slice(&bytes).ok()?;
        (page.version == VERSION && page.key == *key).then_some((page.body, page.at, page.partial))
    }

    pub fn store(&self, key: &Key, body: Arc<Body>, at: SystemTime, partial: bool) {
        if matches!(key.what, What::Search(_)) {
            return;
        }
        let mut queue = self.shared.queue();
        if !queue.closed {
            queue.jobs.insert(name(key), Job { key: key.clone(), at, partial, body });
            self.shared.wake.notify_all();
        }
    }

    fn forget(&self, gone: impl Fn(&str) -> bool) {
        // Сначала очередь: то, что уже пишется, увидит это и не сохранится.
        self.shared.queue().jobs.retain(|name, _| !gone(name));
        self.shared.folder.remove_where(gone);
    }

    pub fn forget_collection(&self, id: &MediaId) {
        let end = format!("-{}.json", hash(&What::Collection(id.clone())));
        self.forget(|name| name.ends_with(&end));
    }

    pub fn forget_service(&self, service: &str) {
        let start = format!("{service}-");
        self.forget(|name| name.starts_with(&start));
    }

    /// Дописать всё, что ждёт. Больше ничего не принимает.
    pub fn close(&self) {
        self.shared.queue().closed = true;
        self.shared.wake.notify_all();
        if let Some(writer) = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = writer.join();
        }
    }
}

impl Drop for Saved {
    fn drop(&mut self) {
        self.close();
    }
}
