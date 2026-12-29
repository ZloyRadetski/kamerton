//! Движок без звука: позицию двигают часы.

use async_trait::async_trait;
use kamerton_core::{Engine, EngineEvent, Result, Track};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::broadcast, task::JoinHandle, time::Instant};

#[derive(Default)]
struct Inner {
    track: Option<Track>,
    next: Option<Track>,
    position_ms: u64,
    /// Есть, пока играет.
    since: Option<Instant>,
    ticker: Option<JoinHandle<()>>,
}

impl Inner {
    fn now(&self) -> u64 {
        self.position_ms + self.since.map_or(0, |s| s.elapsed().as_millis() as u64)
    }

    fn status(&self) -> Option<EngineEvent> {
        let track = self.track.as_ref()?;
        Some(EngineEvent::Status {
            track: track.id.clone(),
            playing: self.since.is_some(),
            buffering: false,
            position_ms: self.now(),
            duration_ms: track.duration_ms,
        })
    }

    fn stop_ticker(&mut self) {
        if let Some(ticker) = self.ticker.take() {
            ticker.abort();
        }
    }
}

pub struct SilentEngine {
    inner: Arc<Mutex<Inner>>,
    events: broadcast::Sender<EngineEvent>,
}

impl SilentEngine {
    pub fn new() -> Self {
        Self { inner: Arc::default(), events: broadcast::channel(32).0 }
    }

    fn change(&self, edit: impl FnOnce(&mut Inner)) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.stop_ticker();
        edit(&mut inner);
        if let Some(status) = inner.status() {
            let _ = self.events.send(status);
        }
        if inner.since.is_some() {
            inner.ticker = Some(tokio::spawn(tick(self.inner.clone(), self.events.clone())));
        }
        Ok(())
    }
}

/// Раз в секунду сообщает позицию и замечает конец трека. Живёт, только пока играет.
async fn tick(inner: Arc<Mutex<Inner>>, events: broadcast::Sender<EngineEvent>) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut inner = inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(track) = inner.track.clone() else {
            return;
        };
        if inner.since.is_none() {
            return;
        }
        if track.duration_ms.is_some_and(|d| inner.now() >= d) {
            inner.position_ms = 0;
            if let Some(next) = inner.next.take() {
                inner.since = Some(Instant::now());
                let _ = events.send(EngineEvent::Advanced { from: track.id, to: next.id.clone() });
                inner.track = Some(next);
            } else {
                inner.since = None;
                let _ = events.send(EngineEvent::Ended { track: track.id });
                return;
            }
        }
        if let Some(status) = inner.status() {
            let _ = events.send(status);
        }
    }
}

#[async_trait]
impl Engine for SilentEngine {
    async fn activate(&self) -> Result<()> {
        Ok(())
    }

    async fn release(&self) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.stop_ticker();
        *inner = Inner::default();
        Ok(())
    }

    async fn load(&self, track: &Track, position_ms: u64, play: bool) -> Result<()> {
        self.change(|i| {
            i.track = Some(track.clone());
            i.next = None;
            i.position_ms = position_ms;
            i.since = play.then(Instant::now);
        })
    }

    async fn set_next(&self, track: Option<&Track>) -> Result<()> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).next = track.cloned();
        Ok(())
    }

    async fn play(&self) -> Result<()> {
        self.change(|i| {
            i.position_ms = i.now();
            i.since = Some(Instant::now());
        })
    }

    async fn pause(&self) -> Result<()> {
        self.change(|i| {
            i.position_ms = i.now();
            i.since = None;
        })
    }

    async fn seek(&self, position_ms: u64) -> Result<()> {
        self.change(|i| {
            i.position_ms = position_ms;
            i.since = i.since.map(|_| Instant::now());
        })
    }

    async fn set_volume(&self, _volume: f32) -> Result<()> {
        Ok(())
    }

    fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }
}
