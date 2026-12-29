//! Очередь запросов к сервису: не больше нескольких сразу, одинаковые идут один раз,
//! а после «слишком часто» все ждут, а не стучатся дальше.

use crate::{Error, Result};
use std::{
    collections::HashMap,
    hash::Hash,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, OnceCell, Semaphore, SemaphorePermit},
    task::JoinSet,
    time::Instant,
};

/// Сколько запросов идёт одновременно.
pub const AT_ONCE: usize = 4;
/// Сколько из них могут занять фоновые: остальное всегда свободно для того, чего ждёт человек.
pub const BACKGROUND: usize = 2;

tokio::task_local! {
    static QUIET: bool;
}

/// Запросы внутри `work` никто не ждёт: они уступают место остальным.
pub async fn background<F: Future>(work: F) -> F::Output {
    QUIET.scope(true, work).await
}

fn is_background() -> bool {
    QUIET.try_with(|q| *q).unwrap_or(false)
}

/// Несколько задач разом. Фоновость передаётся внутрь, ответы приходят в порядке запуска.
pub struct Group<T>(JoinSet<(usize, T)>);

impl<T: Send + 'static> Default for Group<T> {
    fn default() -> Self {
        Self(JoinSet::new())
    }
}

impl<T: Send + 'static> Group<T> {
    pub fn spawn(&mut self, work: impl Future<Output = T> + Send + 'static) {
        let (at, quiet) = (self.0.len(), is_background());
        self.0.spawn(QUIET.scope(quiet, async move { (at, work.await) }));
    }

    /// Дождаться всех. Упавшая задача не отбрасывает остальные.
    pub async fn all(mut self) -> Vec<T> {
        let mut done = Vec::new();
        while let Some(result) = self.0.join_next().await {
            done.extend(result.ok());
        }
        done.sort_by_key(|(at, _)| *at);
        done.into_iter().map(|(_, value)| value).collect()
    }
}

struct Flight<T> {
    answer: OnceCell<Result<T>>,
    /// К фоновому запросу присоединился человек: дальше ждать в фоновой очереди незачем.
    urgent: Notify,
}

pub struct Gate<K, T> {
    all: Semaphore,
    quiet: Semaphore,
    flights: Mutex<HashMap<K, Weak<Flight<T>>>>,
    paused: Mutex<Option<Instant>>,
    failures: AtomicU64,
}

impl<K: Eq + Hash, T: Clone> Default for Gate<K, T> {
    fn default() -> Self {
        Self {
            all: Semaphore::new(AT_ONCE),
            quiet: Semaphore::new(BACKGROUND),
            flights: Mutex::default(),
            paused: Mutex::default(),
            failures: AtomicU64::new(0),
        }
    }
}

impl<K: Eq + Hash, T: Clone> Gate<K, T> {
    /// Выполнить запрос в свою очередь. С ключом одинаковые одновременные запросы получают один ответ;
    /// если тот, кто его ждал первым, передумал, запрос доводит следующий.
    pub async fn run(&self, key: Option<K>, work: impl Future<Output = Result<T>>) -> Result<T> {
        let Some(key) = key else { return self.turn(None, work).await };
        let flight = {
            let mut flights = lock(&self.flights);
            flights.retain(|_, f| f.strong_count() > 0);
            // Готовый ответ не переиспользуем: это не кэш.
            let running = flights.get(&key).and_then(Weak::upgrade).filter(|f| f.answer.get().is_none());
            running.unwrap_or_else(|| {
                let new = Arc::new(Flight { answer: OnceCell::new(), urgent: Notify::new() });
                flights.insert(key, Arc::downgrade(&new));
                new
            })
        };
        if !is_background() {
            flight.urgent.notify_one();
        }
        flight.answer.get_or_init(|| self.turn(Some(&flight.urgent), work)).await.clone()
    }

    async fn turn(&self, urgent: Option<&Notify>, work: impl Future<Output = Result<T>>) -> Result<T> {
        let _place = self.place(urgent).await;
        // Пока стояли в очереди, сервис мог попросить подождать.
        let result = match self.pause_left() {
            Some(left) => Err(Error::RateLimited { retry_after_secs: Some(left) }),
            None => work.await,
        };
        if matches!(result, Err(Error::Offline | Error::RateLimited { .. })) {
            self.failed();
        }
        result
    }

    async fn place(&self, urgent: Option<&Notify>) -> (Option<SemaphorePermit<'_>>, Option<SemaphorePermit<'_>>) {
        // Семафоры не закрываются, поэтому `ok` ничего не прячет.
        let quiet = match (is_background(), urgent) {
            (false, _) => None,
            (true, None) => self.quiet.acquire().await.ok(),
            (true, Some(urgent)) => tokio::select! {
                place = self.quiet.acquire() => place.ok(),
                _ = urgent.notified() => None,
            },
        };
        (quiet, self.all.acquire().await.ok())
    }

    /// Не слать запросы столько времени.
    pub fn pause(&self, wait: Duration) {
        *lock(&self.paused) = Some(Instant::now() + wait);
    }

    pub fn resume(&self) {
        *lock(&self.paused) = None;
    }

    /// Сколько секунд ещё ждать.
    pub fn pause_left(&self) -> Option<u64> {
        let left = lock(&self.paused).as_ref()?.saturating_duration_since(Instant::now());
        (!left.is_zero()).then(|| left.as_secs().max(1))
    }

    /// Забыть идущие запросы: после смены аккаунта их ответы новым запросам не подходят.
    pub fn forget(&self) {
        lock(&self.flights).clear();
    }

    /// Запрос не удался из-за сети, лимита или сбоя сервиса.
    pub fn failed(&self) {
        self.failures.fetch_add(1, Ordering::Relaxed);
    }

    pub fn failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    type Test = Gate<&'static str, u32>;

    /// Считает, сколько запросов было и сколько шло одновременно.
    #[derive(Default)]
    struct Load {
        now: AtomicUsize,
        peak: AtomicUsize,
        total: AtomicUsize,
    }

    impl Load {
        async fn work(&self) -> Result<u32> {
            let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(10)).await;
            self.now.fetch_sub(1, Ordering::SeqCst);
            Ok(self.total.fetch_add(1, Ordering::SeqCst) as u32)
        }
    }

    fn start(gate: &Arc<Test>, load: &Arc<Load>, quiet: bool, key: Option<&'static str>) -> tokio::task::JoinHandle<Result<u32>> {
        let (gate, load) = (gate.clone(), load.clone());
        tokio::spawn(QUIET.scope(quiet, async move { gate.run(key, load.work()).await }))
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_few_requests_run_at_once() {
        for (quiet, limit) in [(false, AT_ONCE), (true, BACKGROUND)] {
            let (gate, load) = (Arc::new(Test::default()), Arc::new(Load::default()));
            let tasks: Vec<_> = (0..12).map(|_| start(&gate, &load, quiet, None)).collect();
            for task in tasks {
                task.await.unwrap().unwrap();
            }
            assert_eq!((load.peak.load(Ordering::SeqCst), load.total.load(Ordering::SeqCst)), (limit, 12));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn person_does_not_wait_for_background() {
        let (gate, load) = (Arc::new(Test::default()), Arc::new(Load::default()));
        let mut quiet: Vec<_> = (0..10).map(|_| start(&gate, &load, true, None)).collect();
        // Этот стоит последним в фоновой очереди, но его начал ждать человек.
        quiet.push(start(&gate, &load, true, Some("a")));
        tokio::time::sleep(Duration::from_millis(1)).await;
        let began = Instant::now();
        start(&gate, &load, false, Some("a")).await.unwrap().unwrap();
        assert!(began.elapsed() <= Duration::from_millis(12), "{:?}", began.elapsed());
        for task in quiet {
            task.await.unwrap().unwrap();
        }
        assert_eq!(load.total.load(Ordering::SeqCst), 11, "общий запрос ушёл один раз");
    }

    #[tokio::test(start_paused = true)]
    async fn same_requests_share_one_answer() {
        let (gate, load) = (Arc::new(Test::default()), Arc::new(Load::default()));
        let tasks: Vec<_> = (0..5).map(|_| start(&gate, &load, false, Some("a"))).collect();
        for task in tasks {
            assert_eq!(task.await.unwrap(), Ok(0));
        }
        // Готовый ответ — не кэш: следующий запрос настоящий.
        assert_eq!(start(&gate, &load, false, Some("a")).await.unwrap(), Ok(1));
    }

    #[tokio::test(start_paused = true)]
    async fn dropped_request_is_finished_by_the_next_one() {
        let (gate, load) = (Arc::new(Test::default()), Arc::new(Load::default()));
        let first = start(&gate, &load, false, Some("a"));
        tokio::time::sleep(Duration::from_millis(1)).await;
        let second = start(&gate, &load, false, Some("a"));
        tokio::time::sleep(Duration::from_millis(1)).await;
        first.abort();
        assert_eq!(second.await.unwrap(), Ok(0));
    }

    #[tokio::test(start_paused = true)]
    async fn queue_stops_when_asked_to_wait() {
        let gate = Arc::new(Test::default());
        let sent = Arc::new(AtomicUsize::new(0));
        let mut group = Group::default();
        for _ in 0..12 {
            let (gate, sent) = (gate.clone(), sent.clone());
            group.spawn(async move {
                let work = async {
                    sent.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    gate.pause(Duration::from_secs(7));
                    Err(Error::RateLimited { retry_after_secs: Some(7) })
                };
                gate.run(None, work).await
            });
        }
        assert!(group.all().await.iter().all(|r| matches!(r, Err(Error::RateLimited { .. }))));
        assert_eq!(sent.load(Ordering::SeqCst), AT_ONCE, "остальные из очереди не ушли");
        assert_eq!(gate.failures(), 12);
        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(gate.run(None, async { Ok(1) }).await, Ok(1));
    }

    #[tokio::test]
    async fn group_keeps_order_and_survives_a_panic() {
        let mut group = Group::default();
        for i in 0..4u64 {
            group.spawn(async move {
                tokio::time::sleep(Duration::from_millis(8 - i)).await;
                assert_ne!(i, 1, "проверка: эта задача падает нарочно");
                i
            });
        }
        assert_eq!(group.all().await, [0, 2, 3]);
    }
}
