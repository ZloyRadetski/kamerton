//! Разбор записанных анонимных ответов (обрезаны и очищены от меток; тексты песен заменены)
//! и поведение сервиса на локальном сервере вместо YouTube. Ответы библиотеки и вошедшего
//! аккаунта записать нечем — они составлены по ytmusicapi.

use crate::{YtMusic, parse};
use kamerton_core::{
    AuthState, Error, Kind, LibraryPage, LibrarySection, LoginInput, LoginProgress, MediaId, MemorySecrets, SecretStore, Service,
    StreamResolver,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

macro_rules! fixture {
    ($name:literal) => {
        serde_json::from_str::<Value>(include_str!(concat!("../tests/fixtures/", $name, ".json"))).unwrap()
    };
}

fn id(kind: Kind, raw: &str) -> MediaId {
    MediaId::new("ytmusic", kind, raw)
}

#[test]
fn home_shelves_and_continuation() {
    let (shelves, next) = parse::home(&fixture!("home")).unwrap();
    assert_eq!(shelves.len(), 2);
    assert_eq!(next.as_deref(), Some("TOKEN"));
    for item in shelves.iter().flat_map(|s| &s.items) {
        assert!(!item.title.is_empty());
        assert!(item.url.as_deref().unwrap().starts_with("https://music.youtube.com/"));
        assert!(item.artwork.0.iter().all(|a| a.width > 0));
        assert!(!item.id.raw.starts_with("VL"));
    }
    let (more, _) = parse::home(&fixture!("home_more")).unwrap();
    assert_eq!(more.len(), 1);
}

#[test]
fn search_songs_have_details() {
    let found = parse::search(&fixture!("search_songs")).unwrap();
    assert_eq!(found.tracks.len(), 3);
    for track in &found.tracks {
        assert!(track.duration_ms.unwrap() > 60_000, "{}", track.title);
        assert!(track.artists.iter().any(|a| a.id.is_some()), "{}", track.title);
        assert!(track.album.is_some());
        assert!(track.album_id.as_ref().is_some_and(|a| a.kind == Kind::Album));
        assert_eq!(track.url.as_deref().unwrap(), format!("https://music.youtube.com/watch?v={}", track.id.raw));
        assert!(track.artwork.0.last().unwrap().width >= 500);
        assert!(track.plays.is_some(), "{}", track.title);
    }
    assert_eq!(found.tracks[0].plays.as_deref(), Some("309\u{a0}млн"));
}

#[test]
fn search_albums_and_mixed_results() {
    let albums = parse::search(&fixture!("search_albums")).unwrap();
    assert!(!albums.collections.is_empty() && albums.collections.iter().all(|c| c.id.kind == Kind::Album));

    let mixed = parse::search(&fixture!("search_mixed")).unwrap();
    let kinds: Vec<Kind> = mixed.collections.iter().map(|c| c.id.kind).collect();
    for kind in [Kind::Artist, Kind::Album, Kind::Playlist] {
        assert!(kinds.contains(&kind), "{kind:?}: {kinds:?}");
    }
    assert!(!mixed.tracks.is_empty());
    assert!(mixed.tracks.iter().all(|t| !t.title.contains("Full Episode")), "выпуски подкастов пропускаем");
}

#[test]
fn album_page() {
    let album = id(Kind::Album, "MPREb_K8qWMWVqXGi");
    let page = parse::collection_page(&album, &fixture!("album")).unwrap();
    assert_eq!(page.info.title, "Random Access Memories");
    assert_eq!(page.info.track_count, Some(13));
    assert!(page.info.subtitle.contains("Daft Punk") && page.info.subtitle.contains("2013"), "{}", page.info.subtitle);
    assert_eq!(page.tracks.len(), 3);
    for track in &page.tracks {
        assert_eq!(track.album.as_deref(), Some("Random Access Memories"));
        assert!(track.artists.iter().any(|a| a.name == "Daft Punk"));
        assert!(track.duration_ms.is_some() && !track.artwork.0.is_empty());
        assert!(track.plays.is_some(), "{}", track.title);
    }
    assert_eq!(page.tracks[0].plays.as_deref(), Some("56\u{a0}млн"));
    assert_eq!(page.next, None);
    assert!(!page.shelves.is_empty());
}

#[test]
fn playlist_page_and_its_continuation() {
    let list = id(Kind::Playlist, "PLciALUPf8sIJlvH350O8PWh4UbSbOffSJ");
    let page = parse::collection_page(&list, &fixture!("playlist")).unwrap();
    assert_eq!(page.tracks.len(), 3);
    assert_eq!(page.tracks[0].added_at, Some(1_656_474_812));
    assert_eq!(page.tracks[2].added_at, Some(1_598_316_073));
    assert_eq!(page.info.track_count, Some(496));
    assert_eq!(page.next.as_deref(), Some("c:TOKEN"));
    let more = parse::more_tracks(&fixture!("playlist_more")).unwrap();
    assert_eq!(more.items.len(), 2);
    assert_eq!(more.items[0].added_at, Some(1_555_900_851));
    assert_eq!(more.next.as_deref(), Some("c:TOKEN"));
}

#[test]
fn web_playlist_plays_extracts_lockups_legacy_and_continuation() {
    let sample = json!({
        "contents": {
            "items": [
                {
                    "lockupViewModel": {
                        "contentId": "v1",
                        "metadata": {
                            "lockupMetadataViewModel": {
                                "metadata": {
                                    "contentMetadataViewModel": {
                                        "metadataRows": [
                                            {"metadataParts": [{"text": {"content": "Artist"}}]},
                                            {"metadataParts": [{"text": {"content": "166\u{a0}млн просмотров"}}, {"text": {"content": "9 лет назад"}}]}
                                        ]
                                    }
                                }
                            }
                        }
                    }
                },
                {
                    "playlistVideoRenderer": {
                        "videoId": "v2",
                        "videoInfo": {"runs": [{"text": "112K views"}, {"text": " • "}, {"text": "2 years ago"}]}
                    }
                },
                {
                    "continuationItemViewModel": {
                        "continuationCommand": {
                            "innertubeCommand": {
                                "continuationCommand": {"token": "NEXT_WEB"}
                            }
                        }
                    }
                }
            ]
        }
    });
    let (plays, next) = parse::web_playlist_plays(&sample);
    assert_eq!(plays.get("v1").map(String::as_str), Some("166\u{a0}млн"));
    assert_eq!(plays.get("v2").map(String::as_str), Some("112K"));
    assert_eq!(next.as_deref(), Some("NEXT_WEB"));
}

#[test]
fn artist_page() {
    let artist = id(Kind::Artist, "UCRr1xG_2WIDs18a6cIiCxeA");
    let page = parse::collection_page(&artist, &fixture!("artist")).unwrap();
    assert_eq!(page.info.title, "Daft Punk");
    assert_eq!(
        page.info.artwork.best(400),
        Some("https://lh3.googleusercontent.com/qLhu6Py_4_xoBsoubKQsXlhOQGqU9YU1ZRAbFusF0LlrPkXbbpu7bEh-k_ZtE4JwLgubvucAQqcK1hRk=w544-h544-p-l90-rj")
    );
    assert_eq!(page.tracks.len(), 3);
    assert_eq!(page.tracks[0].plays.as_deref(), Some("1,2\u{a0}млрд"));
    assert!(page.shelves.len() >= 2);
    let (list, shown) = parse::split_top(page.next.as_deref().unwrap()).unwrap();
    assert!(list.starts_with("VL"));
    assert_eq!(shown, page.tracks.iter().map(|t| t.id.raw.as_str()).collect::<Vec<_>>());
}

#[test]
fn lyrics_of_both_kinds() {
    let page = parse::lyrics_page(&fixture!("next")).unwrap().unwrap().to_owned();
    assert!(page.starts_with("MPLY"), "{page}");

    let timed = parse::timed_lyrics(&fixture!("lyrics_timed")).unwrap();
    assert_eq!(timed.lines.len(), 3);
    assert!(timed.lines.iter().all(|l| l.at_ms.is_some()));
    assert!(!timed.source.contains(':'));
    assert!(timed.source.starts_with("YouTube Music · "), "{}", timed.source);

    let plain = parse::plain_lyrics(&fixture!("lyrics_plain")).unwrap();
    assert_eq!(plain.lines.len(), 4);
    assert!(plain.lines.iter().all(|l| l.at_ms.is_none()));
    assert!(parse::timed_lyrics(&fixture!("lyrics_plain")).is_none());
}

#[test]
fn anonymous_has_no_account() {
    assert_eq!(parse::account(&fixture!("account_anonymous")), None);
}

#[test]
fn unreadable_pages_are_reported() {
    let junk = json!({"contents": {"somethingNewRenderer": {}}});
    let changed = |r: Result<(), Error>| assert!(matches!(r, Err(Error::ServiceChanged(_))), "{r:?}");
    changed(parse::home(&junk).map(drop));
    changed(parse::search(&junk).map(drop));
    changed(parse::collection_page(&id(Kind::Album, "x"), &junk).map(drop));
    changed(parse::more_tracks(&junk).map(drop));
    changed(parse::library_collections(&junk).map(drop));
    changed(parse::lyrics_page(&junk).map(drop));
}

#[test]
fn unknown_items_are_skipped() {
    let mut page = fixture!("playlist");
    let rows = page.pointer_mut(
        "/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents/0/musicPlaylistShelfRenderer/contents",
    );
    rows.unwrap().as_array_mut().unwrap().insert(0, json!({"brandNewRenderer": {}}));
    let page = parse::collection_page(&id(Kind::Playlist, "x"), &page).unwrap();
    assert_eq!(page.tracks.len(), 3);
}

fn tile(title: &str, browse: &str, page_type: &str) -> Value {
    json!({"musicTwoRowItemRenderer": {
        "title": {"runs": [{"text": title}]},
        "subtitle": {"runs": [{"text": "Плейлист"}, {"text": " • "}, {"text": "12 треков"}]},
        "navigationEndpoint": {"browseEndpoint": {"browseId": browse, "browseEndpointContextSupportedConfigs":
            {"browseEndpointContextMusicConfig": {"pageType": page_type}}}}
    }})
}

fn grid(items: Vec<Value>) -> Value {
    json!({"contents": {"singleColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {"content": {"sectionListRenderer":
        {"contents": [{"gridRenderer": {"items": items, "continuations": [{"nextContinuationData": {"continuation": "G"}}]}}]}}}}]}}})
}

#[test]
fn library_grid_and_empty_library() {
    let new = json!({"musicTwoRowItemRenderer": {"title": {"runs": [{"text": "Новый плейлист"}]}, "navigationEndpoint": {"createPlaylistEndpoint": {}}}});
    let page = parse::library_collections(&grid(vec![new, tile("Моё", "VLPL123", "MUSIC_PAGE_TYPE_PLAYLIST")])).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id.raw, "PL123");
    assert_eq!(page.items[0].track_count, Some(12));
    assert_eq!(page.next.as_deref(), Some("c:G"));

    let empty = json!({"contents": {"messageRenderer": {}}});
    assert!(parse::library_collections(&empty).unwrap().items.is_empty());
    assert!(parse::library_tracks(&empty).unwrap().items.is_empty());
}

// ---------- сервис целиком ----------

struct Request {
    path: String,
    headers: String,
    body: Value,
}

type Handler = Arc<dyn Fn(&Request, &str) -> (u16, String) + Send + Sync>;

/// Крошечный HTTP-сервер вместо YouTube; запоминает всё, что у него спросили.
async fn server(handler: impl Fn(&Request, &str) -> (u16, String) + Send + Sync + 'static) -> (String, Arc<Mutex<Vec<Request>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log: Arc<Mutex<Vec<Request>>> = Arc::default();
    let (handler, seen, own) = (Arc::new(handler) as Handler, log.clone(), base.clone());
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve(socket, handler.clone(), seen.clone(), own.clone()));
        }
    });
    (base, log)
}

async fn serve(mut socket: TcpStream, handler: Handler, log: Arc<Mutex<Vec<Request>>>, base: String) {
    let mut data = Vec::new();
    loop {
        let end = loop {
            if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            let mut chunk = [0; 4096];
            match socket.read(&mut chunk).await {
                Ok(n) if n > 0 => data.extend_from_slice(&chunk[..n]),
                _ => return,
            }
        };
        let head = String::from_utf8_lossy(&data[..end]).into_owned();
        let length =
            head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse::<usize>().ok()).unwrap_or(0);
        while data.len() < end + length {
            let mut chunk = [0; 4096];
            match socket.read(&mut chunk).await {
                Ok(n) if n > 0 => data.extend_from_slice(&chunk[..n]),
                _ => return,
            }
        }
        let request = Request {
            path: head.split_whitespace().nth(1).unwrap_or_default().to_owned(),
            headers: head.to_ascii_lowercase(),
            body: serde_json::from_slice(&data[end..end + length]).unwrap_or_default(),
        };
        data.drain(..end + length);
        let (status, body) = handler(&request, &base);
        log.lock().unwrap().push(request);
        // Для переадресации обработчик отдаёт вместо тела новый адрес.
        let location = if status == 302 { format!("Location: {body}\r\n") } else { String::new() };
        let response = format!("HTTP/1.1 {status} X\r\n{location}Content-Length: {}\r\n\r\n{body}", body.len());
        if socket.write_all(response.as_bytes()).await.is_err() {
            return;
        }
    }
}

const COOKIE: &str = "SAPISID=secret-sapisid; __Secure-3PAPISID=secret-three; LOGIN_INFO=secret-info";

fn account_menu() -> String {
    json!({"actions": [{"openPopupAction": {"popup": {"multiPageMenuRenderer": {"header":
        {"activeAccountHeaderRenderer": {"accountName": {"runs": [{"text": "Тест"}]}}}}}}}]})
    .to_string()
}

fn logged_in(mut body: Value, value: &str) -> String {
    body["responseContext"] = json!({"serviceTrackingParams": [{"params": [{"key": "logged_in", "value": value}]}]});
    body.to_string()
}

async fn submit(service: &YtMusic, value: &str) -> Result<LoginProgress, Error> {
    service.login_submit("cookie", LoginInput::Value(value.into())).await
}

#[tokio::test]
async fn sign_in_restore_and_sign_out() {
    let expired = Arc::new(Mutex::new(false));
    let flag = expired.clone();
    let (base, log) = server(move |request, _| {
        if request.path.contains("account_menu") {
            (200, account_menu())
        } else {
            let value = if *flag.lock().unwrap() { "0" } else { "1" };
            let tiles = [("Понравившаяся музыка", "VLLM"), ("Моё", "VLPL1")].map(|(title, id)| tile(title, id, "MUSIC_PAGE_TYPE_PLAYLIST"));
            (200, logged_in(grid(tiles.to_vec()), value))
        }
    })
    .await;
    let secrets = Arc::new(MemorySecrets::default());
    let service = YtMusic::with_base(secrets.clone(), None, &base).unwrap();
    assert_eq!(service.restore().await.unwrap(), AuthState::SignedOut);
    assert_eq!(service.library(LibrarySection::Playlists, None).await.unwrap_err(), Error::AuthRequired);
    assert!(log.lock().unwrap().is_empty(), "без входа в сеть не ходим");

    let first = service.login_start().await.unwrap();
    let LoginProgress::Next(second) = service.login_submit(first.id, LoginInput::Continue).await.unwrap() else { panic!() };
    assert_eq!((first.number, second.number, second.total), (1, 2, 2));
    assert!(matches!(submit(&service, "PREF=1").await, Err(Error::InvalidInput(_))));

    let done = submit(&service, &format!("cookie: {COOKIE}")).await.unwrap();
    let state = AuthState::SignedIn { account: "Тест".into(), premium: None };
    assert_eq!(done, LoginProgress::Done(state.clone()));
    {
        let log = log.lock().unwrap();
        let headers = &log.last().unwrap().headers;
        assert!(headers.contains("authorization: sapisidhash ") && headers.contains("secret-info"));
    }
    let LibraryPage::Collections(page) = service.library(LibrarySection::Playlists, None).await.unwrap() else { panic!() };
    assert_eq!(page.items.iter().map(|c| c.id.raw.as_str()).collect::<Vec<_>>(), ["PL1"], "лайки показывает само приложение");

    let again = YtMusic::with_base(secrets.clone(), None, &base).unwrap();
    assert_eq!(again.restore().await.unwrap(), state);

    *expired.lock().unwrap() = true;
    assert_eq!(again.library(LibrarySection::Playlists, None).await.unwrap_err(), Error::AuthRequired);

    again.logout().await.unwrap();
    assert_eq!(again.auth(), AuthState::SignedOut);
    assert!(secrets.get("ytmusic.session").unwrap().is_none());
    assert!(secrets.get("ytmusic.cookie.0").unwrap().is_none());
}

#[tokio::test]
async fn refused_cookies_are_not_stored() {
    let (base, _) = server(|_, _| (200, logged_in(json!({}), "0"))).await;
    let secrets = Arc::new(MemorySecrets::default());
    let service = YtMusic::with_base(secrets.clone(), None, &base).unwrap();
    assert!(matches!(submit(&service, COOKIE).await, Err(Error::InvalidInput(_))));
    assert_eq!(service.auth(), AuthState::SignedOut);
    assert!(secrets.get("ytmusic.session").unwrap().is_none());
}

#[tokio::test]
async fn likes_and_playlists_send_the_right_requests() {
    let (base, log) = server(|request, _| {
        if request.path.contains("account_menu") {
            (200, account_menu())
        } else if request.path.contains("/next") {
            (200, json!({"a": {"likeButtonRenderer": {"target": {"videoId": "v1"}, "likeStatus": "LIKE"}}}).to_string())
        } else if request.path.contains("edit_playlist") {
            let ok = request.body["playlistId"] == "PL1";
            (200, json!({"status": if ok { "STATUS_SUCCEEDED" } else { "STATUS_FAILED" }}).to_string())
        } else {
            (200, "{}".into())
        }
    })
    .await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let track = id(Kind::Track, "v1");
    assert_eq!(service.set_liked(&track, true).await, Err(Error::AuthRequired));
    submit(&service, COOKIE).await.unwrap();

    assert!(service.is_liked(&track).await.unwrap());
    service.set_liked(&track, false).await.unwrap();
    assert!(service.add_to_playlist(&id(Kind::Playlist, "PL1"), &track).await.unwrap());
    assert_eq!(service.set_liked(&id(Kind::Album, "MPREb"), true).await, Err(Error::Unsupported));

    let log = log.lock().unwrap();
    let unlike = log.iter().find(|r| r.path.contains("like/removelike")).unwrap();
    assert_eq!(unlike.body["target"]["videoId"], "v1");
    let add = log.iter().find(|r| r.path.contains("edit_playlist")).unwrap();
    assert_eq!(add.body["actions"][0], json!({"action": "ACTION_ADD_VIDEO", "addedVideoId": "v1"}));
}

/// Строка плейлиста: видео, метка строки и действие в меню, если плейлист свой.
fn playlist_row(video: &str, row: &str) -> Value {
    json!({"musicResponsiveListItemRenderer": {
        "playlistItemData": {"videoId": video, "playlistSetVideoId": row},
        "flexColumns": [{"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": video}]}}}],
        "menu": {"menuRenderer": {"items": [{"menuServiceItemRenderer": {"serviceEndpoint": {"playlistEditEndpoint":
            {"actions": [{"action": "ACTION_REMOVE_VIDEO", "setVideoId": row, "removedVideoId": video}]}}}}]}}
    }})
}

/// Две страницы: v1 лежит на обеих, а v9 — только среди рекомендаций под списком.
fn own_playlist(continuation: bool) -> Value {
    if continuation {
        let mut suggested = playlist_row("v9", "");
        suggested["musicResponsiveListItemRenderer"]["menu"] = json!({});
        suggested["musicResponsiveListItemRenderer"]["playlistItemData"] = json!({"videoId": "v9"});
        return json!({"onResponseReceivedActions": [{"appendContinuationItemsAction":
            {"continuationItems": [playlist_row("v3", "S3"), playlist_row("v1", "S4"), suggested]}}]});
    }
    json!({
        "header": {"musicEditablePlaylistDetailHeaderRenderer": {"header": {"musicResponsiveHeaderRenderer": {"title": {"runs": [{"text": "Моё"}]}}}}},
        "contents": {"twoColumnBrowseResultsRenderer": {"secondaryContents": {"sectionListRenderer": {"contents": [
            {"musicPlaylistShelfRenderer": {
                "contents": [playlist_row("v1", "S1"), playlist_row("v2", "S2")],
                "continuations": [{"nextContinuationData": {"continuation": "NEXT"}}]
            }}
        ]}}}}
    })
}

#[tokio::test]
async fn tracks_already_in_playlist_are_found_and_removed() {
    let (base, log) = server(|request, _| {
        let removes = request.body["actions"][0]["action"] == "ACTION_REMOVE_VIDEO";
        let body = if request.path.contains("account_menu") {
            return (200, account_menu());
        } else if request.path.contains("edit_playlist") {
            json!({"status": if removes { "STATUS_SUCCEEDED" } else { "STATUS_FAILED" }})
        } else if request.path.contains("get_add_to_playlist") {
            let option = |id: &str, has: &str| json!({"playlistAddToOptionRenderer": {"playlistId": id, "containsSelectedVideos": has}});
            json!({"contents": [{"addToPlaylistRenderer": {"playlists": [option("PL1", "ALL"), option("PL2", "NONE")]}}]})
        } else {
            own_playlist(request.body.get("continuation").is_some())
        };
        (200, body.to_string())
    })
    .await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    submit(&service, COOKIE).await.unwrap();
    let (list, track) = (id(Kind::Playlist, "PL1"), |raw| id(Kind::Track, raw));

    assert!(service.open(&list).await.unwrap().editable);
    // v3 — на второй странице, v9 — только в рекомендациях, это не «уже есть».
    assert_eq!(service.add_to_playlist(&list, &track("v1")).await, Ok(false));
    assert_eq!(service.add_to_playlist(&list, &track("v3")).await, Ok(false));
    assert!(matches!(service.add_to_playlist(&list, &track("v9")).await, Err(Error::Unavailable(_))));
    assert_eq!(service.playlists_with(&track("v1")).await.unwrap(), [list.clone()]);

    log.lock().unwrap().clear();
    service.remove_from_playlist(&list, &track("v1")).await.unwrap();
    service.remove_from_playlist(&list, &track("v9")).await.unwrap();
    let log = log.lock().unwrap();
    let edits: Vec<_> = log.iter().filter(|r| r.path.contains("edit_playlist")).collect();
    assert_eq!(edits.len(), 1, "убирать нечего — и просить не о чем");
    let remove = |row: &str| json!({"action": "ACTION_REMOVE_VIDEO", "setVideoId": row, "removedVideoId": "v1"});
    assert_eq!(edits[0].body["playlistId"], "PL1");
    assert_eq!(edits[0].body["actions"], json!([remove("S1"), remove("S4")]));
}

fn player(base: &str, client: &str) -> String {
    json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "248"},
        "streamingData": {"adaptiveFormats": [{"itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
            "bitrate": 130_000, "contentLength": "4000000", "url": format!("{base}/media/{client}")}]}
    })
    .to_string()
}

#[tokio::test]
async fn resolve_skips_a_client_whose_stream_is_cut_off() {
    let (base, log) = server(|request, base| {
        let client = request.body["context"]["client"]["clientName"].as_str().unwrap_or_default();
        match request.path.as_str() {
            "/media/IOS_PRODUCER" => (206, "ab".into()),
            // Как у YouTube: на отметке ровно в мегабайт ещё отвечает, а конец уже не отдаёт.
            path if path.starts_with("/media/") => {
                if request.headers.contains("range: bytes=1048576-") {
                    (206, "ab".into())
                } else {
                    (403, String::new())
                }
            }
            _ => (200, player(base, client)),
        }
    })
    .await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let stream = service.resolve(&id(Kind::Track, "v1")).await.unwrap();
    assert!(stream.url.ends_with("/media/IOS_PRODUCER"));
    assert_eq!((stream.content_length, stream.duration_ms), (Some(4_000_000), Some(248_000)));
    assert_eq!(stream.headers[0].0, "User-Agent");
    let log = log.lock().unwrap();
    let probes: Vec<_> = log.iter().filter(|r| r.path.starts_with("/media/")).collect();
    assert_eq!(probes.len(), 2);
    assert!(probes.iter().all(|r| r.headers.contains("range: bytes=3999998-3999999")), "проверяем конец файла");
}

#[tokio::test]
async fn probe_follows_redirects() {
    let (base, log) = server(|request, base| {
        let client = request.body["context"]["client"]["clientName"].as_str().unwrap_or_default();
        match request.path.as_str() {
            "/media/moved" => (206, "ab".into()),
            path if path.starts_with("/media/") => (302, "/media/moved".into()),
            _ => (200, player(base, client)),
        }
    })
    .await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let stream = service.resolve(&id(Kind::Track, "v1")).await.unwrap();
    assert!(stream.url.ends_with("/media/moved"), "плееру отдаём конечный адрес");
    let players = log.lock().unwrap().iter().filter(|r| r.path.contains("/player")).count();
    assert_eq!(players, 1, "переадресация — не отказ: других клиентов не спрашиваем");
}

#[tokio::test]
async fn probe_uses_the_players_client() {
    let (base, log) = server(|request, base| {
        let client = request.body["context"]["client"]["clientName"].as_str().unwrap_or_default();
        match request.path.as_str() {
            path if path.starts_with("/media/") => (206, "ab".into()),
            _ => (200, player(base, client)),
        }
    })
    .await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let mark = [(reqwest::header::HeaderName::from_static("x-media"), reqwest::header::HeaderValue::from_static("1"))];
    service.use_media_client(reqwest::Client::builder().no_proxy().default_headers(mark.into_iter().collect()).build().unwrap());
    service.resolve(&id(Kind::Track, "v1")).await.unwrap();
    let log = log.lock().unwrap();
    assert!(log.iter().filter(|r| r.path.starts_with("/media/")).all(|r| r.headers.contains("x-media: 1")));
    assert!(log.iter().filter(|r| r.path.contains("/player")).all(|r| !r.headers.contains("x-media")), "API — своим клиентом");
}

/// Сколько раз спросили плеер, если YouTube первые `refusals` раз отвечает отказом с такой причиной.
async fn players_asked(reason: &'static str, refusals: usize) -> (bool, usize) {
    let left = std::sync::atomic::AtomicUsize::new(refusals);
    let (base, log) = server(move |request, base| match request.path.as_str() {
        path if path.starts_with("/media/") => (206, "ab".into()),
        path if path.contains("/browse") => (200, json!({"responseContext": {"visitorData": "visitor-1"}}).to_string()),
        _ => {
            use std::sync::atomic::Ordering::SeqCst;
            if left.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok() {
                (200, json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": reason}}).to_string())
            } else {
                (200, player(base, "x"))
            }
        }
    })
    .await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let played = service.resolve(&id(Kind::Track, "v1")).await.is_ok();
    let log = log.lock().unwrap();
    let asked: Vec<_> = log.iter().filter(|r| r.path.contains("/player?")).collect();
    assert!(asked.iter().all(|r| r.body["context"]["client"]["visitorData"] == "visitor-1"), "номер посетителя не теряем");
    (played, asked.len())
}

#[tokio::test]
async fn one_limited_client_does_not_stop_the_track() {
    for (limited, plays) in [(1, true), (2, true), (usize::MAX, false)] {
        let left = std::sync::atomic::AtomicUsize::new(limited);
        let (base, log) = server(move |request, base| match request.path.as_str() {
            path if path.starts_with("/media/") => (206, "ab".into()),
            path if path.contains("/browse") => (200, json!({"responseContext": {"visitorData": "visitor-1"}}).to_string()),
            _ => {
                use std::sync::atomic::Ordering::SeqCst;
                if left.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok() {
                    (403, "automated queries".into())
                } else {
                    (200, player(base, "x"))
                }
            }
        })
        .await;
        let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
        let result = service.resolve(&id(Kind::Track, "v1")).await;
        assert_eq!(result.is_ok(), plays);
        if !plays {
            assert_eq!(result.unwrap_err(), Error::RateLimited { retry_after_secs: None });
            let asked = log.lock().unwrap().iter().filter(|r| r.path.contains("/player?")).count();
            assert_eq!(asked, 3, "при настоящей блокировке быстро останавливаемся");
        }
    }
}

/// Молчащее соединение не держит трек, а сработавший клиент в следующий раз идёт первым.
#[tokio::test]
async fn silent_client_is_overtaken_and_the_winner_is_remembered() {
    // Сервер отвечает только второму клиенту, первому — через три секунды.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log: Arc<Mutex<Vec<Request>>> = Arc::default();
    let (seen, own) = (log.clone(), base.clone());
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let handler: Handler = Arc::new(|request, base| {
                if request.path.starts_with("/media/") {
                    return (206, "ab".into());
                }
                if request.path.contains("/player") && request.body["context"]["client"]["clientName"] == "VISIONOS" {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                }
                (200, player(base, "x"))
            });
            let (seen, own) = (seen.clone(), own.clone());
            // Свой поток на соединение: молчание одного не мешает остальным.
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                let socket = socket.into_std().unwrap();
                runtime.block_on(async move { serve(TcpStream::from_std(socket).unwrap(), handler, seen, own).await });
            });
        }
    });
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let started = std::time::Instant::now();
    service.resolve(&id(Kind::Track, "v1")).await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
    let started = std::time::Instant::now();
    service.resolve(&id(Kind::Track, "v1")).await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_millis(400), "{:?}", started.elapsed());
}

#[tokio::test]
async fn random_bot_refusal_is_retried_but_age_limit_is_not() {
    assert_eq!(players_asked("Войдите в аккаунт, чтобы подтвердить, что вы не бот", 5).await, (true, 6));
    // Оба прямых клиента по одному разу, дальше сразу запасной.
    assert_eq!(players_asked("Войдите в аккаунт, чтобы подтвердить свой возраст", 2).await, (true, 3));
}

#[tokio::test]
async fn resolve_says_when_nothing_downloads() {
    let (base, _) = server(|request, base| match request.path.as_str() {
        path if path.starts_with("/media/") => (403, String::new()),
        _ => (200, player(base, "x")),
    })
    .await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let error = service.resolve(&id(Kind::Track, "v1")).await.unwrap_err();
    assert!(matches!(&error, Error::Unavailable(m) if m.contains("начало")), "{error:?}");
}

#[tokio::test]
async fn automated_query_block_is_rate_limiting() {
    let (base, log) = server(|_, _| (403, "<html>your computer may be sending automated queries</html>".into())).await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let limited = Error::RateLimited { retry_after_secs: None };
    assert_eq!(service.home().await.unwrap_err(), limited);
    assert_eq!(service.resolve(&id(Kind::Track, "v1")).await.unwrap_err(), limited);
    assert_eq!(log.lock().unwrap().len(), 4, "по одному повтору на новом соединении, другие клиенты не пробуем");
}

/// Вошедший пользователь: веб-плеер отдаёт что скажут, телевизор — зашифрованный адрес.
fn signed_in_youtube(web: impl Fn() -> (u16, String) + Send + Sync + 'static) -> impl Fn(&Request, &str) -> (u16, String) {
    move |request, base| match request.path.as_str() {
        "/iframe_api" => (200, r"var scriptUrl = 'https:\/\/www.youtube.com\/s\/player\/0a1b2c3d\/www-widgetapi.js'".into()),
        path if path.starts_with("/s/player/0a1b2c3d/") => (200, crate::cipher::tests::PLAYER.into()),
        path if path.contains("account_menu") => (200, account_menu()),
        path if path.starts_with("/media/tv") => (206, "ab".into()),
        path if path.starts_with("/media/") => (403, String::new()),
        _ if request.body["context"]["client"]["clientName"] == "WEB_REMIX" => web(),
        _ => {
            let media = format!("{base}/media/tv?n=abc&expire=1&title=a%26b");
            let cipher = reqwest::Url::parse_with_params("http://x/", [("s", "xSIG=="), ("sp", "sig"), ("url", &media)]).unwrap();
            let mut body: Value = serde_json::from_str(&player(base, "x")).unwrap();
            let format = body["streamingData"]["adaptiveFormats"][0].as_object_mut().unwrap();
            format.remove("url");
            format.insert("signatureCipher".into(), cipher.query().unwrap().into());
            (200, body.to_string())
        }
    }
}

#[tokio::test]
async fn signed_in_stream_is_deciphered_by_the_player_script() {
    let sabr = || (200, r#"{"playabilityStatus":{"status":"OK"},"streamingData":{"serverAbrStreamingUrl":"https://x"}}"#.to_owned());
    let (base, log) = server(signed_in_youtube(sabr)).await;
    let dir = std::env::temp_dir().join(format!("kamerton-ytmusic-test-{}", std::process::id()));
    let track = id(Kind::Track, "v1");
    // Второй запуск программы берёт подготовленный скрипт с диска.
    for run in 0..2 {
        let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), Some(dir.clone()), &base).unwrap();
        submit(&service, COOKIE).await.unwrap();
        for _ in 0..2 {
            let stream = service.resolve(&track).await.unwrap();
            assert_eq!(stream.url, format!("{base}/media/tv?expire=1&title=a%26b&n=cba&sig=SIG%3D%3D"), "запуск {run}");
        }
    }
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(files, ["0a1b2c3d-tv.js"]);

    let log = log.lock().unwrap();
    let tv: Vec<_> = log.iter().filter(|r| r.body["context"]["client"]["clientName"] == "TVHTML5").collect();
    assert_eq!(tv.len(), 4);
    assert_eq!(tv[0].body["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"], 20_810_001);
    assert!(tv[0].headers.contains("secret-sapisid") && tv[0].headers.contains("origin: https://www.youtube.com"));
    assert_eq!(log.iter().filter(|r| r.path.ends_with("tcl.js")).count(), 1, "скрипт скачан один раз");
    let public = log.iter().filter(|r| r.path.starts_with("/s/") || r.path.starts_with("/media/") || r.path == "/iframe_api");
    assert!(public.into_iter().all(|r| !r.headers.contains("secret")), "cookie уходят только в запросы API");
    assert!(log.iter().all(|r| r.body["context"]["client"]["clientName"] != "VISIONOS"));
}

#[tokio::test]
async fn expired_session_asks_to_sign_in_again() {
    let (base, _) = server(signed_in_youtube(|| (401, String::new()))).await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    submit(&service, COOKIE).await.unwrap();
    assert_eq!(service.resolve(&id(Kind::Track, "v1")).await.unwrap_err(), Error::AuthRequired);
}

#[test]
fn related_tab_and_home_track_shelves_parse() {
    assert_eq!(parse::related_page(&fixture!("next")), Some("MPTRt_K8qWMWVqXGi-8"));

    let home = json!({
        "contents": {"singleColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {"content": {"sectionListRenderer": {
            "header": {"chipCloudRenderer": {"chips": [
                {"chipCloudChipRenderer": {"text": {"runs": [{"text": "Подкасты"}]}, "navigationEndpoint": {"browseEndpoint": {"browseId": "FEmusic_home", "params": "POD"}}}},
                {"chipCloudChipRenderer": {"text": {"runs": [{"text": "Релакс"}]}, "navigationEndpoint": {"browseEndpoint": {"browseId": "FEmusic_home", "params": "RELAX"}}}}
            ]}},
            "contents": [
                {"musicCarouselShelfRenderer": {
                    "header": {"musicCarouselShelfBasicHeaderRenderer": {"title": {"runs": [{"text": "Быстрые подборки"}]}}},
                    "contents": [
                        {"musicResponsiveListItemRenderer": {
                            "flexColumns": [
                                {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Pick 1", "navigationEndpoint": {"watchEndpoint": {"videoId": "v1"}}}]}}},
                                {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Artist A"}]}}}
                            ],
                            "playlistItemData": {"videoId": "v1"}
                        }},
                        {"musicTwoRowItemRenderer": {
                            "title": {"runs": [{"text": "Pick 2"}]},
                            "subtitle": {"runs": [{"text": "Artist B"}]},
                            "navigationEndpoint": {"watchEndpoint": {"videoId": "v2"}}
                        }}
                    ]
                }}
            ],
            "continuations": [{"nextContinuationData": {"continuation": "NEXT_HOME"}}]
        }}}}]}}
    });
    let feed = parse::home_feed(&home).unwrap();
    assert_eq!(feed.chips.len(), 1, "подкасты отфильтрованы");
    assert_eq!((feed.chips[0].title.as_str(), feed.chips[0].token.as_str()), ("Релакс", "p:RELAX"));
    assert_eq!(feed.shelves.len(), 1);
    assert_eq!(feed.shelves[0].tracks.len(), 2);
    assert_eq!(feed.shelves[0].tracks[0].id.raw, "v1");
    assert_eq!(feed.shelves[0].tracks[1].id.raw, "v2");
    assert_eq!(feed.next.as_deref(), Some("NEXT_HOME"));
}

#[tokio::test]
async fn related_and_artist_radio_work() {
    let (base, log) = server(|request, _| {
        if request.path.contains("/next") {
            if request.body["playlistId"] == "RDEMartist1" {
                let radio = json!({"contents": {"playlistPanelVideoRenderer": {
                    "videoId": "r1",
                    "title": {"runs": [{"text": "Radio Hit"}]},
                    "shortBylineText": {"runs": [{"text": "Band"}]},
                    "lengthText": {"runs": [{"text": "3:10"}]}
                }}});
                return (200, radio.to_string());
            }
            return (200, fixture!("next").to_string());
        }
        if request.body["browseId"] == "MPTRt_K8qWMWVqXGi-8" {
            let related = json!({"contents": {"sectionListRenderer": {"contents": [
                {"musicShelfRenderer": {
                    "title": {"runs": [{"text": "Вам также может понравиться"}]},
                    "contents": [{"musicResponsiveListItemRenderer": {
                        "flexColumns": [
                            {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Sim 1", "navigationEndpoint": {"watchEndpoint": {"videoId": "s1"}}}]}}},
                            {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Artist S"}]}}}
                        ],
                        "playlistItemData": {"videoId": "s1"}
                    }}]
                }},
                {"musicCarouselShelfRenderer": {
                    "header": {"musicCarouselShelfBasicHeaderRenderer": {"title": {"runs": [{"text": "Похожие исполнители"}]}}},
                    "contents": [tile("Modjo", "UCmodjo", "MUSIC_PAGE_TYPE_ARTIST")]
                }}
            ]}}});
            return (200, related.to_string());
        }
        if request.body["browseId"] == "UCartist1" {
            let artist = json!({
                "header": {"musicImmersiveHeaderRenderer": {
                    "title": {"runs": [{"text": "Artist 1"}]},
                    "startRadioButton": {"buttonRenderer": {"navigationEndpoint": {"watchEndpoint": {"playlistId": "RDEMartist1"}}}}
                }}
            });
            return (200, artist.to_string());
        }
        (200, "{}".into())
    })
    .await;

    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let shelves = service.related(&id(Kind::Track, "4D7u5KF7SP8")).await.unwrap();
    assert_eq!(shelves.len(), 2);
    assert_eq!(shelves[0].tracks[0].title, "Sim 1");
    assert_eq!(shelves[1].items[0].title, "Modjo");

    let radio = service.radio(&id(Kind::Artist, "UCartist1")).await.unwrap();
    assert_eq!(radio.len(), 1);
    assert_eq!(radio[0].title, "Radio Hit");
    assert!(log.lock().unwrap().iter().any(|r| r.body["playlistId"] == "RDEMartist1"));
}

#[tokio::test]
async fn free_account_plays_via_android_vr_without_premium() {
    let (base, log) = server(|request, base| {
        if request.path.contains("account_menu") {
            let menu = json!({"actions": [{"openPopupAction": {"popup": {"multiPageMenuRenderer": {
                "header": {"activeAccountHeaderRenderer": {"accountName": {"runs": [{"text": "Free"}]}}},
                "sections": [{"browseId": "SPunlimited"}]
            }}}}]});
            return (200, menu.to_string());
        }
        let client = request.body["context"]["client"]["clientName"].as_str().unwrap_or_default();
        match request.path.as_str() {
            "/media/ANDROID_VR" => (206, "ab".into()),
            path if path.starts_with("/media/") => (403, String::new()),
            _ if client == "ANDROID_VR" => (200, player(base, client)),
            _ => (401, String::new()),
        }
    })
    .await;

    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let done = submit(&service, COOKIE).await.unwrap();
    assert_eq!(done, LoginProgress::Done(AuthState::SignedIn { account: "Free".into(), premium: Some(false) }));

    let stream = service.resolve(&id(Kind::Track, "v1")).await.unwrap();
    assert!(stream.url.ends_with("/media/ANDROID_VR"));
    let log = log.lock().unwrap();
    let vr = log.iter().find(|r| r.body["context"]["client"]["clientName"] == "ANDROID_VR").unwrap();
    assert_eq!(vr.body["context"]["client"]["androidSdkVersion"], 32);
    assert!(!vr.headers.contains("secret"), "на анонимного клиента ANDROID_VR cookie не уходят");
}

#[tokio::test]
async fn signed_in_remembers_working_client() {
    let sabr = || (200, r#"{"playabilityStatus":{"status":"OK"},"streamingData":{"serverAbrStreamingUrl":"https://x"}}"#.to_owned());
    let (base, log) = server(signed_in_youtube(sabr)).await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    submit(&service, COOKIE).await.unwrap();
    for _ in 0..3 {
        service.resolve(&id(Kind::Track, "v1")).await.unwrap();
    }
    let log = log.lock().unwrap();
    let web = log.iter().filter(|r| r.body["context"]["client"]["clientName"] == "WEB_REMIX" && r.path.contains("/player")).count();
    let tv = log.iter().filter(|r| r.body["context"]["client"]["clientName"] == "TVHTML5" && r.path.contains("/player")).count();
    assert_eq!(web, 1, "после первого отказа WEB_REMIX сразу ходим в TVHTML5");
    assert_eq!(tv, 3);
}

#[tokio::test]
async fn free_account_skips_bot_blocked_anon_after_first_failure() {
    let (base, log) = server(|request, base| {
        if request.path.contains("account_menu") {
            let menu = json!({"actions": [{"openPopupAction": {"popup": {"multiPageMenuRenderer": {
                "header": {"activeAccountHeaderRenderer": {"accountName": {"runs": [{"text": "Free"}]}}},
                "sections": [{"browseId": "SPunlimited"}]
            }}}}]});
            return (200, menu.to_string());
        }
        if request.path == "/iframe_api" {
            return (200, r"var scriptUrl = 'https:\/\/www.youtube.com\/s\/player\/0a1b2c3d\/www-widgetapi.js'".into());
        }
        if request.path.starts_with("/s/player/0a1b2c3d/") {
            return (200, crate::cipher::tests::PLAYER.into());
        }
        if request.path.starts_with("/media/tv") {
            return (206, "ab".into());
        }
        if request.path.contains("/browse") {
            return (200, json!({"responseContext": {"visitorData": "v1"}}).to_string());
        }
        let client = request.body["context"]["client"]["clientName"].as_str().unwrap_or_default();
        if client == "TVHTML5" {
            let mut body: Value = serde_json::from_str(&player(base, "tv")).unwrap();
            body["streamingData"]["adaptiveFormats"][0]["url"] = json!(format!("{base}/media/tv?n=abc&expire=1"));
            return (200, body.to_string());
        }
        (200, json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Войдите в аккаунт, чтобы подтвердить, что вы не бот"}}).to_string())
    })
    .await;

    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    submit(&service, COOKIE).await.unwrap();
    service.resolve(&id(Kind::Track, "v1")).await.unwrap();
    let after_first: usize = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| matches!(r.body["context"]["client"]["clientName"].as_str(), Some("VISIONOS" | "IOS_PRODUCER")))
        .count();
    assert_eq!(after_first, 2, "при наличии входа не крутим 4 раунда анонимных отказов");

    service.resolve(&id(Kind::Track, "v1")).await.unwrap();
    let after_second: usize = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| matches!(r.body["context"]["client"]["clientName"].as_str(), Some("VISIONOS" | "IOS_PRODUCER")))
        .count();
    assert_eq!(after_second, 2, "на втором треке анонимных клиентов пропускаем сразу");
}

/// Просьба подождать останавливает страницы, но не музыку.
#[tokio::test]
async fn limit_stops_pages_but_not_the_stream() {
    let (base, log) = server(|request, base| match request.path.as_str() {
        path if path.starts_with("/media/") => (206, "ab".into()),
        path if path.contains("/player") => (200, player(base, "x")),
        // Отсюда плеер берёт номер посетителя.
        _ if request.body["browseId"] == "FEmusic_home" => (200, json!({"responseContext": {"visitorData": "v"}}).to_string()),
        _ => (429, String::new()),
    })
    .await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let pages = || log.lock().unwrap().iter().filter(|r| r.body["browseId"].as_str().is_some_and(|b| b.starts_with("MPREb"))).count();
    let album = id(Kind::Album, "MPREb_1");
    let (a, b) = tokio::join!(service.open(&album), service.open(&album));
    assert!(matches!(a, Err(Error::RateLimited { .. })) && matches!(b, Err(Error::RateLimited { .. })));
    let asked = pages();
    // Второй раз — это повтор того же запроса через новое соединение, см. `Innertube::post`.
    assert_eq!(asked, 2, "два одинаковых запроса идут одним");
    assert!(matches!(service.open(&id(Kind::Album, "MPREb_2")).await, Err(Error::RateLimited { .. })));
    assert_eq!(pages(), asked, "пока просят подождать, в сеть не ходим");
    service.resolve(&id(Kind::Track, "v1")).await.unwrap();
}

// ---------- клипы ----------

const SONG: &str = "MUSIC_VIDEO_TYPE_ATV";
const CLIP: &str = "MUSIC_VIDEO_TYPE_OMV";

fn queued(video: &str, kind: &str, length: &str) -> Value {
    json!({"playlistPanelVideoRenderer": {"videoId": video, "title": {"runs": [{"text": "Песня"}]}, "lengthText": {"runs": [{"text": length}]},
        "navigationEndpoint": {"watchEndpoint": {"videoId": video, "watchEndpointMusicSupportedConfigs": {"watchEndpointMusicConfig": {"musicVideoType": kind}}}}}})
}

fn paired(own: Value, other: Value, map: Value) -> Value {
    json!({"contents": [queued("other", CLIP, "1:00"),
        {"playlistPanelVideoWrapperRenderer": {"primaryRenderer": own, "counterpart": [{"counterpartRenderer": other, "segmentMap": map}]}}]})
}

#[test]
fn clip_of_the_playing_song() {
    let map = json!({"segment": [
        {"primaryVideoStartTimeMilliseconds": "0", "counterpartVideoStartTimeMilliseconds": "12000", "durationMilliseconds": "60000"},
        {"primaryVideoStartTimeMilliseconds": 60000, "counterpartVideoStartTimeMilliseconds": 80000, "durationMilliseconds": 5000},
        {"primaryVideoStartTimeMilliseconds": "нет"},
    ]});
    let pair = |kind, length, map| parse::panel(&paired(queued("v1", SONG, "3:20"), queued("v2", kind, length), map), "v1").unwrap().pair;

    let (video, segments) = pair(CLIP, "4:00", map.clone()).unwrap();
    assert_eq!(video, "v2");
    assert_eq!(segments.iter().map(|s| (s.track_ms, s.clip_ms, s.length_ms)).collect::<Vec<_>>(), [(0, 12_000, 60_000), (60_000, 80_000, 5_000)]);
    assert_eq!(pair(CLIP, "3:21", Value::Null), Some(("v2".into(), Vec::new())), "без карты хватает той же длины");
    assert_eq!(pair(CLIP, "4:00", Value::Null), None, "без карты другая длина разъедется со звуком");
    assert_eq!(pair(SONG, "3:20", map), None, "пара — тоже неподвижная обложка");

    let song = parse::panel(&json!([queued("v1", SONG, "3:20")]), "v1").unwrap();
    assert_eq!((song.moving, song.length_ms, song.pair), (false, Some(200_000), None));
    assert!(parse::panel(&json!([queued("v1", CLIP, "3:20")]), "v1").unwrap().moving);
    assert!(parse::panel(&json!([queued("v3", CLIP, "3:20")]), "v1").is_none());
}

fn found_clip(video: &str, title: &str, artist: &str, kind: &str, length: &str) -> Value {
    let column = |runs: Value| json!({"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": runs}}});
    json!({"musicResponsiveListItemRenderer": {
        "playlistItemData": {"videoId": video},
        "flexColumns": [
            column(json!([{"text": title, "navigationEndpoint": {"watchEndpoint": {"videoId": video,
                "watchEndpointMusicSupportedConfigs": {"watchEndpointMusicConfig": {"musicVideoType": kind}}}}}])),
            column(json!([{"text": artist, "navigationEndpoint": {"browseEndpoint": {"browseId": "UC1", "browseEndpointContextSupportedConfigs":
                {"browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ARTIST"}}}}}, {"text": " • "}, {"text": length}])),
        ]}})
}

#[test]
fn only_a_clip_of_the_same_recording_fits() {
    let one = |title: &str, artist: &str, length: &str| parse::clips(&found_clip("c", title, artist, CLIP, length)).remove(0);
    let song = one("Ёлка (feat. Гость)", "Группа", "3:20");
    let fits = |title, artist, length| parse::same_recording(&song, song.duration_ms, &one(title, artist, length));
    assert!(fits("Елка", "группа", "3:20"));
    assert!(fits("Ёлка [Official Video]", "Группа", "3:21"));
    assert!(!fits("Ёлка", "Группа", "3:22"), "другая длина");
    assert!(!fits("Ёлка (Live)", "Группа", "3:20"), "концерт — другая запись");
    assert!(!fits("Ёлка", "Кавер-группа", "3:20"));
    assert!(!parse::same_recording(&song, None, &one("Ёлка", "Группа", "3:20")), "длина неизвестна");
    assert!(parse::clips(&found_clip("c", "Ёлка", "Группа", "MUSIC_VIDEO_TYPE_UGC", "3:20")).is_empty(), "любительские не берём");
}

/// Без входа пары в ответе нет: клип находится поиском, а картинка подбирается по размеру экрана.
#[tokio::test]
async fn clip_is_found_by_search_and_sized() {
    let (base, log) = server(|request, base| match request.path.as_str() {
        path if path.starts_with("/media/") => (206, "ab".into()),
        path if path.contains("/next") => (200, json!([queued(request.body["videoId"].as_str().unwrap(), SONG, "3:20")]).to_string()),
        path if path.contains("/search") => {
            (200, json!([found_clip("long", "Песня", "Группа", CLIP, "5:00"), found_clip("good", "Песня", "Группа", CLIP, "3:20")]).to_string())
        }
        path if path.contains("/player") => {
            let video = |width: u32, height: u32, codec: &str, fps: u32| {
                json!({"mimeType": format!("video/mp4; codecs=\"{codec}\""), "width": width, "height": height, "fps": fps,
                    "contentLength": "4000000", "url": format!("{base}/media/{height}-{codec}-{fps}")})
            };
            let formats = json!([video(1920, 1080, "avc1.6", 25), video(1280, 720, "avc1.6", 60), video(854, 480, "av01.0", 25),
                video(854, 480, "avc1.6", 25), video(640, 360, "avc1.6", 25)]);
            (200, json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": request.body["videoId"]},
                "streamingData": {"adaptiveFormats": formats}}).to_string())
        }
        _ => (200, json!({"responseContext": {"visitorData": "v"}}).to_string()),
    })
    .await;
    let service = YtMusic::with_base(Arc::new(MemorySecrets::default()), None, &base).unwrap();
    let song = parse::clips(&found_clip("v1", "Песня", "Группа", CLIP, "3:20")).remove(0);
    let clip = service.clip(&song, 480).await.unwrap().unwrap();
    assert_eq!((clip.width, clip.height, clip.fps, clip.segments.len()), (854, 480, 25, 0));
    assert!(clip.url.ends_with("/media/480-avc1.6-25"), "нужен H.264: его умеют все");
    assert_eq!(service.clip(&song, 720).await.unwrap().unwrap().height, 480, "60 кадров в секунду не берём");
    assert_eq!(service.clip(&song, 144).await.unwrap().unwrap().height, 360, "мельче нет — берём самую мелкую");
    let asked: Vec<_> = log.lock().unwrap().iter().filter(|r| r.path.contains("/player")).map(|r| r.body["videoId"].clone()).collect();
    assert!(asked.iter().all(|v| v == "good"), "{asked:?}");
}
