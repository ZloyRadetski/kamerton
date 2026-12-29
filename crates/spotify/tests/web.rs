//! Web API и вход в браузере против поддельного сервера.

mod common;

use common::{Mock, Reply, Request, TOKENS, ok, reply, secrets, temp_dir};
use kamerton_core::{
    AuthState, Error, Kind, LibraryPage, LibrarySection, LoginInput, LoginProgress, LoginStep, MediaId, MemorySecrets, SecretStore, Service,
};
use kamerton_spotify::Spotify;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

const CLIENT_ID: &str = "0123456789abcdef0123456789abcdef";

fn signed_in() -> Arc<MemorySecrets> {
    secrets(&[("spotify.client_id", CLIENT_ID), ("spotify.tokens", TOKENS)])
}

fn spotify(mock: &Mock, store: Arc<MemorySecrets>) -> Arc<Spotify> {
    Spotify::with_config(store, temp_dir("web"), mock.config())
}

fn id(kind: Kind, raw: &str) -> MediaId {
    MediaId::new("spotify", kind, raw)
}

fn track(raw: &str) -> Value {
    json!({"id": raw, "name": format!("Song {raw}"), "type": "track", "duration_ms": 1000,
        "artists": [{"id": "ar1", "name": "Artist"}],
        "album": {"id": "al1", "name": "Album", "images": [{"url": "https://i/1", "width": null}]},
        "external_urls": {"spotify": format!("https://open.spotify.com/track/{raw}")}})
}

fn next_step(progress: LoginProgress) -> LoginStep {
    match progress {
        LoginProgress::Next(step) => *step,
        other => panic!("ждали шаг, а не {other:?}"),
    }
}

fn web(r: &Request) -> Reply {
    match r.path() {
        "/api/token" => ok(json!({"access_token": "new", "refresh_token": "r1", "expires_in": 3600})),
        "/v1/me" => ok(json!({"id": "u1", "display_name": "Слушатель"})),
        _ => reply(404, "{}"),
    }
}

/// Открыть первые два шага и вернуть ссылку на вход.
async fn open_browser_step(service: &Spotify) -> reqwest::Url {
    let first = service.login_start().await.unwrap();
    assert_eq!((first.id, first.number, first.total), ("client_id", 1, 4));
    assert_eq!(first.code.as_deref(), Some("http://127.0.0.1:8888/callback"));
    let bad = service.login_submit("client_id", LoginInput::Value("short".into())).await;
    assert!(matches!(bad, Err(Error::InvalidInput(_))));
    let second = next_step(service.login_submit("client_id", LoginInput::Value(format!(" {CLIENT_ID} "))).await.unwrap());
    assert!(second.waits);
    reqwest::Url::parse(&second.link.unwrap().1).unwrap()
}

fn param(url: &reqwest::Url, name: &str) -> String {
    url.query_pairs().find(|(k, _)| k == name).unwrap().1.into_owned()
}

#[tokio::test]
async fn login_in_browser_with_pkce() {
    let mock = Mock::start(|r, _| web(r)).await;
    let store = secrets(&[]);
    let service = spotify(&mock, store.clone());
    let url = open_browser_step(&service).await;
    assert_eq!(param(&url, "code_challenge_method"), "S256");
    assert_eq!(param(&url, "client_id"), CLIENT_ID);
    let redirect = param(&url, "redirect_uri");
    assert!(redirect.starts_with("http://127.0.0.1:") && redirect.ends_with("/callback"));
    let early = service.login_submit("browser", LoginInput::Continue).await;
    assert!(matches!(early, Err(Error::InvalidInput(_))));

    // Чужой state отклоняется, приёмник ждёт дальше, код никуда не уходит.
    let http = reqwest::Client::new();
    let wrong = http.get(format!("{redirect}?code=evil&state=wrong")).send().await.unwrap();
    assert_eq!(wrong.status().as_u16(), 400);
    assert!(mock.requests().is_empty());
    assert_eq!(store.get("spotify.tokens").unwrap(), None);

    // Брошенный `Wait` ничего не ломает.
    let dropped = tokio::time::timeout(Duration::from_millis(50), service.login_submit("browser", LoginInput::Wait)).await;
    assert!(dropped.is_err());

    let state = param(&url, "state");
    let callback = http.get(format!("{redirect}?code=good&state={state}")).send();
    let (page, progress) = tokio::join!(callback, service.login_submit("browser", LoginInput::Wait));
    assert_eq!(page.unwrap().status().as_u16(), 200);
    assert_eq!(next_step(progress.unwrap()).id, "soloist");

    let requests = mock.requests();
    let token = requests.iter().find(|r| r.path() == "/api/token").unwrap();
    assert_eq!(token.form("grant_type").as_deref(), Some("authorization_code"));
    assert_eq!(token.form("code").as_deref(), Some("good"));
    assert_eq!(token.form("redirect_uri").as_deref(), Some(redirect.as_str()));
    let verifier = token.form("code_verifier").unwrap();
    let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
    let expected = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, digest);
    assert_eq!(param(&url, "code_challenge"), expected);

    assert_eq!(store.get("spotify.account").unwrap().as_deref(), Some("Слушатель"));
    // Приёмник закрыт вместе со входом.
    assert!(http.get(format!("{redirect}?code=x&state={state}")).send().await.is_err());
    // Пройденные шаги пропускаются.
    assert_eq!(service.login_start().await.unwrap().id, "soloist");
}

#[tokio::test]
async fn no_premium_is_reported() {
    let mock = Mock::start(|r, _| match r.path() {
        "/v1/me" => reply(403, json!({"error": {"status": 403, "message": "Active premium subscription required"}})),
        _ => web(r),
    })
    .await;
    let store = secrets(&[]);
    let service = spotify(&mock, store.clone());
    let url = open_browser_step(&service).await;
    let callback = format!("{}?code=good&state={}", param(&url, "redirect_uri"), param(&url, "state"));
    let (_, progress) = tokio::join!(reqwest::get(callback), service.login_submit("browser", LoginInput::Wait));
    assert_eq!(progress, Err(Error::PremiumRequired));
    assert_eq!(store.get("spotify.tokens").unwrap(), None);
    service.logout().await.unwrap();
}

#[tokio::test]
async fn expired_token_is_refreshed_once() {
    let mock = Mock::start(|r, _| match r.path() {
        // Новый refresh-токен не пришёл: должен остаться старый.
        "/api/token" => ok(json!({"access_token": "new", "expires_in": 3600})),
        "/v1/me/library/contains" if r.token() == "new" => ok(json!([true])),
        _ => reply(401, json!({"error": {"status": 401, "message": "The access token expired"}})),
    })
    .await;
    let store = signed_in();
    let service = spotify(&mock, store.clone());
    let t = id(Kind::Track, "t1");
    let (a, b, c) = tokio::join!(service.is_liked(&t), service.is_liked(&t), service.is_liked(&t));
    assert_eq!((a, b, c), (Ok(true), Ok(true), Ok(true)));
    let refreshes: Vec<_> = mock.requests().into_iter().filter(|r| r.path() == "/api/token").collect();
    assert_eq!(refreshes.len(), 1);
    assert_eq!(refreshes[0].form("refresh_token").as_deref(), Some("r1"));
    assert_eq!(refreshes[0].form("client_id").as_deref(), Some(CLIENT_ID));
    let saved: Value = serde_json::from_str(&store.get("spotify.tokens").unwrap().unwrap()).unwrap();
    assert_eq!((saved["access"].as_str(), saved["refresh"].as_str()), (Some("new"), Some("r1")));
}

#[tokio::test]
async fn revoked_login_asks_to_sign_in_again() {
    let mock = Mock::start(|r, _| match r.path() {
        "/api/token" => reply(400, json!({"error": "invalid_grant"})),
        _ => reply(401, "{}"),
    })
    .await;
    let store = signed_in();
    let service = spotify(&mock, store.clone());
    assert_eq!(service.search("x").await, Err(Error::AuthRequired));
    assert_eq!(store.get("spotify.tokens").unwrap(), None);
    assert_eq!(service.auth(), AuthState::SignedOut);
    // Client ID известен, поэтому сразу браузер.
    assert_eq!(service.login_start().await.unwrap().id, "browser");
    // Не получилось — даём ввести Client ID заново.
    assert_eq!(service.login_start().await.unwrap().id, "client_id");
    service.logout().await.unwrap();
}

#[tokio::test]
async fn rate_limit_is_respected() {
    let calls = Arc::new(AtomicU32::new(0));
    let counter = calls.clone();
    let mock = Mock::start(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        let mut r = reply(429, "{}");
        r.headers.push(("Retry-After", "7".into()));
        r
    })
    .await;
    let service = spotify(&mock, signed_in());
    assert_eq!(service.search("a").await, Err(Error::RateLimited { retry_after_secs: Some(7) }));
    let again = service.search("b").await;
    assert!(matches!(again, Err(Error::RateLimited { retry_after_secs: Some(1..=7) })));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn long_rate_limit_survives_restart() {
    let calls = Arc::new(AtomicU32::new(0));
    let counter = calls.clone();
    let mock = Mock::start(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        let mut r = reply(429, "{}");
        r.headers.push(("Retry-After", "42589".into()));
        r
    })
    .await;
    let store = signed_in();
    assert!(spotify(&mock, store.clone()).search("a").await.is_err());
    // Новый запуск с тем же хранилищем не должен стучаться раньше срока.
    let again = spotify(&mock, store.clone()).search("a").await;
    assert!(matches!(again, Err(Error::RateLimited { retry_after_secs: Some(42500..=42589) })), "{again:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // Срок вышел: запросы снова идут.
    store.set("spotify.blocked_until", "1").unwrap();
    let _ = spotify(&mock, store).search("a").await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn repeated_answers_do_not_spend_the_limit() {
    let calls = Arc::new(AtomicU32::new(0));
    let counter = calls.clone();
    let mock = Mock::start(move |r, _| match r.path() {
        "/v1/search" => {
            counter.fetch_add(1, Ordering::SeqCst);
            ok(json!({"tracks": {"items": [track("t1")]}}))
        }
        _ => reply(404, "{}"),
    })
    .await;
    let service = spotify(&mock, signed_in());
    let first = service.search("a").await.unwrap();
    assert_eq!(service.search("a").await.unwrap(), first);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    service.search("b").await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn library_and_playlist_pages() {
    let mock = Mock::start(|r, base| match (r.path(), r.param("offset").as_deref()) {
        ("/v1/me/tracks", None) => ok(json!({"items": [{"added_at": "2026-03-12T10:20:30Z", "track": track("t1")}, {"track": null}],
            "next": format!("{base}/v1/me/tracks?offset=50&limit=50")})),
        ("/v1/me/tracks", Some("50")) => ok(json!({"items": [{"track": track("t2")}], "next": null})),
        ("/v1/me/following", _) => ok(json!({"artists": {"items": [{"id": "ar1", "name": "Artist"}], "next": null}})),
        ("/v1/playlists/p1", _) => ok(json!({"id": "p1", "name": "Mix", "owner": {"display_name": "я"},
        "items": {"total": 5, "next": format!("{base}/v1/playlists/p1/items?offset=100"), "items": [
            {"item": track("t1")},
            {"item": null},
            {"item": {"id": null, "name": "local", "is_local": true, "type": "track"}},
            {"item": {"id": "e1", "name": "podcast", "type": "episode"}},
        ]}})),
        ("/v1/playlists/p1/items", Some("100")) => ok(json!({"items": [{"track": track("t9")}], "next": null})),
        // Чужой плейлист: только карточка.
        ("/v1/playlists/p2", _) => ok(json!({"id": "p2", "name": "Editorial"})),
        _ => reply(404, json!({"error": {"status": 404, "message": "Not found"}})),
    })
    .await;
    let service = spotify(&mock, signed_in());

    let LibraryPage::Tracks(first) = service.library(LibrarySection::Tracks, None).await.unwrap() else { panic!() };
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].added_at, Some(1_773_310_830));
    assert_eq!(first.items[0].url.as_deref(), Some("https://open.spotify.com/track/t1"));
    assert_eq!(first.items[0].artwork.0[0].width, 640);
    let LibraryPage::Tracks(second) = service.library(LibrarySection::Tracks, first.next.as_deref()).await.unwrap() else { panic!() };
    assert_eq!((second.items[0].id.raw.as_str(), second.next), ("t2", None));

    let LibraryPage::Collections(artists) = service.library(LibrarySection::Artists, None).await.unwrap() else { panic!() };
    assert_eq!(artists.items[0].url.as_deref(), Some("https://open.spotify.com/artist/ar1"));

    let playlist = id(Kind::Playlist, "p1");
    let page = service.open(&playlist).await.unwrap();
    assert_eq!((page.info.track_count, page.tracks.len()), (Some(5), 1));
    let more = service.open_more(&playlist, &page.next.unwrap()).await.unwrap();
    assert_eq!(more.items[0].id.raw, "t9");

    let hidden = service.open(&id(Kind::Playlist, "p2")).await.unwrap();
    assert!(hidden.tracks.is_empty() && hidden.info.url.is_some());

    // На чужой адрес токен не уходит.
    let before = mock.requests().len();
    let foreign = service.library(LibrarySection::Tracks, Some("https://example.com/v1/me/tracks")).await;
    assert!(matches!(foreign, Err(Error::ServiceChanged(_))));
    assert!(matches!(service.open(&id(Kind::Album, "../me")).await, Err(Error::Unavailable(_))));
    assert_eq!(mock.requests().len(), before);
}

#[tokio::test]
async fn search_likes_and_playlist_changes() {
    let mock = Mock::start(|r, _| match (r.method.as_str(), r.path()) {
        ("GET", "/v1/search") => ok(json!({"tracks": {"items": [track("t1")]}, "albums": {"items": []},
            "artists": {"items": [{"id": "ar1", "name": "Artist"}]},
            "playlists": {"items": [null, {"id": "p1", "name": "Mix", "tracks": {"total": 3}}]}})),
        ("GET", "/v1/me/library/contains") => ok(json!([true, false])),
        ("PUT" | "DELETE", "/v1/me/library") => ok(""),
        ("GET", "/v1/playlists/p1") => ok(json!({"id": "p1", "name": "Mix"})),
        ("GET", "/v1/playlists/p1/items") if r.param("offset").is_some() => ok(json!({"items": [{"item": track("t3")}], "total": 2})),
        ("GET", "/v1/playlists/p1/items") => ok(json!({"items": [{"item": track("t2")}], "total": 2})),
        ("POST" | "DELETE", "/v1/playlists/p1/items") => reply(201, json!({"snapshot_id": "s"})),
        _ => reply(404, "{}"),
    })
    .await;
    let service = spotify(&mock, signed_in());
    let found = service.search("song").await.unwrap();
    assert_eq!((found.tracks.len(), found.collections.len()), (1, 2));
    assert_eq!(found.collections[1].track_count, Some(3));

    let t = id(Kind::Track, "t1");
    let t2 = id(Kind::Track, "t2");
    assert_eq!(service.are_liked(&[t.clone(), t2]).await.unwrap(), vec![true, false]);
    service.set_liked(&t, true).await.unwrap();
    service.set_liked(&t, false).await.unwrap();
    let playlist = id(Kind::Playlist, "p1");
    assert!(service.open(&playlist).await.unwrap().editable);
    assert!(service.add_to_playlist(&playlist, &t).await.unwrap());
    // Трек со второй страницы уже там: второй раз не добавляем.
    assert!(!service.add_to_playlist(&playlist, &id(Kind::Track, "t3")).await.unwrap());
    service.remove_from_playlist(&playlist, &t).await.unwrap();
    let requests = mock.requests();
    assert_eq!(requests[1].param("uris").as_deref(), Some("spotify:track:t1,spotify:track:t2"));
    assert_eq!(requests[2].method, "PUT");
    assert_eq!(requests[2].param("uris").as_deref(), Some("spotify:track:t1"));
    assert_eq!(requests[2].headers.get("content-length").map(String::as_str), Some("0"));
    assert_eq!(requests[3].method, "DELETE");
    let changes: Vec<_> = requests.iter().filter(|r| r.path() == "/v1/playlists/p1/items" && r.method != "GET").collect();
    assert_eq!(changes.iter().map(|r| r.method.as_str()).collect::<Vec<_>>(), ["POST", "DELETE"]);
    let body = |n: usize| serde_json::from_str::<Value>(&changes[n].body).unwrap();
    assert_eq!(body(0), json!({"uris": ["spotify:track:t1"]}));
    assert_eq!(body(1), json!({"items": [{"uri": "spotify:track:t1"}]}));
}

#[tokio::test]
async fn logout_removes_only_our_data() {
    let mock = Mock::start(|r, _| web(r)).await;
    let store = signed_in();
    store.set("spotify.soloist_key", "key").unwrap();
    store.set("ytmusic.cookie", "not ours").unwrap();
    let dir = temp_dir("logout");
    for sub in ["data", "cache"] {
        std::fs::create_dir(dir.join(sub)).unwrap();
        std::fs::write(dir.join(sub).join("file"), "x").unwrap();
    }
    std::fs::write(dir.join("keep"), "x").unwrap();
    let service = Spotify::with_config(store.clone(), &dir, mock.config());
    service.logout().await.unwrap();
    assert!(!dir.join("data").exists() && !dir.join("cache").exists() && dir.join("keep").exists());
    for key in ["spotify.client_id", "spotify.tokens", "spotify.soloist_key"] {
        assert_eq!(store.get(key).unwrap(), None);
    }
    assert!(store.get("ytmusic.cookie").unwrap().is_some());
    assert_eq!(service.restore().await, Ok(AuthState::SignedOut));
}

/// Spotify ведёт на отключённый адрес `/tracks`, а в конце забывает ссылку. Список всё равно полный.
#[tokio::test]
async fn long_playlist_is_read_to_the_end() {
    fn part(from: usize, to: usize) -> Vec<serde_json::Value> {
        (from..to).map(|i| json!({"item": track(&format!("t{i}"))})).collect()
    }
    let mock = Mock::start(|r, base| match (r.path(), r.param("offset").as_deref()) {
        ("/v1/playlists/p1", _) => ok(json!({"id": "p1", "name": "Mix",
            "items": {"total": 230, "next": format!("{base}/v1/playlists/p1/tracks?offset=100&limit=100"), "items": part(0, 100)}})),
        ("/v1/playlists/p1/items", Some(offset)) => {
            let from: usize = offset.parse().unwrap();
            ok(json!({"total": 230, "next": null, "items": part(from, (from + 50).min(230))}))
        }
        _ => reply(404, json!({"error": {"status": 404, "message": "Not found"}})),
    })
    .await;
    let service = spotify(&mock, signed_in());
    let playlist = id(Kind::Playlist, "p1");
    let page = service.open(&playlist).await.unwrap();
    let (mut tracks, mut next) = (page.tracks, page.next);
    while let Some(from) = next {
        let more = service.open_more(&playlist, &from).await.unwrap();
        tracks.extend(more.items);
        next = more.next;
    }
    let ids: Vec<_> = tracks.iter().map(|t| t.id.raw.clone()).collect();
    assert_eq!(ids, (0..230).map(|i| format!("t{i}")).collect::<Vec<_>>());
}

#[tokio::test]
async fn home_feed_builds_mix_new_releases_and_related() {
    let artist_albums_calls = Arc::new(AtomicU32::new(0));
    let calls_ref = artist_albums_calls.clone();
    let mock = Mock::start(move |r, _| match r.path() {
        "/v1/me/player/recently-played" => ok(json!({"items": [
            {"track": {
                "id": "r1", "name": "Recent 1", "type": "track", "duration_ms": 180000,
                "artists": [{"id": "ar1", "name": "Main"}, {"id": "ar2", "name": "Guest"}],
                "album": {"id": "al0", "name": "Recent Album", "release_date": "2024-01-01", "artists": [{"id": "ar1", "name": "Main"}]}
            }}
        ]})),
        "/v1/me/top/tracks" => ok(json!({"items": [track("top1"), track("top2")]})),
        "/v1/me/top/artists" => ok(json!({"items": [{"id": "ar1", "name": "Main"}]})),
        "/v1/me/playlists" => ok(json!({"items": [{"id": "p1", "name": "My Mix", "owner": {"display_name": "me"}}]})),
        "/v1/me/following" => ok(json!({"artists": {"items": [{"id": "ar1", "name": "Main"}]}})),
        "/v1/artists/ar1/albums" => {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            ok(json!({"items": [
                {"id": "alOld", "name": "Old Album", "release_date": "2022-05-01", "artists": [{"id": "ar1", "name": "Main"}]},
                {"id": "alNew", "name": "Fresh Drop", "release_date": "2026-12-20", "artists": [{"id": "ar1", "name": "Main"}]}
            ]}))
        }
        "/v1/tracks/t1" => ok(json!({
            "id": "t1", "name": "Seed", "type": "track", "duration_ms": 180000,
            "artists": [{"id": "ar1", "name": "Main"}, {"id": "ar2", "name": "Guest"}]
        })),
        "/v1/artists/ar2" => ok(json!({"id": "ar2", "name": "Guest"})),
        "/v1/search" => ok(json!({
            "tracks": {"items": [
                {"id": "d1", "name": "Discovery", "type": "track", "duration_ms": 190000,
                 "artists": [{"id": "ar2", "name": "Guest"}], "album": {"id": "al2", "name": "Guest Album"}}
            ]},
            "playlists": {"items": [{"id": "p9", "name": "Main Radio", "owner": {"display_name": "Curator"}}]}
        })),
        _ => reply(404, "{}"),
    })
    .await;

    let service = spotify(&mock, signed_in());
    let feed = service.home_feed(None, None).await.unwrap();
    assert_eq!(feed.chips.len(), 3);
    let mix = feed.shelves.iter().find(|s| s.title == "@shelf-mix").expect("должен быть микс");
    assert!(mix.tracks.iter().any(|t| t.id.raw == "top1"));
    // Верх главной обходится пятью запросами, остальное — когда долистали.
    assert_eq!(mock.requests().len(), 5, "{:?}", mock.requests());
    let tail = service.home_feed(None, feed.next.as_deref()).await.unwrap();
    assert_eq!(tail.next, None);
    let finds = tail.shelves.iter().find(|s| s.title == "@shelf-discovery").expect("должны быть находки");
    assert!(finds.tracks.iter().any(|t| t.id.raw == "d1"), "находки по соавтору");
    let releases = tail.shelves.iter().find(|s| s.title == "@shelf-new-releases").expect("должны быть новинки");
    assert_eq!(releases.items[0].id.raw, "alNew", "новинки отсортированы от свежих к старым");

    // Повторный вызов берёт новинки из кэша и не тратит лимит на /artists/{id}/albums.
    let other = service.home_feed(Some("period:medium"), None).await.unwrap();
    let _ = service.home_feed(Some("period:medium"), other.next.as_deref()).await.unwrap();
    assert_eq!(artist_albums_calls.load(Ordering::SeqCst), 1);

    // «Похожее» собирает треки, соавторов, альбомы и плейлисты.
    let related = service.related(&id(Kind::Track, "t1")).await.unwrap();
    assert!(related.iter().any(|s| s.title == "@shelf-similar-tracks" && s.tracks.iter().any(|t| t.id.raw == "d1")));
    assert!(!related.iter().any(|s| s.title == "@shelf-collaborators"), "эта полка ждёт, пока до неё долистают");
    let similar: Vec<_> = related.iter().flat_map(|s| s.tracks.clone()).collect();
    let late = service.late(Some(&id(Kind::Artist, "ar1")), &similar).expect("есть с кем");
    let late = service.late_shelves(&late).await.unwrap();
    assert!(late[0].title == "@shelf-collaborators" && late[0].items[0].id.raw == "ar2");
    assert!(related.iter().any(|s| s.title == "@shelf-albums-singles"));
    assert!(related.iter().any(|s| s.title == "@shelf-related-playlists" && s.items[0].id.raw == "p9"));
}

#[tokio::test]
async fn same_requests_go_once_and_a_failed_one_does_not_hide_the_rest() {
    let mock = Mock::start(|r, _| match r.path() {
        "/v1/albums/al1" => ok(json!({"id": "al1", "name": "Album", "artists": [], "tracks": {"items": [track("t1")]}})),
        "/v1/artists/ar1" => reply(404, "{}"),
        "/v1/artists/ar2" => ok(json!({"id": "ar2", "name": "Second"})),
        "/v1/artists/ar3" => reply(503, "{}"),
        "/v1/artists/ar4" => ok(json!({"id": "ar4", "name": "Fourth"})),
        _ => reply(404, "{}"),
    })
    .await;
    let service = spotify(&mock, signed_in());
    let album = id(Kind::Album, "al1");
    let (a, b, c) = tokio::join!(service.open(&album), service.open(&album), service.open(&album));
    assert!(a.is_ok() && a == b && b == c);
    assert_eq!(mock.requests().len(), 1);

    // Раньше первая же неудача отбрасывала остальных исполнителей.
    let before = service.failures();
    let shelves = service.late_shelves("ar1,ar2,ar3,ar4").await.unwrap();
    let names: Vec<_> = shelves[0].items.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(names, ["Second", "Fourth"]);
    assert_eq!(service.failures(), before + 1, "считаем сбой 503, но не «нет такого»");
}

#[tokio::test]
async fn limit_stops_requests_waiting_in_line() {
    let mock = Mock::start(|_, _| {
        let mut r = reply(429, "{}");
        r.headers.push(("Retry-After", "7".into()));
        r
    })
    .await;
    let service = spotify(&mock, signed_in());
    let _ = service.late_shelves("a1,a2,a3,a4,a5,a6").await;
    assert!(mock.requests().len() <= 4, "{}", mock.requests().len());
    assert_eq!(service.failures(), 6);
}
