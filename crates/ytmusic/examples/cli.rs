//! Проверка без интерфейса, всегда анонимно:
//! `cargo run -p kamerton-ytmusic --example cli -- search <запрос> | open <id> | stream <id трека> | lyrics <id трека>… | clip <исполнитель> <название> <id трека>`

use kamerton_core::{ArtistRef, Error, Kind, MediaId, MemorySecrets, Service, StreamResolver, Track};
use kamerton_ytmusic::YtMusic;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(error) = run(&args).await {
        eprintln!("ошибка: {error}");
        std::process::exit(1);
    }
}

fn id(kind: Kind, raw: &str) -> MediaId {
    MediaId::new("ytmusic", kind, raw)
}

/// Вид страницы по началу идентификатора.
fn page_id(raw: &str) -> MediaId {
    if raw.starts_with("MPRE") {
        id(Kind::Album, raw)
    } else if raw.starts_with("UC") {
        id(Kind::Artist, raw)
    } else {
        id(Kind::Playlist, raw.trim_start_matches("VL"))
    }
}

fn blank(raw: &str) -> Track {
    Track {
        id: id(Kind::Track, raw),
        title: String::new(),
        artists: Vec::new(),
        album: None,
        album_id: None,
        duration_ms: None,
        added_at: None,
        plays: None,
        artwork: Default::default(),
        url: None,
    }
}

fn line(track: &Track) {
    let artists: Vec<&str> = track.artists.iter().map(|a| a.name.as_str()).collect();
    let seconds = track.duration_ms.unwrap_or(0) / 1000;
    println!("  {}  {} — {}  {}:{:02}", track.id.raw, artists.join(", "), track.title, seconds / 60, seconds % 60);
}

async fn run(args: &[String]) -> Result<(), Error> {
    let service = YtMusic::new(Arc::new(MemorySecrets::default()), None)?;
    match args {
        [command, rest @ ..] if command == "search" && !rest.is_empty() => {
            let found = service.search(&rest.join(" ")).await?;
            println!("Треки:");
            found.tracks.iter().for_each(line);
            println!("Остальное:");
            for c in found.collections {
                println!("  {:?}  {}  {} ({})", c.id.kind, c.id.raw, c.title, c.subtitle);
            }
        }
        [command, raw] if command == "open" => {
            let page = service.open(&page_id(raw)).await?;
            println!("{} — {} [{:?}]", page.info.title, page.info.subtitle, page.info.track_count);
            page.tracks.iter().for_each(line);
            if page.next.is_some() {
                println!("  … есть продолжение");
            }
            for shelf in page.shelves {
                println!("{}:", shelf.title);
                for c in shelf.items {
                    println!("  {:?}  {}  {}", c.id.kind, c.id.raw, c.title);
                }
            }
        }
        [command, raw] if command == "stream" => {
            let stream = service.resolve(&id(Kind::Track, raw)).await?;
            println!("тип: {}", stream.mime);
            println!("размер: {}", stream.content_length.map_or("неизвестен".into(), |n| format!("{n} байт")));
            // Начало и хвост: без защитного токена отказ приходит как раз на дальних кусках.
            let http = reqwest::Client::new();
            let mut pieces = vec![(0, 256 * 1024 - 1)];
            if let Some(length) = stream.content_length.filter(|l| *l > 512 * 1024) {
                pieces.push((length - 64 * 1024, length - 1));
            }
            for (from, to) in pieces {
                let mut request = http.get(&stream.url).header("Range", format!("bytes={from}-{to}"));
                for (name, value) in &stream.headers {
                    request = request.header(name, value);
                }
                // Подробности ошибки не печатаем: в них адрес.
                let response = request.send().await.map_err(|_| Error::Offline)?;
                let status = response.status().as_u16();
                let got = response.bytes().await.map_err(|_| Error::Offline)?.len() as u64;
                let ok = status == 206 && got == to - from + 1;
                println!("байты {from}-{to}: {status}, получено {got} — {}", if ok { "скачивается" } else { "НЕ скачивается" });
            }
        }
        [command, artist, title, raw] if command == "clip" => {
            let track = Track { title: title.clone(), artists: vec![ArtistRef { name: artist.clone(), id: None }], ..blank(raw) };
            match service.clip(&track, 480).await? {
                Some(clip) => {
                    println!("{clip:?}, кусков: {}", clip.segments.len());
                    // Адрес личный, поэтому печатаем его только по просьбе.
                    if std::env::var_os("SHOW_URL").is_some() {
                        println!("{}\n{}", clip.url, clip.headers.iter().map(|(k, v)| format!("{k}: {v}")).collect::<String>());
                    }
                }
                None => println!("клипа нет"),
            }
        }
        [command, raws @ ..] if command == "lyrics" && !raws.is_empty() => {
            for raw in raws {
                match service.lyrics(&blank(raw)).await {
                    Ok(Some(l)) => {
                        let timed = l.lines.iter().filter(|line| line.at_ms.is_some()).count();
                        println!("{raw}: строк {}, со временем {timed}, источник {}", l.lines.len(), l.source);
                    }
                    Ok(None) => println!("{raw}: текста нет"),
                    Err(error) => println!("{raw}: ошибка: {error}"),
                }
            }
        }
        _ => println!("search <запрос> | open <id> | stream <id трека> | lyrics <id трека>… | clip <исполнитель> <название> <id трека>"),
    }
    Ok(())
}
