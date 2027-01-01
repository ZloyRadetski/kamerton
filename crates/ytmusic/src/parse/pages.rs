//! Страницы целиком.

use super::items::{self, Item, mid, track_count};
use super::{array, find, find_all, text};
use kamerton_core::{
    ArtistRef, Collection, CollectionPage, Error, HomeChip, HomeFeed, Kind, LyricLine, Lyrics, MediaId, Page, Result, SearchResults, Segment, Shelf,
    Track,
};
use serde_json::Value;
use std::collections::HashMap;

/// Метка «продолжение этого списка» в `CollectionPage::next` и `Page::next`.
pub(crate) const NEXT_LIST: &str = "c:";
/// Метка «остальные популярные треки артиста»: плейлист без уже показанных.
pub(crate) const NEXT_TOP: &str = "top:";

fn changed(what: &str) -> Error {
    Error::ServiceChanged(what.into())
}

/// Токен продолжения из конца списка или из самого блока, старым и новым способом.
fn continuation(items: &[Value], container: &Value) -> Option<String> {
    items
        .iter()
        .rev()
        .find_map(|i| i.get("continuationItemRenderer"))
        .and_then(|c| find(c, "continuationCommand"))
        .and_then(|c| c["token"].as_str())
        .or_else(|| container["continuations"][0]["nextContinuationData"]["continuation"].as_str())
        .map(str::to_owned)
}

fn parse(items: &[Value]) -> impl Iterator<Item = Item> {
    items.iter().filter_map(items::item)
}

fn tracks(items: &[Value]) -> Vec<Track> {
    parse(items).filter_map(|i| if let Item::Track(t) = i { Some(t) } else { None }).collect()
}

fn collections(items: &[Value]) -> Vec<Collection> {
    parse(items).filter_map(|i| if let Item::Collection(c) = i { Some(c) } else { None }).collect()
}

fn has_content(items: &[Value]) -> bool {
    items.iter().any(|i| i.get("musicResponsiveListItemRenderer").is_some() || i.get("musicTwoRowItemRenderer").is_some())
}

fn shelf_from(title: String, raw: &[Value]) -> Option<Shelf> {
    if title.is_empty() {
        return None;
    }
    let mut items = Vec::new();
    let mut tracks = Vec::new();
    for entry in parse(raw) {
        match entry {
            Item::Collection(c) => items.push(c),
            Item::Track(t) => tracks.push(t),
        }
    }
    (!(items.is_empty() && tracks.is_empty())).then_some(Shelf { title, items, tracks })
}

fn shelf(carousel: &Value) -> Option<Shelf> {
    let title = text(&carousel["header"]["musicCarouselShelfBasicHeaderRenderer"]["title"]);
    shelf_from(title, array(&carousel["contents"]))
}

fn section_shelf(section: &Value) -> Option<Shelf> {
    if let Some(carousel) = section.get("musicCarouselShelfRenderer").or_else(|| section.get("musicImmersiveCarouselShelfRenderer")) {
        return shelf(carousel);
    }
    if let Some(block) = section.get("musicShelfRenderer") {
        let title = text(&block["title"]);
        return shelf_from(title, array(&block["contents"]));
    }
    None
}

fn home_chips(json: &Value) -> Vec<HomeChip> {
    let Some(cloud) = find(json, "chipCloudRenderer") else {
        return Vec::new();
    };
    array(&cloud["chips"])
        .iter()
        .filter_map(|c| {
            let chip = c.get("chipCloudChipRenderer")?;
            let title = text(&chip["text"]);
            let lower = title.to_lowercase();
            if title.is_empty() || lower.contains("подкаст") || lower.contains("podcast") {
                return None;
            }
            let params = chip["navigationEndpoint"]["browseEndpoint"]["params"].as_str().filter(|p| !p.is_empty())?;
            Some(HomeChip { title, token: format!("p:{params}") })
        })
        .collect()
}

/// Главная, фильтр настроения, обзор или их продолжение.
pub(crate) fn home_feed(json: &Value) -> Result<HomeFeed> {
    let list = find(json, "sectionListContinuation").or_else(|| find(json, "sectionListRenderer")).ok_or_else(|| changed("главная"))?;
    let sections = array(&list["contents"]);
    let has_known = sections.iter().any(|s| {
        s.get("musicCarouselShelfRenderer").is_some()
            || s.get("musicImmersiveCarouselShelfRenderer").is_some()
            || s.get("musicShelfRenderer").is_some()
    });
    let shelves: Vec<Shelf> = sections.iter().filter_map(section_shelf).collect();
    if shelves.is_empty() && !sections.is_empty() && !has_known {
        return Err(changed("главная"));
    }
    Ok(HomeFeed { chips: home_chips(json), shelves, next: continuation(sections, list) })
}

/// Главная или её продолжение: полки и токен следующих.
#[cfg(test)]
pub(crate) fn home(json: &Value) -> Result<(Vec<Shelf>, Option<String>)> {
    let feed = home_feed(json)?;
    Ok((feed.shelves, feed.next))
}

/// Ответ поиска: верхняя карточка и все строки по порядку.
pub(crate) fn search(json: &Value) -> Result<SearchResults> {
    let list = find(json, "tabbedSearchResultsRenderer").and_then(|t| find(t, "sectionListRenderer")).ok_or_else(|| changed("поиск"))?;
    let mut found = SearchResults::default();
    let mut rows = 0;
    for section in array(&list["contents"]) {
        if let Some(card) = section.get("musicCardShelfRenderer") {
            found.collections.extend(top_card(card));
            continue;
        }
        let Some(shelf) = section.get("musicShelfRenderer").or_else(|| section.get("itemSectionRenderer")) else {
            continue;
        };
        for item in array(&shelf["contents"]) {
            rows += usize::from(item.get("musicResponsiveListItemRenderer").is_some());
            match items::item(item) {
                Some(Item::Track(t)) => found.tracks.push(t),
                Some(Item::Collection(c)) => found.collections.push(c),
                None => {}
            }
        }
    }
    // Подкасты и профили пропускаем, поэтому пустой результат при паре строк — это нормально.
    if rows > 5 && found.tracks.is_empty() && found.collections.is_empty() {
        return Err(changed("поиск"));
    }
    Ok(found)
}

fn top_card(card: &Value) -> Option<Collection> {
    let endpoint = &card["title"]["runs"][0]["navigationEndpoint"];
    let art = items::artwork(&card["thumbnail"]);
    items::collection(endpoint, text(&card["title"]), text(&card["subtitle"]), art)
}

struct Header {
    title: String,
    subtitle: String,
    artists: Vec<ArtistRef>,
    count: Option<u32>,
    art: kamerton_core::Artwork,
}

fn header(json: &Value) -> Option<Header> {
    let (kind_key, header) =
        ["musicResponsiveHeaderRenderer", "musicImmersiveHeaderRenderer", "musicVisualHeaderRenderer", "musicDetailHeaderRenderer"]
            .iter()
            .find_map(|key| find(json, key).map(|h| (*key, h)))?;
    let title = text(&header["title"]);
    if title.is_empty() {
        return None;
    }
    let artists: Vec<ArtistRef> = array(&header["straplineTextOne"]["runs"])
        .iter()
        .filter_map(|run| {
            let id = run["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str()?;
            Some(ArtistRef { name: run["text"].as_str()?.to_owned(), id: Some(mid(Kind::Artist, id)) })
        })
        .collect();
    // «Альбом • 2013» плюс автор посередине: «Альбом • Daft Punk • 2013», как в поиске.
    let kind_year = text(&header["subtitle"]);
    let author = text(&header["straplineTextOne"]);
    let author = if author.is_empty() {
        header["facepile"]["avatarStackViewModel"]["text"]["content"].as_str().unwrap_or_default().to_owned()
    } else {
        author
    };
    let listeners = text(&header["monthlyListenerCount"]);
    let subtitle = match (kind_year.split_once(" • "), author.as_str()) {
        _ if !listeners.is_empty() => listeners,
        (_, "") => kind_year,
        (Some((kind, year)), author) => format!("{kind} • {author} • {year}"),
        (None, author) if kind_year.is_empty() => author.to_owned(),
        (None, author) => format!("{kind_year} • {author}"),
    };
    // У `musicVisualHeaderRenderer` круглая аватарка в `foregroundThumbnail`, а в `thumbnail` — широкий баннер.
    let thumb = header
        .get("foregroundThumbnail")
        .filter(|v| find(v, "thumbnails").is_some())
        .or_else(|| header.get("thumbnail"))
        .unwrap_or(&Value::Null);
    let art = if matches!(kind_key, "musicImmersiveHeaderRenderer" | "musicVisualHeaderRenderer") {
        items::square_artwork(thumb)
    } else {
        items::artwork(thumb)
    };
    Some(Header { title, subtitle, artists, count: track_count(&text(&header["secondSubtitle"])), art })
}

/// Страница альбома, плейлиста или артиста.
pub(crate) fn collection_page(id: &MediaId, json: &Value) -> Result<CollectionPage> {
    let header = header(json).ok_or_else(|| changed("страница без заголовка"))?;
    let contents = json.get("contents").ok_or_else(|| changed("пустая страница"))?;
    // У альбомов и плейлистов треки в правой колонке, у артиста всё в одной.
    let list = contents["twoColumnBrowseResultsRenderer"]["secondaryContents"]
        .get("sectionListRenderer")
        .or_else(|| find(contents, "sectionListRenderer"))
        .ok_or_else(|| changed("страница без списка"))?;

    let url = match id.kind {
        Kind::Artist => format!("{}/channel/{}", crate::innertube::ORIGIN, id.raw),
        Kind::Playlist => format!("{}/playlist?list={}", crate::innertube::ORIGIN, id.raw),
        _ => format!("{}/browse/{}", crate::innertube::ORIGIN, id.raw),
    };
    let mut page = CollectionPage {
        info: Collection {
            id: id.clone(),
            title: header.title.clone(),
            subtitle: header.subtitle,
            track_count: header.count,
            artwork: header.art.clone(),
            url: Some(url),
        },
        tracks: Vec::new(),
        next: None,
        shelves: Vec::new(),
        editable: id.kind == Kind::Playlist && find(json, "musicEditablePlaylistDetailHeaderRenderer").is_some(),
    };

    let mut track_list_seen = false;
    for section in array(&list["contents"]) {
        if let Some(carousel) = section.get("musicCarouselShelfRenderer") {
            page.shelves.extend(shelf(carousel));
            continue;
        }
        let Some(block) = section.get("musicPlaylistShelfRenderer").or_else(|| section.get("musicShelfRenderer")) else {
            continue;
        };
        if track_list_seen {
            continue;
        }
        track_list_seen = true;
        let rows = array(&block["contents"]);
        page.tracks = tracks(rows);
        if page.tracks.is_empty() && has_content(rows) && !rows.iter().any(greyed_out) {
            return Err(changed("треки не разбираются"));
        }
        if id.kind == Kind::Artist {
            let all = block["title"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str();
            page.next = all.filter(|a| a.starts_with("VL")).map(|all| {
                let shown: Vec<&str> = page.tracks.iter().map(|t| t.id.raw.as_str()).collect();
                format!("{NEXT_TOP}{all}:{}", shown.join(","))
            });
        } else {
            let token = continuation(rows, block).or_else(|| continuation(array(&list["contents"]), list));
            page.next = token.map(|t| format!("{NEXT_LIST}{t}"));
        }
    }
    if !track_list_seen && id.kind != Kind::Artist && find(list, "messageRenderer").is_none() {
        return Err(changed("страница без треков"));
    }

    if id.kind == Kind::Album {
        // В строках альбома нет обложки и часто нет исполнителя.
        for track in &mut page.tracks {
            if track.artwork.0.is_empty() {
                track.artwork = header.art.clone();
            }
            if track.artists.is_empty() {
                track.artists = header.artists.clone();
            }
            track.album.get_or_insert_with(|| header.title.clone());
            track.album_id.get_or_insert_with(|| id.clone());
        }
        page.info.track_count = page.info.track_count.or_else(|| u32::try_from(page.tracks.len()).ok());
    }
    Ok(page)
}

fn greyed_out(row: &Value) -> bool {
    row["musicResponsiveListItemRenderer"]["musicItemRendererDisplayPolicy"] == "MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT"
}

/// Ссылка на плейлист всех треков артиста нужна и для его же продолжения.
pub(crate) fn split_top(next: &str) -> Option<(&str, Vec<&str>)> {
    let (list, shown) = next.strip_prefix(NEXT_TOP)?.split_once(':')?;
    Some((list, shown.split(',').collect()))
}

/// Блок со списком: страница библиотеки, плейлиста или продолжение любого из них.
fn list_block(json: &Value) -> Option<(&[Value], Option<String>)> {
    if let Some(actions) = json.get("onResponseReceivedActions") {
        let rows = array(find(actions, "continuationItems")?);
        return Some((rows, continuation(rows, &Value::Null)));
    }
    let block = [
        "musicPlaylistShelfContinuation",
        "musicShelfContinuation",
        "gridContinuation",
        "gridRenderer",
        "musicPlaylistShelfRenderer",
        "musicShelfRenderer",
    ]
    .iter()
    .find_map(|key| find(json, key))?;
    let rows = array(block.get("items").or_else(|| block.get("contents"))?);
    Some((rows, continuation(rows, block)))
}

/// Место трека в плейлисте: метка строки и видео, под которым она записана.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub row: String,
    pub video: String,
}

/// Строки плейлиста с этим треком. Метка есть только у настоящих строк, у рекомендаций под списком её нет.
pub(crate) fn places(json: &Value, video: &str) -> Vec<Place> {
    let Some((rows, _)) = list_block(json) else { return Vec::new() };
    rows.iter()
        .filter_map(|row| {
            let row = row.get("musicResponsiveListItemRenderer")?;
            let mut edits = Vec::new();
            find_all(&row["menu"], "playlistEditEndpoint", &mut edits);
            let removal = edits.iter().flat_map(|e| array(&e["actions"])).find(|a| a["action"] == "ACTION_REMOVE_VIDEO");
            let place = removal
                .and_then(|a| Some((a["setVideoId"].as_str()?, a["removedVideoId"].as_str()?)))
                .or_else(|| {
                    let data = &row["playlistItemData"];
                    Some((data["playlistSetVideoId"].as_str()?, data["videoId"].as_str()?))
                })?;
            let shown = match items::list_item(row) {
                Some(Item::Track(track)) => track.id.raw == video,
                _ => false,
            };
            (shown || place.1 == video).then(|| Place { row: place.0.to_owned(), video: place.1.to_owned() })
        })
        .collect()
}

/// Плейлисты из окна «Добавить в плейлист», в которых трек уже есть.
pub(crate) fn playlists_with(json: &Value) -> Vec<MediaId> {
    let mut options = Vec::new();
    find_all(json, "playlistAddToOptionRenderer", &mut options);
    options
        .into_iter()
        .filter(|o| matches!(o["containsSelectedVideos"].as_str(), Some("ALL" | "SOME")) || o["selected"] == true)
        .filter_map(|o| o["playlistId"].as_str().or_else(|| find(o, "playlistEditEndpoint")?["playlistId"].as_str()))
        .map(|raw| mid(Kind::Playlist, raw.strip_prefix("VL").unwrap_or(raw)))
        .collect()
}

/// Просмотры треков плейлиста из ответа веб-клиента `www.youtube.com` (`lockupViewModel` / `playlistVideoRenderer`)
/// и токен следующей страницы, если есть.
pub(crate) fn web_playlist_plays(json: &Value) -> (HashMap<String, String>, Option<String>) {
    let mut plays = HashMap::new();
    let mut lockups = Vec::new();
    find_all(json, "lockupViewModel", &mut lockups);
    for vm in lockups {
        let Some(video) = vm["contentId"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let rows = array(&vm["metadata"]["lockupMetadataViewModel"]["metadata"]["contentMetadataViewModel"]["metadataRows"]);
        let count = rows
            .iter()
            .flat_map(|r| array(&r["metadataParts"]))
            .filter_map(|p| p["text"]["content"].as_str())
            .find_map(items::play_count);
        if let Some(count) = count {
            plays.insert(video.to_owned(), count);
        }
    }
    let mut legacy = Vec::new();
    find_all(json, "playlistVideoRenderer", &mut legacy);
    for item in legacy {
        let Some(video) = item["videoId"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if plays.contains_key(video) {
            continue;
        }
        let count = array(&item["videoInfo"]["runs"])
            .iter()
            .filter_map(|r| r["text"].as_str())
            .find_map(items::play_count)
            .or_else(|| items::play_count(&text(&item["shortViewCountText"])))
            .or_else(|| items::play_count(&text(&item["viewCountText"])));
        if let Some(count) = count {
            plays.insert(video.to_owned(), count);
        }
    }
    let mut conts = Vec::new();
    find_all(json, "continuationItemViewModel", &mut conts);
    let next = conts
        .iter()
        .find_map(|c| {
            c["continuationCommand"]["innertubeCommand"]["continuationCommand"]["token"]
                .as_str()
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            let mut old = Vec::new();
            find_all(json, "continuationItemRenderer", &mut old);
            old.iter()
                .find_map(|c| find(c, "continuationCommand").and_then(|cc| cc["token"].as_str()).filter(|s| !s.is_empty()))
        })
        .map(str::to_owned);
    (plays, next)
}

/// Продолжение списка треков.
pub(crate) fn more_tracks(json: &Value) -> Result<Page<Track>> {
    let (rows, next) = list_block(json).ok_or_else(|| changed("продолжение списка"))?;
    Ok(Page { items: tracks(rows), next: next.map(|t| format!("{NEXT_LIST}{t}")) })
}

/// Список из библиотеки. Пустая библиотека — это сообщение вместо списка.
pub(crate) fn library_collections(json: &Value) -> Result<Page<Collection>> {
    let Some((rows, next)) = list_block(json) else {
        return if find(json, "messageRenderer").is_some() {
            Ok(Page { items: Vec::new(), next: None })
        } else {
            Err(changed("библиотека"))
        };
    };
    let items = collections(rows);
    // Первая плитка — «Новый плейлист», поэтому одна неразобранная ничего не значит.
    if items.is_empty() && rows.len() > 2 && has_content(rows) {
        return Err(changed("библиотека"));
    }
    Ok(Page { items, next: next.map(|t| format!("{NEXT_LIST}{t}")) })
}

pub(crate) fn library_tracks(json: &Value) -> Result<Page<Track>> {
    if list_block(json).is_none() && find(json, "messageRenderer").is_some() {
        return Ok(Page { items: Vec::new(), next: None });
    }
    more_tracks(json)
}

/// Страница текста для трека из ответа `next`; `None` — текста нет.
pub(crate) fn lyrics_page(json: &Value) -> Result<Option<&str>> {
    let mut tabs = Vec::new();
    find_all(json, "tabRenderer", &mut tabs);
    if tabs.is_empty() {
        return Err(changed("очередь без вкладок"));
    }
    Ok(tabs
        .iter()
        .filter(|t| t["unselectable"] != true)
        .find(|t| items::page_type(&t["endpoint"]) == Some("MUSIC_PAGE_TYPE_TRACK_LYRICS"))
        .and_then(|t| t["endpoint"]["browseEndpoint"]["browseId"].as_str()))
}

/// Вкладка «Похожие» (`MUSIC_PAGE_TYPE_TRACK_RELATED`) из ответа `next`.
pub(crate) fn related_page(json: &Value) -> Option<&str> {
    let mut tabs = Vec::new();
    find_all(json, "tabRenderer", &mut tabs);
    tabs.iter()
        .filter(|t| t["unselectable"] != true)
        .find(|t| items::page_type(&t["endpoint"]) == Some("MUSIC_PAGE_TYPE_TRACK_RELATED"))
        .and_then(|t| t["endpoint"]["browseEndpoint"]["browseId"].as_str())
}

/// Полки вкладки «Похожие» (похожие треки, плейлисты, альбомы, исполнители).
pub(crate) fn related_shelves(json: &Value) -> Result<Vec<Shelf>> {
    let list = find(json, "sectionListRenderer").ok_or_else(|| changed("похожее"))?;
    Ok(array(&list["contents"]).iter().filter_map(section_shelf).collect())
}

/// Идентификатор радио-плейлиста (`RDEM…` или `RDAMPL…`) со страницы исполнителя или альбома.
pub(crate) fn radio_playlist(json: &Value) -> Option<String> {
    if let Some(btn) = find(json, "startRadioButton") {
        let ep = &btn["buttonRenderer"]["navigationEndpoint"];
        let id = ep["watchEndpoint"]["playlistId"]
            .as_str()
            .or_else(|| ep["watchPlaylistEndpoint"]["playlistId"].as_str())
            .filter(|s| !s.is_empty());
        if let Some(id) = id {
            return Some(id.to_owned());
        }
    }
    if let Some(play) = find(json, "watchPlaylistEndpoint")
        && let Some(id) = play["playlistId"].as_str().filter(|s| s.starts_with("RD") || s.starts_with("OLAK"))
    {
        return Some(if id.starts_with("RD") { id.to_owned() } else { format!("RDAMPL{id}") });
    }
    None
}

/// Поставщика называем вместе с сервисом: по одному «LyricFind» не понять, что текст пришёл от YouTube Music.
fn source(text: &str) -> String {
    let text = text.trim();
    let name = text.split_once(':').map_or(text, |(_, name)| name.trim());
    if name.is_empty() { "YouTube Music".into() } else { format!("YouTube Music · {name}") }
}

/// Текст с отметками времени из ответа мобильного клиента.
pub(crate) fn timed_lyrics(json: &Value) -> Option<Lyrics> {
    let data = find(json, "lyricsData")?;
    let lines: Vec<LyricLine> = array(&data["timedLyricsData"])
        .iter()
        .filter_map(|line| {
            let start = &line["cueRange"]["startTimeMilliseconds"];
            let at_ms = start.as_u64().or_else(|| start.as_str()?.parse().ok());
            Some(LyricLine::timed(at_ms?, line["lyricLine"].as_str()?))
        })
        .collect();
    (!lines.is_empty()).then(|| Lyrics { lines, source: source(data["sourceMessage"].as_str().unwrap_or_default()) })
}

/// Обычный текст веб-плеера.
pub(crate) fn plain_lyrics(json: &Value) -> Option<Lyrics> {
    let block = find(json, "musicDescriptionShelfRenderer")?;
    let body = text(&block["description"]);
    if body.trim().is_empty() {
        return None;
    }
    let lines = body.lines().map(|l| LyricLine::plain(l.trim_end())).collect();
    Some(Lyrics { lines, source: source(&text(&block["footer"])) })
}

/// Имя и Premium из меню аккаунта. `None` — сервер не считает нас вошедшими.
pub(crate) fn account(json: &Value) -> Option<(String, Option<bool>)> {
    let header = find(json, "activeAccountHeaderRenderer")?;
    let name = text(&header["accountName"]);
    // Предложение купить подписку видят только те, у кого её нет. Обратное не доказано,
    // поэтому без него статус остаётся неизвестным.
    let mut links = Vec::new();
    find_all(json, "browseId", &mut links);
    let premium = links.iter().any(|id| id.as_str() == Some("SPunlimited")).then_some(false);
    (!name.is_empty()).then_some((name, premium))
}

/// Стоит ли отметка «нравится» у трека, по ответу `next`.
pub(crate) fn liked(json: &Value, video: &str) -> Option<bool> {
    let mut buttons = Vec::new();
    find_all(json, "likeButtonRenderer", &mut buttons);
    buttons.iter().find(|b| b["target"]["videoId"] == video).and_then(|b| b["likeStatus"].as_str()).map(|s| s == "LIKE")
}

/// Что `next` знает о самом видео.
#[derive(Debug, PartialEq)]
pub(crate) struct Panel {
    /// Это клип или видео, а не звук альбома с неподвижной обложкой.
    pub moving: bool,
    pub length_ms: Option<u64>,
    /// Клип к песне и как он ложится на её запись.
    pub pair: Option<(String, Vec<Segment>)>,
}

fn is_clip(value: &Value) -> bool {
    matches!(find(value, "musicVideoType").and_then(Value::as_str), Some("MUSIC_VIDEO_TYPE_OMV" | "MUSIC_VIDEO_TYPE_UGC"))
}

pub(crate) fn panel(json: &Value, video: &str) -> Option<Panel> {
    let length = |p: &Value| items::duration_ms(&text(&p["lengthText"]));
    let mut panels = Vec::new();
    find_all(json, "playlistPanelVideoRenderer", &mut panels);
    let own = panels.into_iter().find(|p| p["videoId"] == video)?;
    let (moving, length_ms) = (is_clip(own), length(own));

    let mut wrappers = Vec::new();
    find_all(json, "playlistPanelVideoWrapperRenderer", &mut wrappers);
    let pair = wrappers
        .iter()
        .find(|w| w["primaryRenderer"]["playlistPanelVideoRenderer"]["videoId"] == video)
        .and_then(|w| w["counterpart"].as_array()?.first())
        .and_then(|c| {
            let clip = &c["counterpartRenderer"]["playlistPanelVideoRenderer"];
            let raw = clip["videoId"].as_str().filter(|_| is_clip(clip))?.to_owned();
            let segments = segments(&c["segmentMap"]);
            // Без карты верим только одинаковой длине.
            (!segments.is_empty() || close(length_ms, length(clip))).then_some((raw, segments))
        });
    Some(Panel { moving, length_ms, pair })
}

/// Числа YouTube пишет строками.
fn segments(map: &Value) -> Vec<Segment> {
    let ms = |s: &Value, key: &str| s[key].as_u64().or_else(|| s[key].as_str()?.parse().ok());
    array(&map["segment"])
        .iter()
        .filter_map(|s| {
            Some(Segment {
                track_ms: ms(s, "primaryVideoStartTimeMilliseconds")?,
                clip_ms: ms(s, "counterpartVideoStartTimeMilliseconds")?,
                length_ms: ms(s, "durationMilliseconds")?,
            })
        })
        .collect()
}

/// Длину пишут в целых секундах, поэтому разница в секунду — ещё та же запись.
fn close(a: Option<u64>, b: Option<u64>) -> bool {
    a.zip(b).is_some_and(|(a, b)| a.abs_diff(b) <= 1000)
}

/// Официальные клипы из поиска по видео. Любительские могут оказаться чем угодно.
pub(crate) fn clips(json: &Value) -> Vec<Track> {
    let mut rows = Vec::new();
    find_all(json, "musicResponsiveListItemRenderer", &mut rows);
    rows.into_iter()
        .filter(|r| find(r, "musicVideoType").and_then(Value::as_str) == Some("MUSIC_VIDEO_TYPE_OMV"))
        .filter_map(|r| match items::list_item(r) {
            Some(Item::Track(track)) => Some(track),
            _ => None,
        })
        .collect()
}

/// Клип на ту же запись: другая длина значит другую версию, и картинка разъедется со звуком.
pub(crate) fn same_recording(track: &Track, length_ms: Option<u64>, clip: &Track) -> bool {
    let artist = track.artists.iter().any(|a| {
        let name = plain(&a.name);
        !name.is_empty() && clip.artists.iter().any(|b| plain(&b.name) == name)
    });
    artist && close(length_ms, clip.duration_ms) && bare_title(&track.title) == bare_title(&clip.title)
}

fn plain(text: &str) -> String {
    text.to_lowercase().replace('ё', "е").chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Название без «(feat. …)» и «(Official Video)». «(Live)» и «(Remix)» остаются: это другая запись.
fn bare_title(title: &str) -> String {
    const IDLE: [&str; 8] = ["feat", "ft.", "ft ", "official", "music video", "video", "клип", "премьера"];
    let mut out = String::new();
    let mut rest = title;
    while let Some(start) = rest.find(['(', '[']) {
        out.push_str(&rest[..start]);
        let inside = &rest[start + 1..];
        let Some(end) = inside.find([')', ']']) else { break };
        let note = inside[..end].to_lowercase();
        if !IDLE.iter().any(|w| note.starts_with(w)) {
            out.push_str(&note);
        }
        rest = &inside[end + 1..];
    }
    out.push_str(rest);
    plain(&out)
}

/// Треки радио-очереди из ответа `next` (`playlistPanelVideoRenderer`).
pub(crate) fn radio_tracks(json: &Value, skip_video: Option<&str>) -> Vec<Track> {
    let mut panels = Vec::new();
    find_all(json, "playlistPanelVideoRenderer", &mut panels);
    let mut out = Vec::new();
    for item in panels {
        let Some(video) = item["videoId"].as_str().filter(|v| !v.is_empty()) else {
            continue;
        };
        if skip_video == Some(video) {
            continue;
        }
        let title = text(&item["title"]);
        if title.is_empty() {
            continue;
        }
        let mut artists = Vec::new();
        let mut album = None;
        let mut album_id = None;
        for run in array(&item["longBylineText"]["runs"]) {
            let Some(t) = run["text"].as_str() else { continue };
            let ep = &run["navigationEndpoint"];
            match items::page_type(ep) {
                Some("MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL") => {
                    let id = ep["browseEndpoint"]["browseId"].as_str().map(|raw| mid(Kind::Artist, raw));
                    artists.push(ArtistRef { name: t.to_owned(), id });
                }
                Some("MUSIC_PAGE_TYPE_ALBUM") => {
                    album = Some(t.to_owned());
                    album_id = ep["browseEndpoint"]["browseId"].as_str().map(|raw| mid(Kind::Album, raw));
                }
                _ => {}
            }
        }
        if artists.is_empty() {
            let fallback = text(&item["shortBylineText"]);
            if !fallback.is_empty() {
                artists.push(ArtistRef { name: fallback, id: None });
            }
        }
        let len_text = text(&item["lengthText"]);
        let duration_ms = len_text.split(':').try_fold(0u64, |acc, p| p.trim().parse::<u64>().ok().map(|v| acc * 60 + v)).map(|s| s * 1000);
        out.push(Track {
            id: mid(Kind::Track, video),
            title,
            artists,
            album,
            album_id,
            duration_ms,
            added_at: None,
            plays: None,
            artwork: items::artwork(&item["thumbnail"]),
            url: Some(format!("{}/watch?v={video}", crate::innertube::ORIGIN)),
        });
    }
    out
}
