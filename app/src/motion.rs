//! Анимированные обложки альбомов из открытого каталога Apple Music.
//! Наружу уходят только название, исполнитель и альбом. Ролик скачивается целиком и хранится на диске.

use crate::{
    controller::film::MotionFinder,
    disk::Folder,
    lyrics::{clean_title, client, plain, versions},
    video::Moving,
};
use kamerton_core::{Error, Result, Track};
use reqwest::Url;
use serde::Deserialize;
use std::{
    collections::{HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

const SEARCH: &str = "https://itunes.apple.com/search";
const LIMIT: u64 = 200 * 1024 * 1024;
/// Ролик длится секунд двадцать; больше этого — уже не обложка.
const LARGEST: usize = 40 * 1024 * 1024;
const PAGE: usize = 8 * 1024 * 1024;
const RATES: [u32; 4] = [30, 24, 25, 60];

static SAVED: OnceLock<Folder> = OnceLock::new();

/// Забыть скачанное: по нему видно, что человек слушал.
pub fn forget_saved() {
    if let Some(folder) = SAVED.get() {
        folder.remove_where(|_| true);
    }
}

pub fn finder(dir: PathBuf) -> Option<MotionFinder> {
    let client = client()?;
    let folder = SAVED.get_or_init(|| Folder::new(dir, LIMIT));
    // Альбомы без ролика: до перезапуска о них больше не спрашиваем.
    let missing: Arc<Mutex<HashSet<u64>>> = Arc::default();
    Some(Arc::new(move |track, side| {
        let (client, missing) = (client.clone(), missing.clone());
        Box::pin(async move {
            let Some(key) = key(&track) else { return Ok(None) };
            if missing.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
                return Ok(None);
            }
            if let Some(ready) = saved(folder, key, side) {
                return Ok(Some(ready));
            }
            let Some(address) = album(&client, &track).await? else {
                missing.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
                return Ok(None);
            };
            download(&client, folder, key, side, address).await
        })
    }))
}

fn key(track: &Track) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    plain(&track.artists.first()?.name).hash(&mut hasher);
    plain(track.album.as_deref().unwrap_or(&track.title)).hash(&mut hasher);
    Some(hasher.finish())
}

fn name(key: u64, side: u32, fps: u32) -> String {
    format!("{key:016x}-{side}-{fps}.mp4")
}

fn saved(folder: &Folder, key: u64, side: u32) -> Option<Moving> {
    RATES.into_iter().find_map(|fps| folder.find(&name(key, side, fps)).map(|file| Moving::Cover { file, side, fps }))
}

fn broken() -> Error {
    Error::ServiceChanged("непонятный ответ Apple Music".into())
}

/// Ссылки приходят извне: ходим только на серверы Apple и только по HTTPS.
fn trusted(url: &str) -> Option<Url> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?;
    let ours = ["apple.com", "mzstatic.com"].iter().any(|d| host.strip_suffix(d).is_some_and(|rest| rest.ends_with('.')));
    (url.scheme() == "https" && ours).then_some(url)
}

async fn get(client: &reqwest::Client, url: Url, largest: usize) -> Result<Vec<u8>> {
    // Ролик качается дольше обычного ответа.
    let answer = client.get(url).timeout(Duration::from_secs(90)).send().await.map_err(|_| Error::Offline)?;
    match answer.status().as_u16() {
        200 => {}
        403 | 429 => return Err(Error::RateLimited { retry_after_secs: None }),
        code => return Err(Error::Other(format!("Apple Music ответил {code}"))),
    }
    let mut answer = answer;
    let mut body = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(|_| Error::Offline)? {
        if body.len() + part.len() > largest {
            return Err(broken());
        }
        body.extend_from_slice(&part);
    }
    Ok(body)
}

async fn get_text(client: &reqwest::Client, url: Url) -> Result<String> {
    get(client, url, PAGE).await.map(|b| String::from_utf8_lossy(&b).into_owned())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Found {
    artist_name: String,
    collection_name: String,
    track_name: String,
    collection_view_url: String,
}

#[derive(Deserialize)]
struct Answer {
    results: Vec<Found>,
}

/// Адрес списка роликов альбома. `None` — альбома или ролика нет.
async fn album(client: &reqwest::Client, track: &Track) -> Result<Option<Url>> {
    let Some(artist) = track.artists.first() else { return Ok(None) };
    let (title, entity) = track.album.as_deref().map_or((track.title.as_str(), "song"), |a| (a, "album"));
    let term = format!("{} {}", artist.name, clean_title(title));
    let url = Url::parse_with_params(SEARCH, [("term", term.as_str()), ("entity", entity), ("limit", "15")]).map_err(|_| broken())?;
    let body = get(client, url, PAGE).await?;
    let answer: Answer = serde_json::from_slice(&body).map_err(|_| broken())?;
    let Some(page) = pick(&answer.results, &artist.name, title, entity == "song").and_then(|f| trusted(&f.collection_view_url)) else {
        return Ok(None);
    };
    Ok(motion(&get_text(client, page).await?))
}

/// Альбом того же исполнителя с тем же названием: сначала дословно, потом другое издание.
fn pick<'a>(list: &'a [Found], artist: &str, title: &str, song: bool) -> Option<&'a Found> {
    let artist = plain(artist);
    let name = |f: &'a Found| if song { f.track_name.as_str() } else { f.collection_name.as_str() };
    let same: Vec<&Found> = list
        .iter()
        .filter(|f| !artist.is_empty() && plain(&f.artist_name).contains(&artist) && versions(name(f)) == versions(title))
        .collect();
    let exact = same.iter().find(|f| plain(name(f)) == plain(title));
    let near = || same.iter().find(|f| plain(clean_title(name(f))) == plain(clean_title(title)));
    exact.or_else(near).copied()
}

/// Квадратный ролик на странице альбома.
fn motion(page: &str) -> Option<Url> {
    let (_, block) = page.split_once("\"motionDetailSquare\":{")?;
    // Дальше начинается ролик другой формы.
    let block = block.split("\"motionDetail").next()?;
    let (_, tail) = block.split_once("\"video\":\"")?;
    let (address, _) = tail.split_once('"')?;
    trusted(&address.replace("\\u002F", "/").replace("\\/", "/"))
}

#[derive(Debug, PartialEq, Eq)]
struct Variant<'a> {
    side: u32,
    bandwidth: u64,
    fps: u32,
    address: &'a str,
}

/// Значение из строки `ИМЯ=значение,…`.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let at = line.match_indices(name).find(|(i, _)| line[..*i].ends_with([',', ':']))?.0;
    let rest = &line[at + name.len()..];
    match rest.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => rest.split(',').next(),
    }
}

/// Самый маленький ролик не меньше `side`, а если таких нет — самый большой. Только H.264: его умеют все.
fn variant(list: &str, side: u32) -> Option<Variant<'_>> {
    let mut lines = list.lines().map(str::trim);
    let mut all = Vec::new();
    while let Some(line) = lines.next() {
        let Some(info) = line.strip_prefix("#EXT-X-STREAM-INF") else { continue };
        let Some(address) = lines.next() else { break };
        let size = field(info, "RESOLUTION=").and_then(|r| r.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
        let Some((width, height)) = size.filter(|(w, h): &(u32, u32)| w == h) else { continue };
        if !field(info, "CODECS=").is_some_and(|c| c.starts_with("avc1")) {
            continue;
        }
        all.push(Variant {
            side: width.min(height),
            bandwidth: field(info, "BANDWIDTH=").and_then(|b| b.parse().ok()).unwrap_or(0),
            fps: field(info, "FRAME-RATE=").and_then(|f| f.parse::<f64>().ok()).map_or(30, |f| f.round() as u32),
            address,
        });
    }
    all.into_iter().min_by_key(|v| (v.side < side, v.side.abs_diff(side), v.bandwidth.abs_diff(2_500_000)))
}

/// Единственный файл, из которого состоит ролик. Зашифрованный или нарезанный не берём.
fn whole(list: &str) -> Option<&str> {
    if list.contains("#EXT-X-KEY") {
        return None;
    }
    let map = list.lines().find_map(|l| l.trim().strip_prefix("#EXT-X-MAP")).and_then(|l| field(l, "URI="));
    let mut files = list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).chain(map);
    let first = files.next()?;
    files.all(|f| f == first).then_some(first)
}

async fn download(client: &reqwest::Client, folder: &'static Folder, key: u64, side: u32, address: Url) -> Result<Option<Moving>> {
    use tokio::io::AsyncWriteExt;

    let list = get_text(client, address.clone()).await?;
    let Some(best) = variant(&list, side) else { return Ok(None) };
    let fps = RATES.into_iter().min_by_key(|r| r.abs_diff(best.fps)).unwrap_or(30);
    let join = |base: &Url, tail: &str| base.join(tail).ok().and_then(|u| trusted(u.as_str())).ok_or_else(broken);
    let address = join(&address, best.address)?;
    let list = get_text(client, address.clone()).await?;
    let file_url = join(&address, whole(&list).ok_or_else(broken)?)?;

    // Пишем ролик потоково сразу во временный файл, не держа до 40 МБ в ОЗУ.
    let answer = client.get(file_url).timeout(Duration::from_secs(90)).send().await.map_err(|_| Error::Offline)?;
    match answer.status().as_u16() {
        200 => {}
        403 | 429 => return Err(Error::RateLimited { retry_after_secs: None }),
        code => return Err(Error::Other(format!("Apple Music ответил {code}"))),
    }
    let temp = tokio::task::spawn_blocking(move || folder.prepare_temp())
        .await
        .map_err(|_| Error::Other("ролик не сохранился".into()))?
        .map_err(|_| Error::Other("ролик не сохранился".into()))?;

    let mut answer = answer;
    let stream_res: Result<u64> = async {
        let mut out = tokio::fs::File::create(&temp).await.map_err(|_| Error::Other("ролик не сохранился".into()))?;
        let mut header = Vec::with_capacity(8);
        let mut total: usize = 0;
        while let Some(part) = answer.chunk().await.map_err(|_| Error::Offline)? {
            if total + part.len() > LARGEST {
                return Err(broken());
            }
            if header.len() < 8 {
                let take = (8 - header.len()).min(part.len());
                header.extend_from_slice(&part[..take]);
            }
            out.write_all(&part).await.map_err(|_| Error::Other("ролик не сохранился".into()))?;
            total += part.len();
        }
        out.flush().await.map_err(|_| Error::Other("ролик не сохранился".into()))?;
        if header.get(4..8) != Some(b"ftyp") {
            return Err(broken());
        }
        Ok(total as u64)
    }
    .await;

    let size = match stream_res {
        Ok(size) => size,
        Err(err) => {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(err);
        }
    };

    let name = name(key, side, fps);
    tokio::task::spawn_blocking(move || {
        if !folder.commit(&name, &temp, size, || true) {
            return Ok(None);
        }
        Ok(folder.find(&name).map(|file| Moving::Cover { file, side, fps }))
    })
    .await
    .map_err(|_| Error::Other("ролик не сохранился".into()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(artist: &str, album: &str) -> Found {
        Found { artist_name: artist.into(), collection_name: album.into(), ..Found::default() }
    }

    #[test]
    fn picks_the_same_album_of_the_same_artist() {
        let list = [
            found("Tribute Band", "Midnights"),
            found("Taylor Swift", "Midnights (3am Edition)"),
            found("Taylor Swift", "Midnights"),
            found("Taylor Swift", "Midnights (Live)"),
        ];
        let name = |title| pick(&list, "Taylor Swift", title, false).map(|f| f.collection_name.as_str());
        assert_eq!(name("Midnights"), Some("Midnights"));
        assert_eq!(name("Midnights (Deluxe)"), Some("Midnights (3am Edition)"));
        assert_eq!(name("Midnights (Live)"), Some("Midnights (Live)"));
        assert_eq!(name("Reputation"), None);
        assert!(pick(&list, "", "Midnights", false).is_none());
    }

    #[test]
    fn finds_the_square_video_on_the_page() {
        let page = r#"{"motionDetailSquare":{"previewFrame":{"url":"https://a/{w}"},"video":"https://mvod.itunes.apple.com/a_default.m3u8"},"motionDetailTall":{"video":"https://mvod.itunes.apple.com/tall.m3u8"}}"#;
        assert_eq!(motion(page).unwrap().path(), "/a_default.m3u8");
        assert!(motion(r#"{"motionDetailSquare":{},"motionDetailTall":{"video":"https://mvod.itunes.apple.com/t.m3u8"}}"#).is_none());
        assert!(motion("<html></html>").is_none());
        for bad in ["http://mvod.itunes.apple.com/a", "https://apple.com.evil.org/a", "https://evilapple.com/a", "file:///etc/passwd"] {
            assert!(trusted(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn picks_variant_and_single_file() {
        let list = "#EXTM3U\n\
            #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,CODECS=\"avc1.64001f\",RESOLUTION=486x486,URI=\"frames.m3u8\"\n\
            #EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=9,_AVG-BANDWIDTH=9,BANDWIDTH=2499558,CODECS=\"avc1.64001f\",FRAME-RATE=29.970,RESOLUTION=768x768\nb.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2177387,CODECS=\"hvc1.2\",FRAME-RATE=30.000,RESOLUTION=480x480\nh.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=596194,CODECS=\"avc1.64001f\",FRAME-RATE=24.000,RESOLUTION=486x486\na.m3u8\n";
        let pick = |side| variant(list, side).map(|v| (v.address, v.fps));
        assert_eq!(pick(480), Some(("a.m3u8", 24)));
        assert_eq!(pick(640), Some(("b.m3u8", 30)));
        assert_eq!(pick(2000), Some(("b.m3u8", 30)));
        let parts = "#EXT-X-MAP:URI=\"v.mp4\",BYTERANGE=\"800@0\"\n#EXT-X-BYTERANGE:5@800\nv.mp4\n#EXT-X-BYTERANGE:5@805\nv.mp4\n";
        assert_eq!(whole(parts), Some("v.mp4"));
        assert_eq!(whole(&format!("{parts}w.mp4\n")), None);
        assert_eq!(whole(&format!("#EXT-X-KEY:METHOD=AES-128\n{parts}")), None);
    }

    /// Настоящий каталог: `cargo test -p kamerton motion -- --ignored`.
    #[tokio::test]
    #[ignore = "ходит в интернет"]
    async fn downloads_a_real_cover() {
        let temp = crate::disk::Temp::new("motion");
        let find = finder(temp.0.clone()).unwrap();
        let track = Track {
            id: kamerton_core::MediaId::new("t", kamerton_core::Kind::Track, "1"),
            title: "Anti-Hero".into(),
            artists: vec![kamerton_core::ArtistRef { name: "Taylor Swift".into(), id: None }],
            album: Some("Midnights".into()),
            album_id: None,
            duration_ms: None,
            added_at: None,
            plays: None,
            artwork: Default::default(),
            url: None,
        };
        let Some(Moving::Cover { file, .. }) = find(track.clone(), 480).await.unwrap() else { panic!("нет обложки") };
        assert!(std::fs::metadata(&file).unwrap().len() > 100_000);
        assert!(find(track, 480).await.unwrap().is_some());
    }
}
