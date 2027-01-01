//! Сборка модели интерфейса из состояния контроллера.

use super::{
    Auth, Controller, LibraryState, Load, MenuTarget, SIDE_FROM, TABS, WIDE_FROM,
    downloads::{TAB, TOP_SHELF, load_of},
    is_liked_playlist,
    model::*,
};
use crate::{
    i18n::Locale,
    text,
    ui::{ErrorFix, ErrorKind, LoadState, LyricsState, PageStatus, RowKind, Screen},
};
use kamerton_core::{
    arrange::{fold, matches_collection},
    blocklist::filter_shelves,
    downloads::{Item, State},
    Artwork, Collection, Error, HomeChip, Kind, Repeat, Shelf, Track,
};

/// Сколько карточек «Послушай ещё».
const MORE_TO_HEAR: usize = 8;
/// Сколько самых прослушиваемых видно до «Показать все».
const TOP_ROWS: usize = 5;
/// Сколько популярных треков видно в профиле артиста до «Показать все».
pub(super) const ARTIST_TOP_TRACKS: usize = 10;
/// Номер полки всех популярных треков артиста для «Показать все».
pub(super) const ARTIST_TOP_SHELF: i32 = 2_000_000;
/// Базовый номер полок профиля артиста (альбомы, синглы и т.п.) для «Показать все».
pub(super) const ARTIST_SHELF_BASE: i32 = 2_000_001;

/// Номер шапки у страницы без карточки. Не -1: так плеер говорит «источник неизвестен».
pub(super) const LOOSE_PAGE: i32 = -2;

impl Controller {
    pub fn model(&mut self) -> Model {
        let (width, _) = self.size;
        let wide = width >= WIDE_FROM;
        let has_track = self.player.current.is_some();
        let side_player = wide && width >= SIDE_FROM && has_track;
        let main = width - if wide { 212.0 + 32.0 } else { 32.0 } - if side_player { 396.0 } else { 0.0 };
        let columns = (((main + 12.0) / 172.0) as i32).clamp(2, 6);

        let screen = self.screen();
        let section = self
            .stack
            .iter()
            .rev()
            .map(|e| e.screen)
            .find(|s| TABS.contains(s))
            .unwrap_or(Screen::Home);
        // На страницах коллекций, полок, очереди и устройств ни один верхний раздел не подсвечен.
        let section = if matches!(screen, Screen::Collection | Screen::Queue | Screen::Devices) { screen } else { section };
        let opened_card = if screen == Screen::Collection {
            self.top().collection.as_ref().map(|c| self.cards.find(Some(&c.card.id))).unwrap_or(-1)
        } else {
            -1
        };

        let caps = self.capabilities();
        let service_name =
            self.active.as_deref().and_then(|id| self.session.service(id)).map(|s| s.info().name.to_owned()).unwrap_or_default();
        let (page, stats) = if screen == Screen::Stats {
            let (page, stats) = self.stats_page();
            (page, Some(stats))
        } else {
            (self.page(screen, wide, columns as usize), None)
        };
        let sort_menu = self.sort_menu_model(&page);
        let track_columns = self.track_columns_model();
        let has_results = screen == Screen::Search
            && !self.search.query.trim().is_empty()
            && matches!(&self.search.found.load, Load::Ready(r) if !r.tracks.is_empty() || !r.collections.is_empty());

        Model {
            screen,
            section,
            film: self.film_model(),
            opened_card,
            wide,
            side_player,
            columns,
            player_open: self.player_open && has_track,
            lyrics_expanded: self.lyrics_expanded && !wide,
            has_library: self.service().is_none() || caps.library,
            can_go_back: self.stack.len() > 1,
            service_name,
            context: self.context_title(),
            page,
            home_chips: if screen == Screen::Home { self.home_chips_model() } else { Vec::new() },
            scroll: (self.scroll_request, self.top().scroll),
            turn: self.turn,
            swap: self.swap,
            query: (self.search.set_query, self.search.query.clone()),
            search_filter: self.search.filter,
            has_results,
            search_focus: self.search_focus,
            find_focus: self.find_focus,
            library_tab: self.library_tab as i32,
            sidebar_pins: self.sidebar_pins_model(),
            sidebar: self.sidebar_model(),
            // После страницы и меню: их карточки уже получили номера.
            player: self.player_model(),
            settings: self.settings_model(screen == Screen::Settings),
            devices_playing: match self.current_track() {
                Some(t) if self.player.playing => self.catalog.fmt("devices-state-playing", &[("title", &t.title)]),
                Some(t) => self.catalog.fmt("devices-state-paused", &[("title", &t.title)]),
                None => self.catalog.get("devices-state-idle"),
            },
            login: self.login_model(),
            menu: self.menu_model(),
            sort_menu,
            track_columns,
            close_prompt: self.close_prompt,
            toast: self.toast_model(),
            update: self.update_model(),
            downloads: self.downloads_model(),
            stats,
            locale: Some(self.catalog.locale()),
            next_cover: self.player.upcoming.first().map_or(0, |i| self.cover(&i.track.artwork)),
        }
    }

    /// Входы ещё поднимаются или сервис меняется.
    fn busy(&self) -> bool {
        self.player.switching.is_some()
            || self.auth.values().any(|a| matches!(a, Auth::Pending))
            || self.asked.as_ref().is_some_and(|id| self.player.service.as_ref() != Some(id))
    }

    fn screen(&self) -> Screen {
        if self.login.is_some() {
            return Screen::Login;
        }
        let top = self.top().screen;
        if self.active.is_none() && !self.busy() && self.failed_switch.is_none() && (self.signed_in().is_empty() || !matches!(top, Screen::Settings | Screen::Effects))
        {
            return Screen::Start;
        }
        top
    }

    fn context_title(&self) -> String {
        match (&self.context, self.current_track()) {
            (Some((title, ids)), Some(track)) if ids.contains(&track.id) && !title.is_empty() => title.clone(),
            _ => self.catalog.get("player-now-playing"),
        }
    }

    pub(super) fn cover(&self, art: &Artwork) -> i32 {
        self.covers.lock().unwrap_or_else(|e| e.into_inner()).id(art)
    }

    fn track_with(&self, track: &Track, index: usize, now: i64, page_id: Option<&kamerton_core::MediaId>, covers: &mut crate::covers::Registry) -> TrackSpec {
        let on_same_album = track.album_id.as_ref().is_some_and(|id| page_id == Some(id));
        let (load, percent) = load_of(&self.loads.shown, &track.id);
        TrackSpec {
            id: track.id.to_string(),
            index: index as i32,
            title: track.title.clone(),
            artist: track.artist_line(),
            artists: artist_links(track),
            // На странице самого альбома название просто играет, а колонка альбома не нужна.
            album: track.album_id.is_some() && !on_same_album,
            album_name: if on_same_album { String::new() } else { track.album.clone().unwrap_or_default() },
            added: track.added_at.map(|ts| text::added_date(&self.catalog, ts, now)).unwrap_or_default(),
            plays: track.plays.clone().unwrap_or_default(),
            my_plays: self.listens.count(&track.id) as i32,
            length: track.duration_ms.map(text::clock).unwrap_or_default(),
            cover: covers.id(&track.artwork),
            liked: self.likes.get(&track.id).is_some_and(|l| l.shown),
            blocked: self.prefs.blocklist.is_track_blocked(track),
            recommended: false,
            load,
            percent,
        }
    }

    fn card(&mut self, c: &Collection) -> CardSpec {
        let info = info_of(&self.catalog, c);
        CardSpec {
            key: self.cards.key(c),
            title: c.title.clone(),
            info,
            cover: if is_liked_playlist(&c.id) { -1 } else { self.cover(&c.artwork) },
            round: c.id.kind == Kind::Artist,
            pinned: self.is_pinned(&c.id),
            added: false,
        }
    }

    fn card_rows(&mut self, rows: &mut Vec<RowSpec>, items: &[Collection], columns: usize, boxed: bool) {
        for chunk in items.chunks(columns.max(1)) {
            let cards = chunk.iter().map(|c| self.card(c)).collect();
            rows.push(RowSpec { boxed, cards, ..RowSpec::new(RowKind::Cards) });
        }
    }

    /// Подготовить данные треков и запомнить их в `self.visible` для запуска и меню.
    fn track_specs(&mut self, tracks: &[Track]) -> Vec<TrackSpec> {
        if tracks.is_empty() {
            return Vec::new();
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let page_id = self.page_id();
        let mut covers = self.covers.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(tracks.len());
        self.visible.reserve(tracks.len());
        for track in tracks {
            let spec = self.track_with(track, self.visible.len(), now, page_id.as_ref(), &mut covers);
            self.visible.push(track.clone());
            out.push(spec);
        }
        out
    }

    /// Строки треков. Заодно запоминаем их, чтобы играть по номеру.
    fn track_rows(&mut self, rows: &mut Vec<RowSpec>, tracks: &[Track]) {
        if tracks.is_empty() {
            return;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let page_id = self.page_id();
        let focus_id = self.top().collection.as_ref().and_then(|c| c.focus.clone());
        let mut covers = self.covers.lock().unwrap_or_else(|e| e.into_inner());
        rows.reserve(tracks.len());
        self.visible.reserve(tracks.len());
        for track in tracks {
            let spec = self.track_with(track, self.visible.len(), now, page_id.as_ref(), &mut covers);
            let focus = focus_id.as_ref() == Some(&track.id);
            self.visible.push(track.clone());
            rows.push(RowSpec { track: spec, flag: focus, ..RowSpec::new(RowKind::Track) });
        }
    }

    fn artist_hit(&mut self, c: &Collection) -> RowSpec {
        let card = self.card(c);
        RowSpec {
            title: card.title, info: self.catalog.get("list-artist"), cover: card.cover, index: card.key, ..RowSpec::new(RowKind::ArtistHit)
        }
    }

    fn page(&mut self, screen: Screen, wide: bool, columns: usize) -> PageModel {
        let listed = matches!(screen, Screen::Home | Screen::Search | Screen::Library | Screen::Collection | Screen::Queue);
        if !listed {
            return PageModel::default();
        }
        self.visible.clear();
        if screen == Screen::Queue {
            return self.queue_page();
        }
        // Скачанное играет и без сети, поэтому страница не ждёт ни входа, ни ответа сервиса.
        if screen == Screen::Library && self.library_tab == TAB {
            return self.downloads_page(columns);
        }
        if let Some(Auth::Failed(error)) = self.active.as_deref().and_then(|id| self.auth.get(id)) {
            return failed(error);
        }
        if self.active.is_none()
            && let Some((_, error)) = &self.failed_switch
        {
            return failed(error);
        }
        if self.service().is_none() || self.player.switching.is_some() {
            return loading();
        }
        match screen {
            Screen::Home => self.home_page(wide, columns),
            Screen::Search => self.search_page(columns),
            Screen::Library => self.library_page(wide, columns),
            _ => self.collection_page(wide, columns),
        }
    }

    pub(super) fn shelf_title(&self, title: &str) -> String {
        title.strip_prefix('@').map_or_else(|| title.to_owned(), |key| self.catalog.get(key))
    }

    fn chip_title(&self, chip: &HomeChip) -> String {
        if !chip.title.is_empty() {
            return chip.title.clone();
        }
        match chip.token.as_str() {
            "explore" => self.catalog.get("home-explore"),
            "period:short" => self.catalog.get("home-period-short"),
            "period:medium" => self.catalog.get("home-period-medium"),
            "period:long" => self.catalog.get("home-period-long"),
            other => other.to_owned(),
        }
    }

    fn home_chips_model(&self) -> Vec<ChipSpec> {
        self.home_chips
            .iter()
            .map(|c| ChipSpec {
                title: self.chip_title(c),
                token: c.token.clone(),
                active: self.home_chip.as_deref() == Some(c.token.as_str()),
            })
            .collect()
    }

    fn home_page(&mut self, wide: bool, _columns: usize) -> PageModel {
        let (shelves, has_more) = match &self.home.load {
            Load::Ready(state) => (filter_shelves(state.shelves.clone(), &self.prefs.blocklist), state.next.is_some()),
            Load::Failed(error) => return failed(error),
            _ => return loading(),
        };
        let mut rows = Vec::new();
        // Широкая плашка всегда строго наверху — выше неё не должно быть ни одной полки.
        let hero_pos = shelves.iter().enumerate().find_map(|(si, s)| (!s.items.is_empty()).then_some(si));
        if let Some(si) = hero_pos {
            let hero = &shelves[si].items[0];
            let count = hero.track_count.map(|n| text::tracks(&self.catalog, n as u64));
            let subtitle = (!hero.subtitle.is_empty()).then(|| hero.subtitle.clone());
            let info = if wide { subtitle.or(count) } else { count.or(subtitle) };
            let card = self.card(hero);
            rows.push(RowSpec {
                title: card.title,
                info: info.unwrap_or_default(),
                cover: card.cover,
                index: card.key,
                ..RowSpec::new(RowKind::Hero)
            });
        }
        let card_limit = if wide { 4 } else { 2 };
        for (si, shelf) in shelves.iter().enumerate() {
            let items = if hero_pos == Some(si) { &shelf.items[1..] } else { &shelf.items[..] };
            if shelf.tracks.is_empty() && items.is_empty() {
                continue;
            }
            let show_all = shelf.tracks.len() > 4 || items.len() > card_limit;
            let action = if show_all { self.catalog.get("action-show-all") } else { String::new() };
            rows.push(RowSpec {
                title: self.shelf_title(&shelf.title),
                info: action,
                index: if show_all { si as i32 } else { -1 },
                ..RowSpec::new(RowKind::Section)
            });
            if !shelf.tracks.is_empty() {
                let tracks = self.track_specs(&shelf.tracks);
                rows.push(RowSpec { tracks, ..RowSpec::new(RowKind::TrackCarousel) });
            }
            if !items.is_empty() {
                let cards = items.iter().map(|c| self.card(c)).collect();
                rows.push(RowSpec { cards, ..RowSpec::new(RowKind::CardCarousel) });
            }
        }
        if has_more {
            rows.push(RowSpec::new(RowKind::More));
        }
        if rows.is_empty() {
            rows.push(RowSpec::message(&self.catalog.get("library-empty-title"), &self.catalog.get("home-empty-hint")));
        }
        ready(rows)
    }

    fn search_page(&mut self, columns: usize) -> PageModel {
        let mut rows = Vec::new();
        if self.search.query.trim().is_empty() {
            let recents = self.active.as_ref().and_then(|s| self.prefs.recents.get(s)).cloned().unwrap_or_default();
            if !recents.is_empty() {
                rows.push(RowSpec::small_section(&self.catalog.get("search-recent"), &self.catalog.get("search-recent-clear")));
                rows.extend(recents.into_iter().map(|q| RowSpec { title: q, ..RowSpec::new(RowKind::Recent) }));
            }
            if let Load::Ready(state) = &self.home.load {
                let items: Vec<Collection> = state.shelves.iter().flat_map(|s| &s.items).skip(1).take(MORE_TO_HEAR).cloned().collect();
                if !items.is_empty() {
                    rows.push(RowSpec::small_section(&self.catalog.get("search-more-to-hear"), ""));
                    self.card_rows(&mut rows, &items, columns, false);
                }
            }
            if rows.is_empty() {
                rows.push(RowSpec::message("", &self.catalog.get("search-empty-hint")));
            }
            return ready(rows);
        }
        let found = match &self.search.found.load {
            Load::Ready(found) => found.clone(),
            Load::Failed(error) => return failed(error),
            _ => return ready(vec![RowSpec::message("", &self.catalog.get("search-searching"))]),
        };
        let artists: Vec<&Collection> = found.collections.iter().filter(|c| c.id.kind == Kind::Artist).collect();
        let others: Vec<Collection> = found.collections.iter().filter(|c| c.id.kind != Kind::Artist).cloned().collect();
        match self.search.filter {
            1 => self.track_rows(&mut rows, &found.tracks),
            2 => {
                for artist in &artists {
                    let row = self.artist_hit(artist);
                    rows.push(row);
                }
            }
            _ => {
                if let Some(artist) = artists.first() {
                    let row = self.artist_hit(artist);
                    rows.push(row);
                }
                self.track_rows(&mut rows, &found.tracks);
                if !others.is_empty() {
                    rows.push(RowSpec::small_section(&self.catalog.get("search-albums-playlists"), ""));
                    self.card_rows(&mut rows, &others, columns, false);
                }
            }
        }
        if rows.is_empty() {
            rows.push(RowSpec::message(&self.catalog.get("search-nothing-title"), &self.catalog.get("search-nothing-hint")));
        }
        ready(rows)
    }

    fn library_page(&mut self, wide: bool, columns: usize) -> PageModel {
        let tab = self.library_tab;
        let more = match &self.library[tab].load {
            Load::Ready(LibraryState { next, .. }) => next.is_some(),
            Load::Failed(error) => return failed(error),
            _ => return loading(),
        };
        let mut rows = Vec::new();
        let query = self.library_query[tab].clone();
        let folded = fold(&query);

        // Бокового меню на телефоне нет.
        let pins = if wide || !folded.is_empty() { Vec::new() } else { self.pins() };
        if !pins.is_empty() {
            rows.push(RowSpec::small_section(&self.catalog.get("nav-pinned"), ""));
            self.card_rows(&mut rows, &pins, columns, false);
            rows.push(RowSpec::small_section(&self.catalog.get("library-all"), ""));
        }

        let empty = if tab == 3 {
            let (total_tracks, has_album, has_added, order, shown) = {
                let Load::Ready(state) = &self.library[3].load else { unreachable!() };
                let tracks = &state.tracks;
                let has_album = tracks.iter().any(|t| t.album.is_some());
                let has_added = tracks.iter().any(|t| t.added_at.is_some());
                let order = if self.library_tracks_sort.key == kamerton_core::arrange::SortKey::Plays {
                    let my_plays: Vec<u32> = tracks.iter().map(|t| self.listens.count(&t.id)).collect();
                    self.library_tracks_sort.order_with_plays(tracks, &my_plays)
                } else {
                    self.library_tracks_sort.order(tracks)
                };
                let shown: Vec<usize> = if folded.is_empty() {
                    order.clone()
                } else {
                    order.iter().copied().filter(|&i| kamerton_core::arrange::matches(&tracks[i], &folded)).collect()
                };
                (tracks.len(), has_album, has_added, order, shown)
            };
            let _ = order;
            if total_tracks > 1 {
                let sort = self.library_tracks_sort;
                rows.push(RowSpec {
                    title: query,
                    index: sort.key as i32,
                    flag: sort.reversed,
                    boxed: has_album,
                    round: has_added,
                    ..RowSpec::new(RowKind::Tools)
                });
            }
            // Строим строки треков напрямую по индексам без промежуточного клонирования всего списка.
            {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                let mut covers = self.covers.lock().unwrap_or_else(|e| e.into_inner());
                let Load::Ready(state) = &self.library[3].load else { unreachable!() };
                rows.reserve(shown.len());
                self.visible.reserve(shown.len());
                for &idx in &shown {
                    let track = &state.tracks[idx];
                    let spec = self.track_with(track, self.visible.len(), now, None, &mut covers);
                    self.visible.push(track.clone());
                    rows.push(RowSpec { track: spec, ..RowSpec::new(RowKind::Track) });
                }
            }
            if shown.is_empty() && total_tracks > 0 {
                rows.push(RowSpec::message(&self.catalog.get("search-nothing-title"), &self.catalog.get("list-nothing-hint")));
            }
            total_tracks == 0
        } else {
            let mut all = match &self.library[tab].load {
                Load::Ready(state) => state.items.clone(),
                _ => Vec::new(),
            };
            let empty = all.is_empty() && (tab != 0 || self.liked_card().is_none());
            // «Любимые треки» всегда первые в списке плейлистов.
            if tab == 0
                && let Some(liked) = self.liked_card()
                && !all.iter().any(|c| c.id == liked.id)
            {
                all.insert(0, liked);
            }
            if all.len() > 1 {
                let sort = self.library_sort[tab];
                rows.push(RowSpec {
                    title: query,
                    cover: 1,
                    index: sort.key as i32,
                    flag: sort.reversed,
                    boxed: tab != 2,
                    ..RowSpec::new(RowKind::Tools)
                });
            }
            let ordered: Vec<Collection> = self.library_sort[tab]
                .order(&all)
                .into_iter()
                .map(|i| all[i].clone())
                .filter(|c| folded.is_empty() || matches_collection(c, &folded))
                .collect();
            self.card_rows(&mut rows, &ordered, columns, false);
            if ordered.is_empty() && !all.is_empty() {
                rows.push(RowSpec::message(&self.catalog.get("search-nothing-title"), &self.catalog.get("library-nothing-hint")));
            }
            empty
        };
        if empty {
            rows.push(RowSpec::message(&self.catalog.get("library-empty-title"), &self.catalog.get("library-empty-hint")));
        } else if more {
            rows.push(RowSpec::new(RowKind::More));
        }
        ready(rows)
    }

    fn downloads_page(&mut self, columns: usize) -> PageModel {
        self.sections.clear();
        let split = |items: &[Item], done: bool| -> Vec<Track> {
            items.iter().filter(|i| (i.status.state == State::Done) == done).map(|i| i.track.clone()).collect()
        };
        let (left, mut done) = (split(&self.loads.view.items, false), split(&self.loads.view.items, true));
        done.reverse();
        let service = self.active.clone().unwrap_or_default();
        let kept = self.prefs.kept.get(&service).cloned().unwrap_or_default();
        let top = self.top_shelf().tracks;
        let mut rows = vec![RowSpec::new(RowKind::Downloads)];
        if !left.is_empty() {
            self.downloads_part(&mut rows, "downloads-current", &left, -1);
        }
        if !kept.is_empty() {
            rows.push(RowSpec::small_section(&self.catalog.get("search-albums-playlists"), ""));
            self.card_rows(&mut rows, &kept, columns, false);
        }
        if !top.is_empty() {
            let more = if top.len() > TOP_ROWS { TOP_SHELF } else { -1 };
            self.downloads_part(&mut rows, "downloads-top", &top[..top.len().min(TOP_ROWS)], more);
        }
        if !done.is_empty() {
            self.downloads_part(&mut rows, "downloads-done", &done, -1);
        }
        if self.loads.view.items.is_empty() {
            rows.push(RowSpec::message(&self.catalog.get("downloads-empty-title"), &self.catalog.get("downloads-empty-hint")));
        }
        ready(rows)
    }

    fn downloads_part(&mut self, rows: &mut Vec<RowSpec>, key: &str, tracks: &[Track], shelf: i32) {
        let title = self.catalog.get(key);
        let action = if shelf >= 0 { self.catalog.get("action-show-all") } else { String::new() };
        rows.push(RowSpec { index: shelf, ..RowSpec::small_section(&title, &action) });
        self.sections.push((self.visible.len(), title));
        self.track_rows(rows, tracks);
    }

    fn related_page(&mut self, columns: usize) -> PageModel {
        let (seed, shelves): (Track, Vec<Shelf>) = {
            let Some(state) = self.top().related.as_ref() else {
                return PageModel::default();
            };
            match &state.shelves.load {
                Load::Ready(shelves) => (state.seed.clone(), filter_shelves(shelves.clone(), &self.prefs.blocklist)),
                Load::Failed(error) => return failed(error),
                _ => return loading(),
            }
        };
        let has_tracks = shelves.iter().any(|s| !s.tracks.is_empty());
        let mut rows = Vec::new();
        rows.push(RowSpec {
            title: self.catalog.fmt("related-title", &[("title", &seed.title)]),
            info: seed.artist_line(),
            cover: self.cover(&seed.artwork),
            round: false,
            index: LOOSE_PAGE,
            flag: has_tracks,
            boxed: false,
            ..RowSpec::new(RowKind::Header)
        });
        for shelf in &shelves {
            if !shelf.tracks.is_empty() || !shelf.items.is_empty() {
                rows.push(RowSpec::small_section(&self.shelf_title(&shelf.title), ""));
                if !shelf.tracks.is_empty() {
                    self.track_rows(&mut rows, &shelf.tracks);
                }
                if !shelf.items.is_empty() {
                    self.card_rows(&mut rows, &shelf.items, columns, false);
                }
            }
        }
        if rows.len() == 1 {
            rows.push(RowSpec::message("", &self.catalog.get("related-empty")));
        } else if self.late_of_top().is_some() {
            rows.push(RowSpec::new(RowKind::More));
        }
        PageModel { can_radio: self.capabilities().radio, ..ready(rows) }
    }

    fn shelf_page(&mut self, columns: usize) -> PageModel {
        let Some(mut raw) = self.top().shelf.as_deref().cloned() else {
            return PageModel::default();
        };
        let mut has_next = false;
        if let Some(artist_id) = self.top().artist_tracks_of.clone()
            && let Some((live_tracks, next)) = self.live_artist_tracks(&artist_id)
        {
            raw.tracks = live_tracks.to_vec();
            has_next = next;
        }
        let title = self.shelf_title(&raw.title);
        let shelf = filter_shelves(vec![raw], &self.prefs.blocklist).into_iter().next().unwrap_or(Shelf {
            title: String::new(),
            items: Vec::new(),
            tracks: Vec::new(),
        });
        let mut rows = Vec::new();
        if !shelf.tracks.is_empty() {
            let cover = shelf.tracks.first().map(|t| self.cover(&t.artwork)).unwrap_or(0);
            rows.push(RowSpec {
                title: title.clone(),
                info: text::tracks(&self.catalog, shelf.tracks.len() as u64),
                cover,
                round: false,
                index: LOOSE_PAGE,
                flag: true,
                boxed: false,
                ..RowSpec::new(RowKind::Header)
            });
            self.track_rows(&mut rows, &shelf.tracks);
            if has_next {
                rows.push(RowSpec::new(RowKind::More));
            }
            if !shelf.items.is_empty() {
                rows.push(RowSpec::small_section(&self.catalog.get("search-albums-playlists"), ""));
                self.card_rows(&mut rows, &shelf.items, columns, false);
            }
        } else {
            rows.push(RowSpec::section(&title));
            if !shelf.items.is_empty() {
                self.card_rows(&mut rows, &shelf.items, columns, false);
            } else {
                rows.push(RowSpec::message("", &self.catalog.get("list-empty")));
            }
        }
        ready(rows)
    }

    fn collection_page(&mut self, wide: bool, columns: usize) -> PageModel {
        if self.top().related.is_some() {
            return self.related_page(columns);
        }
        if self.top().shelf.is_some() {
            return self.shelf_page(columns);
        }
        {
            let listens = &self.listens;
            let Some(state) = self.stack.last_mut().and_then(|e| e.collection.as_mut()) else {
                return PageModel::default();
            };
            match &state.page.load {
                Load::Ready(_) => {}
                Load::Failed(error) => return failed(error),
                _ => return PageModel { round_head: state.card.id.kind == Kind::Artist, ..loading() },
            }
            state.ensure_arranged(listens);
        }

        // Без клонирования CollectionPage и всех треков: берём только лёгкие поля и индексы.
        let (card, state_cut, query, sort, focus_id, page_info, has_next, total_tracks, has_album, has_added, header_artists, shelves, shown_count) = {
            let state = self.top().collection.as_ref().expect("проверено выше");
            let Load::Ready(page) = &state.page.load else { unreachable!() };
            let total_tracks = page.tracks.len();
            let has_album = page.info.id.kind != Kind::Album && page.tracks.iter().any(|t| t.album.is_some());
            let has_added = page.tracks.iter().any(|t| t.added_at.is_some());
            let header_artists = if page.info.id.kind == Kind::Album {
                page.tracks.first().map(artist_links).unwrap_or_default()
            } else {
                Vec::new()
            };
            let shown_count = state.cache.as_ref().map_or(0, |c| c.shown.len());
            (
                state.card.clone(),
                state.cut,
                state.query.clone(),
                state.sort,
                state.focus.clone(),
                page.info.clone(),
                page.next.is_some(),
                total_tracks,
                has_album,
                has_added,
                header_artists,
                page.shelves.clone(),
                shown_count,
            )
        };

        let artist = page_info.id.kind == Kind::Artist;
        let art = if page_info.artwork.0.is_empty()
            || (artist && !card.artwork.0.is_empty() && page_info.artwork.0.iter().any(|a| super::pages::is_wide_google_banner(&a.url)))
        {
            &card.artwork
        } else {
            &page_info.artwork
        };
        let info = if !page_info.subtitle.is_empty() {
            page_info.subtitle.clone()
        } else if artist {
            let albums = shelves.iter().flat_map(|s| &s.items).filter(|c| c.id.kind == Kind::Album).count();
            let mut parts = vec![text::tracks(&self.catalog, total_tracks as u64)];
            if albums > 0 {
                parts.push(text::albums(&self.catalog, albums as u64));
            }
            parts.join(", ")
        } else {
            text::tracks(&self.catalog, page_info.track_count.map_or(total_tracks as u64, u64::from))
        };
        let mut rows = Vec::with_capacity(shown_count + 4);
        rows.push(RowSpec {
            title: page_info.title.clone(),
            info,
            cover: if is_liked_playlist(&card.id) { -1 } else { self.cover(art) },
            round: artist,
            index: self.cards.key(&card),
            flag: total_tracks > 0,
            boxed: self.is_pinned(&card.id),
            track: TrackSpec { artists: header_artists, ..TrackSpec::default() },
            ..RowSpec::new(RowKind::Header)
        });
        if artist && total_tracks > 0 {
            let more = shown_count > ARTIST_TOP_TRACKS || has_next;
            rows.push(RowSpec {
                title: self.catalog.get("list-popular"),
                info: if more { self.catalog.get("action-show-all") } else { String::new() },
                flag: true,
                index: if more { ARTIST_TOP_SHELF } else { -1 },
                ..RowSpec::new(RowKind::Section)
            });
        }
        if !artist && total_tracks > 1 {
            let partly = has_next && !query.is_empty();
            let total = page_info.track_count.map_or(0, |n| n as usize).max(total_tracks);
            let loaded_s = total_tracks.to_string();
            let total_s = total.to_string();
            rows.push(RowSpec {
                info: if partly {
                    self.catalog.fmt("list-searching-part", &[("loaded", &loaded_s), ("total", &total_s)])
                } else {
                    String::new()
                },
                title: query,
                index: sort.key as i32,
                flag: sort.reversed,
                boxed: has_album,
                round: has_added,
                ..RowSpec::new(RowKind::Tools)
            });
        }
        // Строим строки треков напрямую по кэшированным индексам с одним замком covers и одним SystemTime::now().
        {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let page_id = Some(&card.id);
            let mut covers = self.covers.lock().unwrap_or_else(|e| e.into_inner());
            let catalog = &self.catalog;
            let likes = &self.likes;
            let listens = &self.listens;
            let shown = &self.loads.shown;
            let visible = &mut self.visible;
            if let Some(state) = self.stack.last().and_then(|e| e.collection.as_ref())
                && let (Load::Ready(page), Some(cache)) = (&state.page.load, &state.cache)
            {
                let limit = if artist { ARTIST_TOP_TRACKS } else { usize::MAX };
                visible.reserve(cache.shown.len().min(limit));
                for &pos in cache.shown.iter().take(limit) {
                    let track = &page.tracks[cache.order[pos]];
                    let on_same_album = track.album_id.as_ref().is_some_and(|id| page_id == Some(id));
                    let (load, percent) = load_of(shown, &track.id);
                    let spec = TrackSpec {
                        id: track.id.to_string(),
                        index: visible.len() as i32,
                        title: track.title.clone(),
                        artist: track.artist_line(),
                        artists: artist_links(track),
                        album: track.album_id.is_some() && !on_same_album,
                        album_name: if on_same_album { String::new() } else { track.album.clone().unwrap_or_default() },
                        added: track.added_at.map(|ts| text::added_date(catalog, ts, now)).unwrap_or_default(),
                        plays: track.plays.clone().unwrap_or_default(),
                        my_plays: listens.count(&track.id) as i32,
                        length: track.duration_ms.map(text::clock).unwrap_or_default(),
                        cover: covers.id(&track.artwork),
                        liked: likes.get(&track.id).is_some_and(|l| l.shown),
                        blocked: self.prefs.blocklist.is_track_blocked(track),
                        recommended: false,
                        load,
                        percent,
                    };
                    let focus = focus_id.as_ref() == Some(&track.id);
                    visible.push(track.clone());
                    rows.push(RowSpec { track: spec, flag: focus, ..RowSpec::new(RowKind::Track) });
                }
            }
        }
        if shown_count == 0 && total_tracks > 0 {
            rows.push(RowSpec::message(&self.catalog.get("search-nothing-title"), &self.catalog.get("list-nothing-hint")));
        }
        if has_next && (!artist || shown_count < ARTIST_TOP_TRACKS) {
            rows.push(RowSpec::new(RowKind::More));
        }
        let card_limit = if wide { 4 } else { 2 };
        for (si, shelf) in shelves.iter().enumerate() {
            if shelf.is_empty() {
                continue;
            }
            if artist && !shelf.items.is_empty() {
                let show_all = shelf.items.len() > card_limit;
                rows.push(RowSpec {
                    title: self.shelf_title(&shelf.title),
                    info: if show_all { self.catalog.get("action-show-all") } else { String::new() },
                    flag: true,
                    index: if show_all { ARTIST_SHELF_BASE + si as i32 } else { -1 },
                    ..RowSpec::new(RowKind::Section)
                });
                if !shelf.tracks.is_empty() {
                    self.track_rows(&mut rows, &shelf.tracks);
                }
                let cards = shelf.items.iter().map(|c| self.card(c)).collect();
                rows.push(RowSpec { cards, ..RowSpec::new(RowKind::CardCarousel) });
            } else {
                rows.push(RowSpec::small_section(&self.shelf_title(&shelf.title), ""));
                if !shelf.tracks.is_empty() {
                    self.track_rows(&mut rows, &shelf.tracks);
                }
                if !shelf.items.is_empty() {
                    self.card_rows(&mut rows, &shelf.items, columns, false);
                }
            }
        }
        if self.late_of_top().is_some() {
            rows.push(RowSpec::new(RowKind::More));
        }
        let hidden = page_info.track_count.map_or(0, u64::from).saturating_sub(total_tracks as u64);
        if state_cut {
            rows.push(RowSpec::message(&self.catalog.get("list-cut-title"), &self.catalog.get("list-cut-hint")));
        } else if !has_next && !artist && hidden > 0 {
            let count = text::tracks(&self.catalog, hidden);
            rows.push(RowSpec::message(
                &self.catalog.fmt("list-hidden-title", &[("count", &count)]),
                &self.catalog.get("list-hidden-hint"),
            ));
        } else if rows.len() == 1 && page_info.id.kind == Kind::Playlist && page_info.track_count != Some(0) {
            rows.push(RowSpec::message(&self.catalog.get("list-private-title"), &self.catalog.get("list-private-hint")));
        } else if rows.len() == 1 {
            rows.push(RowSpec::message("", &self.catalog.get("list-empty")));
        }
        let page_blocked = artist && self.prefs.blocklist.is_artist_blocked(&card.id);
        let can_radio = self.capabilities().radio && !is_liked_playlist(&card.id);
        let (can_download, kept) = (self.can_download_list(&card.id) && total_tracks > 0, self.is_kept(&card.id));
        let unfinished = self.is_unfinished(&card);
        let hide_album = page_info.id.kind == Kind::Album;
        PageModel { page_blocked, can_radio, can_download, kept, unfinished, hide_album, ..ready(rows) }
    }

    fn queue_page(&mut self) -> PageModel {
        let upcoming = &self.player.upcoming;
        let can_radio = self.capabilities().radio;
        if self.player.current.is_none() && upcoming.is_empty() {
            let rows = vec![RowSpec::message(&self.catalog.get("queue-empty-title"), &self.catalog.get("queue-empty-hint"))];
            return PageModel { can_radio, ..ready(rows) };
        }
        let mut rows = Vec::with_capacity(upcoming.len() + 4);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let mut covers = self.covers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = self.player.current.as_ref() {
            rows.push(RowSpec::small_section(&self.catalog.get("queue-now"), ""));
            let mut spec = self.track_with(&item.track, 0, now, None, &mut covers);
            spec.recommended = item.auto;
            rows.push(RowSpec { track: spec, ..RowSpec::new(RowKind::NowPlaying) });
        }
        let mut auto_header = false;
        let has_manual = upcoming.iter().any(|i| !i.auto);
        if has_manual || upcoming.is_empty() {
            rows.push(RowSpec::small_section(&self.catalog.get("queue-next"), ""));
        }
        for (i, item) in upcoming.iter().enumerate() {
            if item.auto && !auto_header {
                auto_header = true;
                rows.push(RowSpec::small_section(&self.catalog.get("queue-autoplay-section"), ""));
            }
            let mut spec = self.track_with(&item.track, i, now, None, &mut covers);
            spec.recommended = item.auto;
            rows.push(RowSpec { track: spec, flag: i == 0, ..RowSpec::new(RowKind::QueueItem) });
        }
        drop(covers);
        if upcoming.is_empty() {
            rows.push(RowSpec::message("", &self.catalog.get("queue-next-empty")));
        }
        PageModel { can_clear: !upcoming.is_empty(), can_radio, queue_len: upcoming.len() as i32, ..ready(rows) }
    }

    /// «+0,5 с»: на сколько строки позже своего времени.
    fn lyrics_shift_text(&self) -> String {
        let shift = self.lyrics_shift();
        let sign = match shift {
            0 => "",
            1.. => "+",
            _ => "−",
        };
        let seconds = (f64::from(shift.abs()) / 1000.0).to_string();
        let seconds = seconds.replace('.', &self.catalog.get("decimal-mark"));
        self.catalog.fmt("player-lyrics-shift", &[("seconds", &format!("{sign}{seconds}"))])
    }

    fn player_model(&self) -> PlayerModel {
        let p = &self.player;
        let caps = self.capabilities();
        let track = self.current_track();
        let lyrics = match &self.lyrics.load {
            Load::Ready(Some(l)) if !l.lines.is_empty() => Some(l),
            _ => None,
        };
        let lyrics_state = if !self.can_lyrics() || !self.prefs.words {
            LyricsState::Hidden
        } else if let Some(l) = lyrics {
            if l.lines.iter().all(|l| l.at_ms.is_some()) { LyricsState::Synced } else { LyricsState::Plain }
        } else if matches!(self.lyrics.load, Load::Idle | Load::Loading) {
            LyricsState::Loading
        } else {
            LyricsState::Missing
        };
        let lyrics = lyrics.filter(|_| matches!(lyrics_state, LyricsState::Synced | LyricsState::Plain));
        PlayerModel {
            has_track: track.is_some(),
            id: track.map(|t| t.id.to_string()).unwrap_or_default(),
            title: track.map(|t| t.title.clone()).unwrap_or_default(),
            artist: track.map(Track::artist_line).unwrap_or_default(),
            cover: track.map_or(0, |t| self.cover(&t.artwork)),
            artists: track.map(artist_links).unwrap_or_default(),
            album: track.is_some_and(|t| t.album_id.is_some()),
            source: match self.playing_from() {
                Some(from) if self.loose_page_id().as_ref() == Some(from) => LOOSE_PAGE,
                from => self.cards.find(from),
            },
            starting: self.cards.find(self.starting.as_ref()),
            playing: p.playing,
            buffering: p.buffering,
            recommended: p.current.as_ref().is_some_and(|i| i.auto),
            liked: track.and_then(|t| self.likes.get(&t.id)).is_some_and(|l| l.shown),
            can_like: caps.likes,
            can_save: caps.likes || (caps.edit_playlists && caps.library),
            shuffle: p.shuffle,
            repeat: match p.repeat {
                Repeat::Off => 0,
                Repeat::All => 1,
                Repeat::One => 2,
            },
            length: self.duration().map(text::clock).unwrap_or_default(),
            volume: p.volume,
            lyrics_lines: lyrics.map(|l| l.lines.clone()).unwrap_or_default(),
            lyrics_source: lyrics.map(|l| l.source.clone()).unwrap_or_default(),
            lyrics_state,
            lyrics_shift: self.lyrics_shift_text(),
        }
    }

    fn sidebar_pins_model(&mut self) -> Vec<CardSpec> {
        if self.service().is_none() {
            return Vec::new();
        }
        self.pins().iter().map(|c| self.card(c)).collect()
    }

    fn sidebar_model(&mut self) -> Vec<CardSpec> {
        if self.service().is_none() {
            return Vec::new();
        }
        let mut items = Vec::new();
        if let Some(liked) = self.liked_card()
            && !self.is_pinned(&liked.id)
        {
            items.push(liked);
        }
        if let Load::Ready(all) = &self.sidebar.load {
            items.extend(all.iter().filter(|c| !self.is_pinned(&c.id)).cloned());
        }
        items.iter().map(|c| self.card(c)).collect()
    }

    fn settings_model(&self, on_settings: bool) -> SettingsModel {
        let blocked_items = self
            .active
            .as_deref()
            .map(|service| {
                self.prefs
                    .blocklist
                    .artists_for(service)
                    .map(|e| BlockedRowModel { id: e.id.to_string(), name: e.name.clone(), artist: true })
                    .chain(
                        self.prefs
                            .blocklist
                            .tracks_for(service)
                            .map(|e| BlockedRowModel { id: e.id.to_string(), name: e.name.clone(), artist: false }),
                    )
                    .collect()
            })
            .unwrap_or_default();
        let lyrics_providers = self
            .prefs
            .lyrics_providers
            .iter()
            .map(|p| {
                let (title_key, info_key) = match p.id {
                    super::LyricsProvider::Service => ("settings-lyrics-service-title", "settings-lyrics-service-info"),
                    super::LyricsProvider::Lrclib => ("settings-lyrics-lrclib-title", "settings-lyrics-lrclib-info"),
                    super::LyricsProvider::Simpmusic => ("settings-lyrics-simpmusic-title", "settings-lyrics-simpmusic-info"),
                    super::LyricsProvider::Karalyr => ("settings-lyrics-karalyr-title", "settings-lyrics-karalyr-info"),
                    super::LyricsProvider::Kugou => ("settings-lyrics-kugou-title", "settings-lyrics-kugou-info"),
                    super::LyricsProvider::Netease => ("settings-lyrics-netease-title", "settings-lyrics-netease-info"),
                };
                LyricsProviderRowModel {
                    id: p.id.as_str().into(),
                    name: self.catalog.get(title_key),
                    info: self.catalog.get(info_key),
                    enabled: p.enabled,
                }
            })
            .collect();
        let language = match self.catalog.locale() {
            Locale::Ru => "ru",
            Locale::En => "en",
        };
        let effect_list: Vec<EffectRowModel> = self
            .matcher
            .effects()
            .iter()
            .map(|e| EffectRowModel {
                id: e.id.clone(),
                name: e.name(language).into(),
                words: e.sample_words(language),
                enabled: !self.prefs.effects_off.contains(&e.id),
                group: e.group,
                motion: e.motion,
                colors: e.colors.clone(),
            })
            .collect();
        let on = effect_list.iter().filter(|e| e.enabled).count().to_string();
        let total = effect_list.len().to_string();
        let counted = [("on", on.as_str()), ("total", total.as_str())];
        let effects_summary = match self.prefs.effects {
            true => self.catalog.fmt("effects-count", &counted),
            false => self.catalog.get("effects-all-disabled"),
        };
        let effects_hint = self.catalog.fmt("effects-hint", &counted);
        let mut model = SettingsModel {
            effects: self.prefs.effects,
            effect_list,
            effects_summary,
            effects_hint,
            tint: self.prefs.tint,
            autoplay: self.prefs.autoplay,
            words: self.prefs.words,
            has_fades: self.capabilities().transitions,
            no_fades: self.service().is_some() && !self.capabilities().transitions,
            smooth: self.prefs.smooth,
            crossfade: self.prefs.crossfade as i32,
            crossfade_text: match self.prefs.crossfade {
                0 => self.catalog.get("settings-crossfade-off"),
                seconds => self.catalog.fmt("settings-crossfade-seconds", &[("seconds", &seconds.to_string())]),
            },
            has_clips: self.has_clips(),
            clips: self.prefs.clips,
            motion: self.prefs.motion,
            lyrics_providers,
            has_lyrics: self.service().is_none() || self.can_lyrics(),
            language: self.prefs.language.to_index(),
            close_action: self.prefs.close_action.to_index(),
            has_tray: self.has_tray,
            block_featured: self.prefs.blocklist.block_featured,
            blocked_items,
            confirm_logout: self.confirm.as_ref().map(|c| c.0.clone()).unwrap_or_default(),
            ..SettingsModel::default()
        };
        for service in self.session.services() {
            let info = service.info();
            let row = |line: String| ServiceRowModel {
                id: info.id.into(),
                name: info.name.into(),
                info: line,
                hint: info.login_hint.into(),
                active: self.player.switching.as_deref().or(self.active.as_deref()) == Some(info.id),
                signed_in: true,
            };
            match self.auth.get(info.id) {
                Some(Auth::In { account, premium }) => {
                    let line = if self.active.as_deref() == Some(info.id) {
                        self.current_track().map(|t| {
                            // Живую секунду форматируем только на экране настроек, чтобы не пересобирать список на каждом обновлении.
                            let ms = if on_settings { self.player.position_now() } else { self.player.position_ms };
                            let time = text::clock(ms);
                            self.catalog.fmt("settings-last-playing", &[("title", &t.title), ("time", &time)])
                        })
                    } else {
                        self.prefs.last.get(info.id).map(|(title, at)| {
                            let time = text::clock(*at);
                            self.catalog.fmt("settings-last-paused", &[("title", title), ("time", &time)])
                        })
                    };
                    model.services.push(row(line.unwrap_or_else(|| account.clone())));
                    model.accounts.push(row(if *premium == Some(true) { "Premium".into() } else { account.clone() }));
                }
                Some(Auth::Pending) => {}
                _ => model.unconnected.push(ServiceRowModel { signed_in: false, active: false, ..row(String::new()) }),
            }
        }
        model
    }

    fn menu_model(&mut self) -> MenuModel {
        let Some(menu) = &self.menu else {
            return MenuModel::default();
        };
        let (x, y, picking, saving) = (menu.x, menu.y, menu.picking, menu.saving);
        let name = self.service().map(|s| s.info().name).unwrap_or_default();
        match &menu.target {
            MenuTarget::Card { card, .. } => {
                let card = card.clone();
                let pins = self.pins();
                let pos = pins.iter().position(|p| p.id == card.id);
                return MenuModel {
                    open: true,
                    is_card: true,
                    pinned: pos.is_some(),
                    can_pin_up: pos.is_some_and(|i| i > 0),
                    can_pin_down: pos.is_some_and(|i| i + 1 < pins.len()),
                    can_radio: self.capabilities().radio && !is_liked_playlist(&card.id),
                    title: card.title.clone(),
                    artist: info_of(&self.catalog, &card),
                    cover: if is_liked_playlist(&card.id) { -1 } else { self.cover(&card.artwork) },
                    x,
                    y,
                    can_download: self.can_download_list(&card.id),
                    kept: self.is_kept(&card.id),
                    unfinished: self.is_unfinished(&card),
                    url: card.url.unwrap_or_default(),
                    open_label: self.catalog.fmt("action-open-in", &[("service", name)]),
                    ..MenuModel::default()
                };
            }
            MenuTarget::Track(track) => {
                let track = track.clone();
                let (can_remove, inside, recents) = (menu.within.is_some(), menu.inside.clone(), menu.recent.clone());
                let query = fold(&menu.playlist_query);
                let loading = matches!(menu.playlists.load, Load::Loading);
                let mut playlists = match &menu.playlists.load {
                    Load::Ready(items) => items.clone(),
                    _ => Vec::new(),
                };
                // Недавние плейлисты поднимаем вверх по снимку на момент открытия, чтобы список не прыгал.
                if !recents.is_empty() {
                    playlists.sort_by_key(|c| {
                        let id = c.id.to_string();
                        recents.iter().position(|r| r == &id).unwrap_or(usize::MAX)
                    });
                }
                if !query.is_empty() {
                    playlists.retain(|c| matches_collection(c, &query));
                }
                let caps = self.capabilities();
                let liked = self.likes.get(&track.id).is_some_and(|l| l.shown);
                let track_blocked = self.prefs.blocklist.is_track_id_blocked(&track.id);
                let artist_blocked = track
                    .artists
                    .iter()
                    .find_map(|a| a.id.as_ref())
                    .is_some_and(|id| self.prefs.blocklist.is_artist_blocked(id));
                let load = load_of(&self.loads.shown, &track.id).0;
                let can_download = load == LoadState::None && !self.prefs.blocklist.is_track_blocked(&track) && self.store().is_some();
                MenuModel {
                    open: true,
                    is_card: false,
                    pinned: false,
                    can_pin_up: false,
                    can_pin_down: false,
                    title: track.title.clone(),
                    artist: track.artist_line(),
                    cover: self.cover(&track.artwork),
                    x,
                    y,
                    can_playlist: caps.edit_playlists && caps.library,
                    can_like: caps.likes,
                    liked,
                    can_radio: caps.radio,
                    can_related: caps.related,
                    track_blocked,
                    artist_blocked,
                    can_album: track.album_id.is_some(),
                    can_artist: track.artists.iter().any(|a| a.id.is_some()),
                    url: track.url.clone().unwrap_or_default(),
                    open_label: self.catalog.fmt("action-open-in", &[("service", name)]),
                    picking,
                    saving,
                    loading,
                    can_remove,
                    playlists: playlists.iter().map(|c| CardSpec { added: inside.contains(&c.id), ..self.card(c) }).collect(),
                    can_download,
                    load,
                    kept: false,
                    unfinished: false,
                }
            }
        }
    }

    fn sort_menu_model(&self, page: &PageModel) -> SortMenuModel {
        let Some((x, y)) = self.sort_menu else {
            return SortMenuModel::default();
        };
        let Some(tools) = page.rows.iter().find(|r| r.kind == RowKind::Tools) else {
            return SortMenuModel::default();
        };
        let collections = tools.cover == 1;
        let has_plays = !collections
            && page.rows.iter().any(|r| r.kind == RowKind::Track && (!r.track.plays.is_empty() || r.track.my_plays > 0));
        SortMenuModel {
            open: true,
            collections,
            has_album: !collections && tools.boxed,
            has_added: !collections && tools.round,
            has_plays,
            has_author: collections && tools.boxed,
            active: tools.index,
            reversed: tools.flag,
            x,
            y,
        }
    }

    fn track_columns_model(&self) -> TrackColumnsModel {
        let c = &self.prefs.track_columns;
        let (menu_open, x, y) = match self.columns_menu {
            Some((x, y)) => (true, x, y),
            None => (false, 0.0, 0.0),
        };
        TrackColumnsModel {
            show_artist: c.artist,
            show_album: c.album,
            show_added: c.added,
            show_duration: c.duration,
            show_plays: c.plays,
            w_title: c.w_title,
            w_artist: c.w_artist,
            w_album: c.w_album,
            w_added: c.w_added,
            w_duration: c.w_duration,
            w_plays: c.w_plays,
            menu_open,
            x,
            y,
        }
    }

    fn toast_model(&self) -> ToastModel {
        match &self.toast {
            None => ToastModel::default(),
            Some(t) => ToastModel {
                open: true,
                text: t.text.clone(),
                error: t.error.as_ref().map(crate::errors::kind),
                fix: t.error.as_ref().map_or(ErrorFix::None, |e| match e {
                    // Из сообщения действуем только тем, что можно сделать на месте.
                    Error::Unavailable(_) => ErrorFix::None,
                    e => crate::errors::fix(e),
                }),
                can_undo: t.undo.is_some(),
            },
        }
    }

    fn update_model(&self) -> UpdateModel {
        use super::UpdatePhase;
        use crate::updater;
        let current = updater::CURRENT_VERSION.to_owned();
        let default_title = format!("Kamerton {current}");
        let self_update = updater::can_self_update();
        let base = UpdateModel {
            title: default_title.clone(),
            current_version: current,
            auto_check: self.prefs.auto_update,
            release_url: updater::RELEASES_URL.to_owned(),
            repo_url: updater::REPO_URL.to_owned(),
            ..UpdateModel::default()
        };
        let can_install_rel = |r: &updater::ReleaseInfo| self_update && r.asset.is_some() && r.checksums_url.is_some();
        let is_skipped = |ver: &str| self.prefs.skipped_version.as_deref() == Some(ver);

        match &self.update.phase {
            UpdatePhase::Idle => UpdateModel {
                status_text: self.catalog.get("settings-updates-idle"),
                ..base
            },
            UpdatePhase::Checking { manual } => UpdateModel {
                checking: *manual,
                status_text: if *manual {
                    self.catalog.get("settings-updates-checking")
                } else {
                    self.catalog.get("settings-updates-idle")
                },
                ..base
            },
            UpdatePhase::UpToDate => UpdateModel {
                status_text: self.catalog.get("settings-updates-up-to-date"),
                ..base
            },
            UpdatePhase::Available(rel) => {
                let can_install = can_install_rel(rel);
                let skipped = is_skipped(&rel.version);
                UpdateModel {
                    title: self.catalog.fmt("settings-updates-available", &[("version", &rel.version)]),
                    badge: !skipped,
                    available_version: rel.version.clone(),
                    release_url: rel.html_url.clone(),
                    can_install,
                    can_skip: !skipped,
                    status_text: self.catalog.get(if can_install {
                        "settings-updates-available-info"
                    } else {
                        "settings-updates-available-manual"
                    }),
                    ..base
                }
            }
            UpdatePhase::Downloading { release, progress } => {
                let pct = progress.to_string();
                UpdateModel {
                    title: self.catalog.fmt("settings-updates-available", &[("version", &release.version)]),
                    downloading: true,
                    progress: i32::from(*progress),
                    available_version: release.version.clone(),
                    release_url: release.html_url.clone(),
                    can_install: true,
                    status_text: self.catalog.fmt("settings-updates-downloading", &[("percent", &pct)]),
                    ..base
                }
            }
            UpdatePhase::ReadyToRestart { version, .. } => UpdateModel {
                title: self.catalog.fmt("settings-updates-ready", &[("version", version)]),
                badge: true,
                ready_restart: true,
                available_version: version.clone(),
                status_text: self.catalog.get("settings-updates-ready-info"),
                ..base
            },
            UpdatePhase::AndroidPrompted(rel) => UpdateModel {
                title: self.catalog.fmt("settings-updates-available", &[("version", &rel.version)]),
                available_version: rel.version.clone(),
                release_url: rel.html_url.clone(),
                can_install: can_install_rel(rel),
                status_text: self.catalog.get("settings-updates-android-prompt"),
                ..base
            },
            UpdatePhase::AndroidPermissionNeeded(rel) => UpdateModel {
                title: self.catalog.fmt("settings-updates-available", &[("version", &rel.version)]),
                available_version: rel.version.clone(),
                release_url: rel.html_url.clone(),
                can_install: can_install_rel(rel),
                status_text: self.catalog.get("settings-updates-android-perm"),
                ..base
            },
            UpdatePhase::Failed { message, release } => {
                let can_install = release.as_ref().is_some_and(can_install_rel);
                UpdateModel {
                    title: release
                        .as_ref()
                        .map(|r| self.catalog.fmt("settings-updates-available", &[("version", &r.version)]))
                        .unwrap_or(default_title),
                    available_version: release.as_ref().map(|r| r.version.clone()).unwrap_or_default(),
                    release_url: release.as_ref().map(|r| r.html_url.clone()).unwrap_or_else(|| updater::RELEASES_URL.to_owned()),
                    can_install,
                    status_text: self.catalog.fmt("settings-updates-failed", &[("error", message)]),
                    is_error: true,
                    ..base
                }
            }
        }
    }
}

fn info_of(cat: &crate::i18n::Catalog, c: &Collection) -> String {
    if c.subtitle.is_empty() { c.track_count.map(|n| text::tracks(cat, n as u64)).unwrap_or_default() } else { c.subtitle.clone() }
}

pub(super) fn ready(rows: Vec<RowSpec>) -> PageModel {
    PageModel { status: PageStatus::Ready, rows, ..PageModel::default() }
}

fn loading() -> PageModel {
    PageModel { status: PageStatus::Loading, ..PageModel::default() }
}

fn failed(error: &Error) -> PageModel {
    let failure = Controller::failure(error);
    let status = match failure.kind {
        ErrorKind::Offline => PageStatus::Offline,
        ErrorKind::Outdated => PageStatus::Outdated,
        _ => PageStatus::Error,
    };
    PageModel { status, failure: Some(failure), ..PageModel::default() }
}

fn artist_links(track: &Track) -> Vec<(String, bool)> {
    track.artists.iter().map(|a| (a.name.clone(), a.id.is_some())).collect()
}
