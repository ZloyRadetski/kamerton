//! Строка списка и карточка: из чего состоят все страницы.

use super::{array, text};
use kamerton_core::{ArtistRef, Artwork, ArtworkSize, Collection, Kind, MediaId, Track};
use serde_json::Value;

const SERVICE: &str = "ytmusic";
const ORIGIN: &str = crate::innertube::ORIGIN;
/// Обложка покрупнее для экрана «Сейчас играет»: в списках YouTube даёт только мелкие.
const LARGE: u32 = 544;

pub(crate) enum Item {
    Track(Track),
    Collection(Collection),
}

pub(crate) fn mid(kind: Kind, raw: &str) -> MediaId {
    MediaId::new(SERVICE, kind, raw)
}

/// Обложка из первого списка `thumbnails` внутри блока.
pub(crate) fn artwork(value: &Value) -> Artwork {
    let Some(list) = super::find(value, "thumbnails") else {
        return Artwork::default();
    };
    let mut sizes: Vec<ArtworkSize> = array(list)
        .iter()
        .filter_map(|t| {
            let url = t["url"].as_str()?;
            let url = if url.starts_with("//") { format!("https:{url}") } else { url.to_owned() };
            Some(ArtworkSize { url, width: t["width"].as_u64()?.try_into().ok()? })
        })
        .collect();
    sizes.sort_by_key(|s| s.width);
    if let Some(larger) = sizes.last().filter(|s| s.width < LARGE).and_then(|s| resized(&s.url, LARGE)) {
        sizes.push(ArtworkSize { url: larger, width: LARGE });
    }
    Artwork(sizes)
}

/// Аватарка артиста: из широкого баннера Google (`=w1080-h450-p-l90-rj`) делает квадратные размеры,
/// чтобы при обрезке в круг портрет не приближался в 2.4 раза.
pub(crate) fn square_artwork(value: &Value) -> Artwork {
    let Some(list) = super::find(value, "thumbnails") else {
        return Artwork::default();
    };
    let entries = array(list);
    let mut non_square_google: Option<(String, String)> = None;
    let mut all_non_square = !entries.is_empty();
    for t in entries {
        let Some(url) = t["url"].as_str() else { continue };
        let w = t["width"].as_u64().unwrap_or(0);
        let h = t["height"].as_u64().unwrap_or(0);
        if w > 0 && h > 0 && w == h {
            all_non_square = false;
            break;
        }
        if non_square_google.is_none()
            && let Some((base, tail)) = google_wh(url)
        {
            let base = if base.starts_with("//") { format!("https:{base}") } else { base.to_owned() };
            non_square_google = Some((base, tail.to_owned()));
        }
    }
    if all_non_square
        && let Some((base, tail)) = non_square_google
    {
        return Artwork(
            [226u32, LARGE, 800]
                .into_iter()
                .map(|size| ArtworkSize { url: format!("{base}=w{size}-h{size}{tail}"), width: size })
                .collect(),
        );
    }
    artwork(value)
}

/// Разбирает Google-ссылку вида `…=w1080-h450-p-l90-rj` на `(база, хвост "-p-l90-rj")`.
fn google_wh(url: &str) -> Option<(&str, &str)> {
    let (base, options) = url.rsplit_once("=w")?;
    let (width, rest) = options.split_once("-h")?;
    let tail = rest.find('-').map_or("", |at| &rest[at..]);
    let height = &rest[..rest.len() - tail.len()];
    (width.parse::<u32>().is_ok() && height.parse::<u32>().is_ok()).then_some((base, tail))
}

/// Квадратные картинки Google принимают размер в адресе: `…=w120-h120-l90-rj`.
fn resized(url: &str, size: u32) -> Option<String> {
    let (base, options) = url.rsplit_once("=w")?;
    let (width, rest) = options.split_once("-h")?;
    let tail = rest.find('-').map_or("", |at| &rest[at..]);
    let height = &rest[..rest.len() - tail.len()];
    (width == height && width.parse::<u32>().is_ok()).then(|| format!("{base}=w{size}-h{size}{tail}"))
}

pub(crate) fn page_type(endpoint: &Value) -> Option<&str> {
    endpoint["browseEndpoint"]["browseEndpointContextSupportedConfigs"]["browseEndpointContextMusicConfig"]["pageType"].as_str()
}

fn is_artist_link(run: &Value) -> bool {
    matches!(page_type(&run["navigationEndpoint"]), Some("MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL"))
}

fn is_album_link(run: &Value) -> bool {
    page_type(&run["navigationEndpoint"]) == Some("MUSIC_PAGE_TYPE_ALBUM")
}

fn browse_id(run: &Value) -> Option<&str> {
    run["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str()
}

/// Подзаголовок делится точками: «Композиция • Daft Punk • 4:09».
pub(crate) fn groups(runs: &[Value]) -> Vec<&[Value]> {
    runs.split(|r| r["text"].as_str().is_some_and(|t| t.trim() == "•")).filter(|g| !g.is_empty()).collect()
}

fn group_text(group: &[Value]) -> String {
    group.iter().filter_map(|r| r["text"].as_str()).collect()
}

/// `4:09` или `1:02:03`.
pub(crate) fn duration_ms(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut seconds = 0u64;
    for part in parts {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        seconds = seconds * 60 + part.parse::<u64>().ok()?;
    }
    Some(seconds * 1000)
}

/// Число перед словом «трек»: «13 треков», «1 234 композиции».
pub(crate) fn track_count(text: &str) -> Option<u32> {
    text.split('•').find_map(|group| {
        let lower = group.to_lowercase();
        let end = ["трек", "компози", "песн", "song", "track"].iter().find_map(|w| lower.find(w))?;
        let digits: String = lower[..end].chars().filter(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

/// Извлекает компактное число прослушиваний/просмотров: «56 млн прослушиваний» → «56 млн», «1.2B plays» → «1.2B».
pub(crate) fn play_count(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let lower = trimmed.to_lowercase();
    let end = ["прослушиван", "просмотр", " play", " view"].iter().filter_map(|w| lower.find(w)).min()?;
    let value = trimmed[..end].trim();
    (!value.is_empty() && value.chars().next().is_some_and(|c| c.is_ascii_digit())).then(|| value.to_owned())
}

/// Служебные куски подзаголовка, которые не являются именем исполнителя.
fn is_noise(group: &str) -> bool {
    let lower = group.to_lowercase();
    matches!(lower.trim(), "композиция" | "видео" | "трек" | "song" | "video")
        || duration_ms(&lower).is_some()
        || play_count(group).is_some()
        || lower.trim().parse::<u16>().is_ok()
}

fn artists(group: &[Value]) -> Vec<ArtistRef> {
    group
        .iter()
        .filter_map(|run| {
            let name = run["text"].as_str()?.trim();
            if matches!(name, "" | "," | "и" | "&") {
                return None;
            }
            let id = is_artist_link(run).then(|| browse_id(run)).flatten().map(|id| mid(Kind::Artist, id));
            Some(ArtistRef { name: name.to_owned(), id })
        })
        .collect()
}

fn column(row: &Value, n: usize) -> &Value {
    &row["flexColumns"][n]["musicResponsiveListItemFlexColumnRenderer"]["text"]
}

/// `musicResponsiveListItemRenderer`: трек, а в поиске и библиотеке ещё альбом, артист, плейлист.
pub(crate) fn list_item(row: &Value) -> Option<Item> {
    let title = text(column(row, 0));
    if title.is_empty() {
        return None;
    }
    let endpoint = &row["navigationEndpoint"];
    if endpoint["browseEndpoint"].is_object() {
        let subtitle = text(column(row, 1));
        return collection(endpoint, title, subtitle, artwork(&row["thumbnail"])).map(Item::Collection);
    }

    let play = &row["overlay"]["musicItemThumbnailOverlayRenderer"]["content"]["musicPlayButtonRenderer"]["playNavigationEndpoint"]["watchEndpoint"];
    let link = &array(&column(row, 0)["runs"]).first().unwrap_or(&Value::Null)["navigationEndpoint"]["watchEndpoint"];
    let video = row["playlistItemData"]["videoId"].as_str().or_else(|| play["videoId"].as_str()).or_else(|| link["videoId"].as_str())?;
    let kind =
        [play, link].iter().find_map(|w| w["watchEndpointMusicSupportedConfigs"]["watchEndpointMusicConfig"]["musicVideoType"].as_str());

    let subtitle = groups(array(&column(row, 1)["runs"]));
    let episode = kind == Some("MUSIC_VIDEO_TYPE_PODCAST_EPISODE")
        || subtitle.first().is_some_and(|g| matches!(group_text(g).trim(), "Выпуск" | "Episode"));
    if episode {
        return None;
    }

    let all: Vec<&Value> = (1..array(&row["flexColumns"]).len()).flat_map(|n| array(&column(row, n)["runs"])).collect();
    let artist_group = subtitle
        .iter()
        .find(|g| g.iter().any(is_artist_link))
        .or_else(|| subtitle.iter().find(|g| !g.iter().any(is_album_link) && !is_noise(&group_text(g))));
    let album = all.iter().find(|r| is_album_link(r));
    let fixed = text(&row["fixedColumns"][0]["musicResponsiveListItemFixedColumnRenderer"]["text"]);
    let duration = duration_ms(&fixed).or_else(|| all.iter().find_map(|r| duration_ms(r["text"].as_str()?)));
    let plays = (1..array(&row["flexColumns"]).len())
        .flat_map(|n| groups(array(&column(row, n)["runs"])))
        .find_map(|g| play_count(&group_text(g)));
    let added_at = row["playlistItemData"]["voteSortValue"]
        .as_i64()
        .or_else(|| row["playlistItemData"]["voteSortValue"].as_str()?.parse().ok())
        .filter(|&ts| (1_104_537_600..=4_102_444_800).contains(&ts));

    Some(Item::Track(Track {
        id: mid(Kind::Track, video),
        title,
        artists: artist_group.map(|g| artists(g)).unwrap_or_default(),
        album: album.and_then(|r| r["text"].as_str()).map(str::to_owned),
        album_id: album.and_then(|r| browse_id(r)).map(|raw| mid(Kind::Album, raw)),
        duration_ms: duration,
        added_at,
        plays,
        artwork: artwork(&row["thumbnail"]),
        url: Some(format!("{ORIGIN}/watch?v={video}")),
    }))
}

/// Карточка по ссылке на страницу. Подкасты, профили и прочее незнакомое — `None`.
pub(crate) fn collection(endpoint: &Value, title: String, subtitle: String, artwork: Artwork) -> Option<Collection> {
    let id = endpoint["browseEndpoint"]["browseId"].as_str()?;
    let kind = match page_type(endpoint) {
        Some("MUSIC_PAGE_TYPE_ALBUM") => Kind::Album,
        Some("MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_LIBRARY_ARTIST") => Kind::Artist,
        Some("MUSIC_PAGE_TYPE_PLAYLIST") => Kind::Playlist,
        Some(_) => return None,
        None if id.starts_with("VL") => Kind::Playlist,
        None if id.starts_with("MPRE") => Kind::Album,
        None if id.starts_with("UC") => Kind::Artist,
        None => return None,
    };
    Some(make(kind, id, title, subtitle, artwork))
}

fn make(kind: Kind, id: &str, title: String, subtitle: String, artwork: Artwork) -> Collection {
    // В библиотеке артист приходит как `MPLAUC…`, а плейлист как `VL…` — приводим к обычным.
    let (raw, url) = match kind {
        Kind::Artist => {
            let raw = id.strip_prefix("MPLA").unwrap_or(id);
            (raw, format!("{ORIGIN}/channel/{raw}"))
        }
        Kind::Playlist => {
            let raw = id.strip_prefix("VL").unwrap_or(id);
            (raw, format!("{ORIGIN}/playlist?list={raw}"))
        }
        _ => (id, format!("{ORIGIN}/browse/{id}")),
    };
    Collection { id: mid(kind, raw), track_count: track_count(&subtitle), title, subtitle, artwork, url: Some(url) }
}

/// `musicTwoRowItemRenderer`: карточка коллекции или одиночный трек на главной/в рекомендациях.
pub(crate) fn tile(tile: &Value) -> Option<Item> {
    let title = text(&tile["title"]);
    if title.is_empty() {
        return None;
    }
    let subtitle = text(&tile["subtitle"]);
    let art = artwork(&tile["thumbnailRenderer"]);
    let endpoint = &tile["navigationEndpoint"];
    // Кураторские подборки иногда ведут сразу на проигрывание.
    if let Some(list) = endpoint["watchPlaylistEndpoint"]["playlistId"].as_str() {
        return (list.starts_with("PL") || list.starts_with("RDCLAK") || list.starts_with("OLAK"))
            .then(|| Item::Collection(make(Kind::Playlist, list, title, subtitle, art)));
    }
    if let Some(c) = collection(endpoint, title.clone(), subtitle, art.clone()) {
        return Some(Item::Collection(c));
    }
    let watch = &endpoint["watchEndpoint"];
    let video = watch["videoId"].as_str().filter(|v| !v.is_empty())?;
    let kind = watch["watchEndpointMusicSupportedConfigs"]["watchEndpointMusicConfig"]["musicVideoType"].as_str();
    if kind == Some("MUSIC_VIDEO_TYPE_PODCAST_EPISODE") {
        return None;
    }
    let runs = array(&tile["subtitle"]["runs"]);
    let sub_groups = groups(runs);
    let artist_group = sub_groups
        .iter()
        .find(|g| g.iter().any(is_artist_link))
        .or_else(|| sub_groups.iter().find(|g| !g.iter().any(is_album_link) && !is_noise(&group_text(g))));
    let album = runs.iter().find(|r| is_album_link(r));
    let plays = sub_groups.iter().find_map(|g| play_count(&group_text(g)));
    Some(Item::Track(Track {
        id: mid(Kind::Track, video),
        title,
        artists: artist_group.map(|g| artists(g)).unwrap_or_default(),
        album: album.and_then(|r| r["text"].as_str()).map(str::to_owned),
        album_id: album.and_then(|r| browse_id(r)).map(|raw| mid(Kind::Album, raw)),
        duration_ms: None,
        added_at: None,
        plays,
        artwork: art,
        url: Some(format!("{ORIGIN}/watch?v={video}")),
    }))
}

/// Любой элемент списка или полки.
pub(crate) fn item(value: &Value) -> Option<Item> {
    if let Some(row) = value.get("musicResponsiveListItemRenderer") {
        list_item(row)
    } else {
        value.get("musicTwoRowItemRenderer").and_then(tile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn durations_and_counts() {
        assert_eq!(duration_ms("4:09"), Some(249_000));
        assert_eq!(duration_ms("1:02:03"), Some(3_723_000));
        assert_eq!(duration_ms("2013"), None);
        assert_eq!(duration_ms("a:10"), None);
        assert_eq!(track_count("1,6\u{a0}млн просмотров • 496 треков • 31 час"), Some(496));
        assert_eq!(track_count("Альбом • 2013"), None);
    }

    #[test]
    fn asks_for_larger_square_art() {
        let art = artwork(&json!({"thumbnails":[{"url":"https://lh3.test/x=w120-h120-l90-rj","width":120,"height":120}]}));
        assert_eq!(art.0.iter().map(|s| s.width).collect::<Vec<_>>(), [120, LARGE]);
        assert_eq!(art.0[1].url, "https://lh3.test/x=w544-h544-l90-rj");
        assert_eq!(resized("https://lh3.test/x=w540-h225-p-l90-rj", LARGE), None);
        assert_eq!(resized("https://i.ytimg.test/vi/1/hq.jpg", LARGE), None);
    }

    #[test]
    fn converts_wide_artist_banner_to_square_avatar() {
        let banner = json!({
            "thumbnails": [
                {"url": "https://lh3.test/abc=w540-h225-p-l90-rj", "width": 540, "height": 225},
                {"url": "https://lh3.test/abc=w1080-h450-p-l90-rj", "width": 1080, "height": 450}
            ]
        });
        let art = square_artwork(&banner);
        assert_eq!(
            art.0.iter().map(|s| (s.width, s.url.as_str())).collect::<Vec<_>>(),
            [
                (226, "https://lh3.test/abc=w226-h226-p-l90-rj"),
                (544, "https://lh3.test/abc=w544-h544-p-l90-rj"),
                (800, "https://lh3.test/abc=w800-h800-p-l90-rj"),
            ]
        );
    }
}
