//! Настоящие запросы к YouTube, анонимно. Запускать вручную и не часто:
//! `cargo test -p kamerton-ytmusic --test live -- --ignored --test-threads=1`

use kamerton_core::{Kind, MediaId, MemorySecrets, Service, StreamResolver};
use kamerton_ytmusic::YtMusic;
use std::sync::Arc;

fn service() -> Arc<YtMusic> {
    YtMusic::new(Arc::new(MemorySecrets::default()), None).unwrap()
}

/// Random Access Memories.
const ALBUM: &str = "MPREb_K8qWMWVqXGi";
/// Get Lucky.
const TRACK: &str = "4D7u5KF7SP8";

#[tokio::test]
#[ignore = "ходит в YouTube"]
async fn search() {
    let found = service().search("daft punk get lucky").await.unwrap();
    assert!(found.tracks.iter().any(|t| t.title.contains("Get Lucky") && t.duration_ms.is_some()));
    assert!(found.collections.iter().any(|c| c.id.kind == Kind::Artist));
}

#[tokio::test]
#[ignore = "ходит в YouTube"]
async fn open_album() {
    let page = service().open(&MediaId::new("ytmusic", Kind::Album, ALBUM)).await.unwrap();
    assert_eq!(page.info.title, "Random Access Memories");
    assert_eq!(page.tracks.len(), 13);
}

#[tokio::test]
#[ignore = "ходит в YouTube"]
async fn resolve_and_download_whole_track() {
    let stream = service().resolve(&MediaId::new("ytmusic", Kind::Track, TRACK)).await.unwrap();
    assert!(stream.mime.starts_with("audio/mp4"), "{}", stream.mime);
    let length = stream.content_length.unwrap();
    let http = reqwest::Client::new();
    // Кусками, как плеер: без защитного токена YouTube обрывает трек после первого мегабайта.
    let mut at = 0;
    while at < length {
        let end = (at + 512 * 1024).min(length);
        let mut request = http.get(&stream.url).header("Range", format!("bytes={at}-{}", end - 1));
        for (name, value) in &stream.headers {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(reqwest::Error::without_url).unwrap();
        assert_eq!(response.status().as_u16(), 206, "байт {at} из {length}");
        assert_eq!(response.bytes().await.map_err(reqwest::Error::without_url).unwrap().len() as u64, end - at);
        at = end;
    }
}
