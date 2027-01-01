//! Память страниц: повторно открытая страница показывается сразу, без запроса.
//! Устаревшую показываем тоже, но тем временем перечитываем.

mod saved;

use super::{LIKED_RAW, LIKED_YOUTUBE, is_liked_playlist, is_liked_youtube};
use kamerton_core::{CollectionPage, HomeFeed, Kind, MediaId, SearchResults, Shelf};
use saved::Saved;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);
/// Неполная страница: часть запросов не удалась, скоро спросим снова.
const PARTIAL: Duration = MINUTE;
const MAX_PAGES: usize = 24;
/// Сколько треков и карточек держим в ОЗУ: остальное быстро читается с диска.
const MAX_ITEMS: usize = 2_500;

/// Что за страница.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) enum What {
    Collection(MediaId),
    Related(MediaId),
    Search(String),
    /// Главная с выбранным фильтром.
    Home(Option<String>),
}

impl What {
    pub fn search(query: &str) -> Self {
        What::Search(query.trim().to_lowercase())
    }

    fn fresh_for(&self) -> Duration {
        match self {
            What::Collection(id) => match id.kind {
                Kind::Album => 24 * HOUR,
                Kind::Playlist => 2 * MINUTE,
                Kind::Artist | Kind::Track => HOUR,
            },
            What::Related(_) => HOUR,
            What::Search(_) => 30 * MINUTE,
            What::Home(_) => 15 * MINUTE,
        }
    }
}

/// Страница конкретного аккаунта: у другого и лайки, и подборки свои.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) struct Key {
    pub service: String,
    pub account: String,
    pub what: What,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Body {
    Collection(CollectionPage),
    Related(Vec<Shelf>),
    /// На диск не попадает.
    #[serde(skip)]
    Search(SearchResults),
    Home(HomeFeed),
}

fn shelf_items(shelves: &[Shelf]) -> usize {
    shelves.iter().map(|s| s.items.len() + s.tracks.len()).sum()
}

impl Body {
    fn items(&self) -> usize {
        match self {
            Body::Collection(p) => p.tracks.len() + shelf_items(&p.shelves),
            Body::Related(shelves) => shelf_items(shelves),
            Body::Search(found) => found.tracks.len() + found.collections.len(),
            Body::Home(feed) => shelf_items(&feed.shelves),
        }
    }
}

struct Stored {
    body: Arc<Body>,
    items: usize,
    at: SystemTime,
    partial: bool,
    used: u64,
}

/// Найденная страница.
pub(super) struct Hit<T> {
    pub page: T,
    pub at: SystemTime,
    /// Пора перечитать.
    pub stale: bool,
}

#[derive(Default)]
pub(super) struct Pages {
    map: HashMap<Key, Stored>,
    items: usize,
    clock: u64,
    disk: Option<Saved>,
}

impl Pages {
    /// Память, которая переживает перезапуск.
    pub fn saved_in(dir: PathBuf) -> Self {
        Self { disk: Some(Saved::new(dir)), ..Self::default() }
    }

    /// Дописать страницы на диск перед выходом.
    pub fn close(&self) {
        if let Some(disk) = &self.disk {
            disk.close();
        }
    }

    fn get<T>(&mut self, key: &Key, pick: impl FnOnce(&Body) -> Option<T>) -> Option<Hit<T>> {
        if !self.map.contains_key(key) {
            let (body, at, partial) = self.disk.as_ref()?.load(key)?;
            self.insert(key.clone(), Arc::new(body), at, partial);
        }
        self.clock += 1;
        let stored = self.map.get_mut(key)?;
        stored.used = self.clock;
        let limit = if stored.partial { PARTIAL } else { key.what.fresh_for() };
        // Часы перевели назад: возраст неизвестен, считаем страницу старой.
        let mut fresh = stored.at.elapsed().is_ok_and(|age| age < limit);
        // Старые кэшированные плейлисты YouTube Music без просмотров обновляем в фоне сразу.
        if fresh
            && key.service == "ytmusic"
            && matches!(&key.what, What::Collection(id) if id.kind == Kind::Playlist)
            && let Body::Collection(p) = &*stored.body
            && !p.tracks.is_empty()
            && p.tracks.iter().all(|t| t.plays.is_none())
        {
            fresh = false;
        }
        // Старые кэшированные страницы артистов с широким баннером (`w540-h225`) тоже обновляем сразу.
        if fresh
            && key.service == "ytmusic"
            && matches!(&key.what, What::Collection(id) if id.kind == Kind::Artist)
            && let Body::Collection(p) = &*stored.body
            && p.info.artwork.0.iter().any(|a| is_wide_google_banner(&a.url))
        {
            fresh = false;
        }
        Some(Hit { page: pick(&stored.body)?, at: stored.at, stale: !fresh })
    }

    pub fn collection(&mut self, key: &Key) -> Option<Hit<CollectionPage>> {
        self.get(key, |b| if let Body::Collection(p) = b { Some(p.clone()) } else { None })
    }

    pub fn related(&mut self, key: &Key) -> Option<Hit<Vec<Shelf>>> {
        self.get(key, |b| if let Body::Related(s) = b { Some(s.clone()) } else { None })
    }

    pub fn search(&mut self, key: &Key) -> Option<Hit<SearchResults>> {
        self.get(key, |b| if let Body::Search(f) = b { Some(f.clone()) } else { None })
    }

    pub fn home(&mut self, key: &Key) -> Option<Hit<HomeFeed>> {
        self.get(key, |b| if let Body::Home(f) = b { Some(f.clone()) } else { None })
    }

    pub fn put(&mut self, key: Key, body: Body, at: SystemTime, partial: bool) {
        self.keep(key, body, at, partial);
    }

    /// Плейлисты из уже загруженной памяти, в которых лежит этот трек.
    pub fn playlists_containing(&self, service: &str, account: &str, track: &MediaId) -> Vec<MediaId> {
        self.map
            .iter()
            .filter_map(|(key, stored)| {
                if key.service != service || key.account != account {
                    return None;
                }
                let What::Collection(id) = &key.what else { return None };
                if id.kind != Kind::Playlist || is_liked_playlist(id) {
                    return None;
                }
                let Body::Collection(page) = &*stored.body else { return None };
                page.tracks.iter().any(|t| t.id == *track).then(|| id.clone())
            })
            .collect()
    }

    /// Та же страница, догруженная дальше: возраст остаётся прежним. Если её успели забыть
    /// или заменить более новой, ничего не делаем.
    pub fn grow(&mut self, key: Key, body: Body, at: Option<SystemTime>) {
        if let Some(stored) = self.map.get(&key)
            && at.is_none_or(|at| at == stored.at)
        {
            let (at, partial) = (stored.at, stored.partial);
            self.keep(key, body, at, partial);
        }
    }

    fn keep(&mut self, key: Key, body: Body, at: SystemTime, partial: bool) {
        let body = Arc::new(body);
        if let Some(disk) = &self.disk {
            disk.store(&key, body.clone(), at, partial);
        }
        self.insert(key, body, at, partial);
    }

    fn insert(&mut self, key: Key, body: Arc<Body>, at: SystemTime, partial: bool) {
        self.remove(&key);
        self.clock += 1;
        let items = body.items();
        self.items += items;
        self.map.insert(key, Stored { body, items, at, partial, used: self.clock });
        // Последнюю страницу оставляем, даже если она одна больше предела.
        while self.map.len() > 1 && (self.map.len() > MAX_PAGES || self.items > MAX_ITEMS) {
            let Some(oldest) = self.map.iter().min_by_key(|(_, s)| s.used).map(|(k, _)| k.clone()) else { break };
            self.remove(&oldest);
        }
    }

    fn remove(&mut self, key: &Key) {
        if let Some(old) = self.map.remove(key) {
            self.items -= old.items;
        }
    }

    fn remove_where(&mut self, drop: impl Fn(&Key) -> bool) {
        let gone: Vec<Key> = self.map.keys().filter(|k| drop(k)).cloned().collect();
        gone.iter().for_each(|k| self.remove(k));
    }

    /// В плейлист добавили трек.
    pub fn forget_collection(&mut self, id: &MediaId) {
        self.remove_where(|k| matches!(&k.what, What::Collection(c) if c == id));
        if let Some(disk) = &self.disk {
            disk.forget_collection(id);
        }
    }

    /// Поставили или сняли лайк.
    pub fn forget_liked(&mut self, service: &str) {
        self.remove_where(|k| {
            k.service == service && matches!(&k.what, What::Collection(c) if is_liked_playlist(c) || is_liked_youtube(c))
        });
        if let Some(disk) = &self.disk {
            for raw in [LIKED_RAW, LIKED_YOUTUBE] {
                disk.forget_collection(&MediaId::new(service, Kind::Playlist, raw));
            }
        }
    }

    /// Вышли из аккаунта или вошли заново.
    pub fn forget_service(&mut self, service: &str) {
        self.remove_where(|k| k.service == service);
        if let Some(disk) = &self.disk {
            disk.forget_service(service);
        }
    }

    /// Состарить всё на `by`: в тестах вместо ожидания.
    #[cfg(test)]
    pub fn age(&mut self, by: Duration) {
        self.map.values_mut().for_each(|s| s.at -= by);
    }
}

/// Широкий баннер Google (`=w540-h225-...`), который раньше попадал в круглую аватарку артиста.
pub(super) fn is_wide_google_banner(url: &str) -> bool {
    let Some((_, options)) = url.rsplit_once("=w") else { return false };
    let Some((w, rest)) = options.split_once("-h") else { return false };
    let h = rest.split('-').next().unwrap_or("");
    matches!((w.parse::<u32>(), h.parse::<u32>()), (Ok(w), Ok(h)) if w != h)
}

/// Начало списка не изменилось и длина прежняя, значит, хвост перечитывать незачем.
pub(super) fn same_list(old: &CollectionPage, new: &CollectionPage) -> bool {
    old.next.is_none()
        && new.next.is_some()
        && old.info.track_count.is_some()
        && old.info.track_count == new.info.track_count
        && old.tracks.len() >= new.tracks.len()
        && old.tracks.iter().zip(&new.tracks).all(|(a, b)| {
            a.id == b.id
                && (a.plays.is_some() || b.plays.is_none())
                && (a.added_at.is_some() || b.added_at.is_none())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(service: &str, raw: &str) -> Key {
        Key { service: service.into(), account: "я".into(), what: What::Collection(MediaId::new(service, Kind::Album, raw)) }
    }

    fn body(tracks: usize) -> Body {
        let track = kamerton_core::Track {
            id: MediaId::new("a", Kind::Track, "t"),
            title: "т".into(),
            artists: Vec::new(),
            album: None,
            album_id: None,
            duration_ms: None,
            added_at: None,
            plays: None,
            artwork: Default::default(),
            url: None,
        };
        Body::Related(vec![Shelf::tracks("п", vec![track; tracks])])
    }

    #[test]
    fn least_used_page_goes_first() {
        let mut pages = Pages::default();
        for n in 0..MAX_PAGES {
            pages.put(key("a", &n.to_string()), body(1), SystemTime::now(), false);
        }
        assert!(pages.related(&key("a", "0")).is_some());
        pages.put(key("a", "новая"), body(1), SystemTime::now(), false);
        assert_eq!(pages.map.len(), MAX_PAGES);
        assert!(pages.related(&key("a", "0")).is_some(), "недавно открывали");
        assert!(pages.related(&key("a", "1")).is_none());
    }

    #[test]
    fn huge_pages_push_out_the_rest() {
        let mut pages = Pages::default();
        pages.put(key("a", "1"), body(10), SystemTime::now(), false);
        pages.put(key("a", "2"), body(MAX_ITEMS + 1), SystemTime::now(), false);
        assert!(pages.related(&key("a", "1")).is_none() && pages.related(&key("a", "2")).is_some());
        pages.put(key("a", "3"), body(10), SystemTime::now(), false);
        assert!(pages.related(&key("a", "2")).is_none());
        assert_eq!(pages.items, 10);
    }

    #[test]
    fn age_and_partial_answers() {
        let mut pages = Pages::default();
        pages.put(key("a", "целая"), body(1), SystemTime::now(), false);
        pages.put(key("a", "неполная"), body(1), SystemTime::now(), true);
        pages.age(5 * MINUTE);
        assert!(!pages.related(&key("a", "целая")).unwrap().stale);
        assert!(pages.related(&key("a", "неполная")).unwrap().stale);
        pages.age(24 * HOUR);
        assert!(pages.related(&key("a", "целая")).unwrap().stale);
    }

    #[test]
    fn logout_removes_only_that_service() {
        let mut pages = Pages::default();
        pages.put(key("a", "1"), body(1), SystemTime::now(), false);
        pages.put(key("b", "1"), body(1), SystemTime::now(), false);
        pages.forget_service("a");
        assert!(pages.related(&key("a", "1")).is_none() && pages.related(&key("b", "1")).is_some());
    }

    #[test]
    fn saved_pages_survive_restart_until_forgotten() {
        let temp = crate::disk::Temp::new("pages");
        let open = || Pages::saved_in(temp.0.clone());
        let at = SystemTime::now() - 2 * HOUR;
        let mut pages = open();
        pages.put(key("a", "1"), body(3), at, false);
        pages.put(key("a", "2"), body(1), at, true);
        pages.put(key("b", "1"), body(1), at, false);
        pages.grow(key("a", "1"), body(5), Some(at));
        let search = Key { what: What::search("тайное"), ..key("a", "1") };
        pages.put(search.clone(), Body::Search(SearchResults::default()), at, false);
        drop(pages);

        let mut pages = open();
        let hit = pages.related(&key("a", "1")).expect("страница пережила перезапуск");
        assert_eq!((hit.page[0].tracks.len(), hit.at, hit.stale), (5, at, false));
        assert!(pages.related(&key("a", "2")).unwrap().stale, "помним, что неполная");
        assert!(pages.search(&search).is_none(), "поиск на диск не пишем");
        let other = Key { account: "другой".into(), ..key("a", "1") };
        assert!(pages.related(&other).is_none(), "чужому аккаунту не показываем");

        // Только что положенное ещё не записано, но забыть надо и его.
        pages.put(key("a", "3"), body(1), at, false);
        pages.forget_service("a");
        assert!(pages.related(&key("a", "1")).is_none());
        drop(pages);
        let mut pages = open();
        assert!((1..=3).all(|n| pages.related(&key("a", &n.to_string())).is_none()));
        assert!(pages.related(&key("b", "1")).is_some());
        let What::Collection(id) = key("b", "1").what else { unreachable!() };
        pages.forget_collection(&id);
        drop(pages);
        assert_eq!(std::fs::read_dir(&temp.0).unwrap().count(), 0);
    }

    #[test]
    fn broken_file_is_ignored() {
        let temp = crate::disk::Temp::new("pages-broken");
        let mut pages = Pages::saved_in(temp.0.clone());
        pages.put(key("a", "1"), body(1), SystemTime::now(), false);
        drop(pages);
        for file in std::fs::read_dir(&temp.0).unwrap() {
            std::fs::write(file.unwrap().path(), "{").unwrap();
        }
        assert!(Pages::saved_in(temp.0.clone()).related(&key("a", "1")).is_none());
    }
}
