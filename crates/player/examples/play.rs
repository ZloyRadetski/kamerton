//! Проверка на слух: `cargo run -p kamerton-player --example play -- http://127.0.0.1:8000/a.m4a`.
//! Несколько адресов играют подряд без пауз. Громкость — `VOLUME` от 0 до 1, место старта — `SEEK` в секундах.

use async_trait::async_trait;
use kamerton_core::{Artwork, AudioStream, Engine, EngineEvent, Error, Kind, MediaId, Result, StreamResolver, Track};
use kamerton_player::StreamEngine;
use std::sync::Arc;

/// Идентификатор трека здесь и есть адрес.
struct Direct;

#[async_trait]
impl StreamResolver for Direct {
    async fn resolve(&self, track: &MediaId) -> Result<AudioStream> {
        let url = track.raw.clone();
        let mime = match url.rsplit_once('.').map(|(_, ext)| ext) {
            Some("m4a" | "mp4") => "audio/mp4",
            Some("mp3") => "audio/mpeg",
            Some("flac") => "audio/flac",
            Some("wav") => "audio/wav",
            _ => "",
        };
        Ok(AudioStream { url, headers: vec![], mime: mime.into(), content_length: None, duration_ms: None, expires: None })
    }
}

fn number(name: &str, default: f32) -> f32 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[tokio::main]
async fn main() -> Result<()> {
    let tracks: Vec<Track> = std::env::args()
        .skip(1)
        .map(|url| Track {
            id: MediaId::new("url", Kind::Track, url),
            title: String::new(),
            artists: vec![],
            album: None,
            album_id: None,
            duration_ms: None,
            added_at: None,
            plays: None,
            artwork: Artwork::default(),
            url: None,
        })
        .collect();
    let Some(first) = tracks.first() else {
        return Err(Error::InvalidInput("укажите адрес файла".into()));
    };

    let engine = StreamEngine::new(Arc::new(Direct), None);
    let mut events = engine.events();
    engine.activate().await?;
    engine.set_volume(number("VOLUME", 0.3)).await?;
    engine.load(first, (number("SEEK", 0.0) * 1000.0) as u64, true).await?;
    engine.set_next(tracks.get(1)).await?;

    let mut index = 0;
    while let Ok(event) = events.recv().await {
        match event {
            EngineEvent::Status { playing, buffering, position_ms, duration_ms, .. } => {
                println!("{position_ms} / {duration_ms:?} мс, играет: {playing}, буфер: {buffering}");
            }
            EngineEvent::Advanced { .. } => {
                index += 1;
                println!("следующий трек");
                engine.set_next(tracks.get(index + 1)).await?;
            }
            EngineEvent::VolumeChanged(v) => println!("громкость: {}%", (v * 100.0).round() as u8),
            EngineEvent::Ended { .. } => break,
            EngineEvent::Failed { error, .. } | EngineEvent::EngineFailed(error) => {
                engine.release().await?;
                return Err(error);
            }
        }
    }
    engine.release().await
}
