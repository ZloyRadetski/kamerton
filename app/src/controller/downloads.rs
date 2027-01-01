//! Загрузки: действия пользователя, автоматические списки и то, что из этого видно.

use super::{
    Action, Auth, Controller, LIKED_RAW, LIKED_YOUTUBE, Load, MenuState, MenuTarget, Msg, Page, Source, Ticket, is_liked_playlist, listens, model::DownloadsModel,
    more_tracks, open_collection,
};
use crate::{text, ui::LoadState};
use kamerton_core::{
    gate::background,
    Collection, Error, Kind, Lyrics, MediaId, PlayerState, Result, Service, Shelf, Track,
    downloads::{GB, Halt, Owner, State, Status, Store, View},
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// Реже секунды: счётчик процентов не должен перерисовывать страницу без остановки.
const SHOW_EVERY: Duration = Duration::from_millis(700);
/// Как часто смотреть, не начался ли новый день.
const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);
pub(super) const COUNTS: [u32; 3] = [25, 50, 100];
pub(super) const LIMITS: [u64; 4] = [GB, 5 * GB, 10 * GB, 20 * GB];
/// Номер полки «Самые прослушиваемые» для «Показать все».
pub(super) const TOP_SHELF: i32 = 1_000_000;
/// Вкладка загрузок идёт после обычных разделов библиотеки.
pub(super) const TAB: usize = 4;
/// `confirm` для «Удалить всё».
const CLEAR: &str = "downloads";
/// Больше страниц у настоящего списка не бывает.
const MAX_PAGES: usize = 500;

/// Что скачать, когда пользователь согласится.
#[derive(Clone)]
pub(super) enum Wanted {
    Track(Track),
    List(Collection),
}

pub(super) enum Prompt {
    /// Предупреждение перед первым включением.
    Enable(Option<Wanted>),
    /// Размер списка перед скачиванием.
    List { card: Collection, tracks: Vec<Track>, bytes: u64 },
    /// Что сделать с уже сохранённым списком. `whole` запоминаем при открытии: пока окно на экране,
    /// список может докачаться, и под пальцем вместо «Докачать» оказалось бы «Удалить».
    Kept { card: Collection, whole: bool },
}

#[derive(Default)]
pub(super) struct Loads {
    pub view: View,
    pub shown: HashMap<MediaId, Status>,
    pub prompt: Option<Prompt>,
    /// Список, размер которого сейчас узнаём.
    sizing: Option<u64>,
    /// Для этих треков текст уже искали и не дождались ответа.
    tried: HashSet<MediaId>,
    lyrics: Option<u64>,
    /// Сервис → день последнего обновления списков.
    refreshed: HashMap<String, u32>,
}

/// Весь список целиком, со всеми продолжениями.
async fn collect(service: Arc<dyn Service>, card: Collection) -> Result<Vec<Track>> {
    let source = if is_liked_playlist(&card.id) { Source::Liked } else { Source::Collection(card.id.clone()) };
    let page = open_collection(service.clone(), card).await?;
    let (mut tracks, mut next) = (page.tracks, page.next);
    for _ in 0..MAX_PAGES {
        let Some(token) = next.take() else { break };
        let Page { items, next: more } = more_tracks(service.clone(), source.clone(), token.clone()).await?;
        tracks.extend(items);
        next = more.filter(|n| *n != token);
    }
    Ok(tracks)
}

pub(super) fn load_of(shown: &HashMap<MediaId, Status>, id: &MediaId) -> (LoadState, i32) {
    shown.get(id).map_or((LoadState::None, 0), |s| {
        let state = match s.state {
            State::Queued => LoadState::Queued,
            State::Active => LoadState::Active,
            State::Done => LoadState::Done,
            State::Failed => LoadState::Failed,
        };
        (state, i32::from(s.percent))
    })
}

fn list_owner(card: &Collection) -> Owner {
    Owner::List(card.id.to_string())
}

impl Controller {
    /// Хранилище активного сервиса. `None` — сервис скачивать не умеет.
    pub(super) fn store(&self) -> Option<Arc<Store>> {
        self.session.downloads(self.active.as_deref()?).cloned()
    }

    pub(super) fn start_downloads(&mut self) {
        let ids: Vec<&'static str> = self.auth.keys().copied().collect();
        for id in ids {
            let Some(store) = self.session.downloads(id).cloned() else { continue };
            if id == "ytmusic" {
                let owner = |raw: &str| Owner::List(MediaId::new(id, Kind::Playlist, raw).to_string());
                store.rename_owner(&owner(LIKED_YOUTUBE), &owner(LIKED_RAW));
            }
            let (mut changed, sink) = (store.subscribe(), self.sink.clone());
            self.covers.lock().unwrap_or_else(|e| e.into_inner()).add_store(store);
            self.runtime.spawn(async move {
                while changed.changed().await.is_ok() {
                    changed.borrow_and_update();
                    sink(Msg::Downloads);
                    tokio::time::sleep(SHOW_EVERY).await;
                }
            });
        }
        self.after(CHECK_EVERY, Msg::DownloadsTick);
    }

    pub(super) fn on_downloads_tick(&mut self) {
        self.after(CHECK_EVERY, Msg::DownloadsTick);
        // Запустились без сети: пробуем войти снова, иначе очередь так и будет стоять.
        if let Some(id) = self.active.clone().filter(|id| matches!(self.auth.get(id.as_str()), Some(Auth::Failed(Error::Offline)))) {
            self.restore(&id);
        }
        self.refresh_lists();
    }

    /// Качать можно только там, где есть вход.
    pub(super) fn sync_ready(&self) {
        for (id, auth) in &self.auth {
            if let Some(store) = self.session.downloads(id) {
                store.set_ready(matches!(auth, Auth::In { .. }));
            }
        }
    }

    /// Перечитать состояние загрузок. `false` — показывать нечего нового.
    pub(super) fn refresh_downloads(&mut self) -> bool {
        let view = self.store().map(|s| s.view()).unwrap_or_default();
        let changed = view != self.loads.view;
        if changed {
            self.loads.shown = view.items.iter().map(|i| (i.track.id.clone(), i.status)).collect();
            self.loads.view = view;
            if self.library_tab == TAB && !self.has_downloads_tab() {
                self.library_tab = 0;
            }
        }
        self.fetch_stored_lyrics();
        changed
    }

    pub(super) fn reset_downloads(&mut self) {
        let refreshed = std::mem::take(&mut self.loads.refreshed);
        self.loads = Loads { refreshed, ..Loads::default() };
        self.refresh_downloads();
        // Хранилища может не быть вовсе, тогда состояние не менялось.
        if self.library_tab == TAB && !self.has_downloads_tab() {
            self.library_tab = 0;
        }
    }

    /// Дописать страницы на диск перед выходом.
    pub fn flush_pages(&self) {
        self.pages.close();
    }

    /// Записать на диск всё, что ещё не записано: приложение закрывается.
    pub fn flush_downloads(&self) {
        for id in self.auth.keys() {
            if let Some(store) = self.session.downloads(id) {
                store.flush(true);
            }
        }
    }

    pub(super) fn has_downloads_tab(&self) -> bool {
        self.store().is_some() && (self.loads.view.config.enabled || !self.loads.view.items.is_empty())
    }

    /// Тексты скачанных треков ищем по одному, чтобы не мешать остальным запросам.
    fn fetch_stored_lyrics(&mut self) {
        if self.loads.lyrics.is_some() || !self.can_lyrics() || !self.prefs.words || !self.loads.view.config.enabled {
            return;
        }
        let Some(track) = self.store().and_then(|s| s.without_lyrics(&self.loads.tried)) else { return };
        let (finder, providers, id) = (self.finder.clone(), self.prefs.enabled_lyrics_providers(), track.id.clone());
        self.loads.lyrics =
            self.request(|s, t| async move { Msg::LyricsStored(t, id, background(super::find_lyrics(s, finder, providers, track)).await) });
    }

    pub(super) fn on_lyrics_stored(&mut self, t: Ticket, id: MediaId, result: Result<Option<Lyrics>>) {
        if !self.current_ticket(&t) || self.loads.lyrics != Some(t.seq) {
            return;
        }
        self.loads.lyrics = None;
        self.loads.tried.insert(id.clone());
        match result {
            Ok(lyrics) => {
                if let Some(store) = self.store() {
                    store.save_lyrics(&id, lyrics.as_ref());
                }
                self.fetch_stored_lyrics();
            }
            // Без сети остальные тоже не найдутся: попробуем после следующей загрузки.
            Err(Error::Offline) => {
                self.loads.tried.remove(&id);
            }
            Err(_) => self.fetch_stored_lyrics(),
        }
    }

    /// Засчитать звучавшее до этого момента. `true` — прослушивание добавилось.
    pub(super) fn count_listening(&mut self, state: &PlayerState) -> bool {
        let now = Instant::now();
        let mut due = false;
        // Сначала прежнее состояние: трек мог доиграть, не прислав ни одного события.
        for state in [&self.player, state] {
            let sounding = state.playing && !state.buffering;
            let uid = state.current.as_ref().map(|i| i.uid);
            let duration = state.duration_ms.or_else(|| state.current.as_ref().and_then(|i| i.track.duration_ms));
            if self.meter.tick(now, uid, sounding, duration)
                && let Some(item) = &state.current
            {
                self.listens.add(&item.track, listens::today());
                due = true;
            }
        }
        if due {
            self.save_listens();
        }
        due
    }

    pub(super) fn save_listens(&self) {
        if let Some(dir) = &self.data {
            let (dir, listens) = (dir.clone(), self.listens.clone());
            self.runtime.spawn_blocking(move || listens.save(&dir));
        }
    }

    /// Привести скачанные «Самые прослушиваемые» к текущему счёту.
    pub(super) fn sync_top(&mut self) {
        let (Some(store), Some(service)) = (self.store(), self.active.as_deref()) else { return };
        let config = store.config();
        if !config.enabled {
            return;
        }
        let tracks = if config.auto { self.listens.top(service, config.auto_count as usize, &self.prefs.blocklist) } else { Vec::new() };
        store.assign(&Owner::Top, tracks);
        self.refresh_downloads();
    }

    /// Раз в день: пересчитать самые прослушиваемые и дозагрузить новое в сохранённых плейлистах.
    pub(super) fn refresh_lists(&mut self) {
        let (Some(service), Some(store)) = (self.service(), self.store()) else { return };
        let (id, today) = (service.info().id, listens::today());
        if !store.config().enabled || self.loads.refreshed.get(id) == Some(&today) {
            return;
        }
        self.loads.refreshed.insert(id.to_owned(), today);
        self.listens.prune(today);
        self.sync_top();
        // Альбомы не меняются.
        let lists: Vec<Collection> = self.prefs.kept.get(id).into_iter().flatten().filter(|c| c.id.kind != Kind::Album).cloned().collect();
        let sink = self.sink.clone();
        self.runtime.spawn(async move {
            for card in lists {
                let result = background(collect(service.clone(), card.clone())).await;
                let stop = result.is_err();
                sink(Msg::ListRefreshed(id.to_owned(), card, result));
                if stop {
                    break;
                }
            }
        });
    }

    pub(super) fn on_list_refreshed(&mut self, service: &str, card: &Collection, result: Result<Vec<Track>>) {
        let Ok(tracks) = result else {
            // Попробуем ещё раз при следующей проверке.
            self.loads.refreshed.remove(service);
            return;
        };
        let kept = self.prefs.kept.get(service).is_some_and(|l| l.iter().any(|c| c.id == card.id));
        // Пустой ответ на список, где были треки, больше похож на сбой, чем на правду.
        if let Some(store) = self.session.downloads(service).filter(|_| kept && !tracks.is_empty()) {
            store.assign(&list_owner(card), self.allowed(tracks));
        }
        self.refresh_downloads();
    }

    fn allowed(&self, tracks: Vec<Track>) -> Vec<Track> {
        tracks.into_iter().filter(|t| !self.prefs.blocklist.is_track_blocked(t)).collect()
    }

    pub(super) fn is_kept(&self, id: &MediaId) -> bool {
        self.prefs.kept.get(&id.service).is_some_and(|l| l.iter().any(|c| c.id == *id))
    }

    /// Сколько треков списка скачано, не скачалось и всего.
    fn list_counts(&self, card: &Collection) -> (usize, usize, usize) {
        let owner = list_owner(card);
        self.loads.view.items.iter().filter(|i| i.owners.contains(&owner)).fold((0, 0, 0), |(done, failed, all), i| {
            (done + usize::from(i.status.state == State::Done), failed + usize::from(i.status.state == State::Failed), all + 1)
        })
    }

    /// Список сохранён, но скачан не весь.
    pub(super) fn is_unfinished(&self, card: &Collection) -> bool {
        let (done, _, all) = self.list_counts(card);
        self.is_kept(&card.id) && done < all
    }

    pub(super) fn can_download_list(&self, id: &MediaId) -> bool {
        self.store().is_some() && matches!(id.kind, Kind::Album | Kind::Playlist)
    }

    /// Вышли из сервиса: его музыка на диске больше не нужна.
    pub(super) fn forget_downloads(&mut self, service: &str) {
        if let Some(store) = self.session.downloads(service) {
            store.clear();
        }
        self.prefs.kept.remove(service);
        self.loads.refreshed.remove(service);
        self.listens.forget(service);
        self.save_listens();
    }

    fn download(&mut self, wanted: Wanted) {
        let Some(store) = self.store() else { return };
        if !store.config().enabled {
            self.loads.prompt = Some(Prompt::Enable(Some(wanted)));
            return;
        }
        match wanted {
            Wanted::Track(track) => {
                store.add([track], Owner::Manual);
                self.refresh_downloads();
                self.toast_queued();
            }
            Wanted::List(card) => {
                let seq = self.request(|s, t| async move {
                    let result = collect(s, card.clone()).await;
                    Msg::ListSized(t, card, result)
                });
                self.loads.sizing = seq;
                if seq.is_none() {
                    return self.toast_error(Error::Offline);
                }
                let text = self.catalog.get("toast-download-sizing");
                self.toast(&text);
            }
        }
    }

    fn toast_queued(&mut self) {
        let key = if self.loads.view.config.paused { "toast-download-paused" } else { "toast-download-added" };
        let text = self.catalog.get(key);
        self.toast(&text);
    }

    pub(super) fn on_list_sized(&mut self, t: Ticket, card: Collection, result: Result<Vec<Track>>) {
        if !self.current_ticket(&t) || self.loads.sizing != Some(t.seq) {
            return;
        }
        self.loads.sizing = None;
        self.toast = None;
        let tracks = match result {
            Ok(tracks) => self.allowed(tracks),
            Err(error) => return self.toast_error(error),
        };
        if tracks.is_empty() {
            let text = self.catalog.get("toast-download-empty");
            return self.toast(&text);
        }
        let bytes = self.estimate(&tracks);
        self.loads.prompt = Some(Prompt::List { card, tracks, bytes });
    }

    /// Сколько ещё предстоит скачать, байты. Скорость потока берём по уже скачанному.
    fn estimate(&self, tracks: &[Track]) -> u64 {
        let done = self.loads.view.items.iter().filter(|i| i.status.state == State::Done);
        let (bytes, ms) = done.fold((0, 0), |(b, m), i| i.track.duration_ms.map_or((b, m), |d| (b + i.bytes, m + d)));
        let premium = matches!(self.active.as_deref().and_then(|id| self.auth.get(id)), Some(Auth::In { premium: Some(true), .. }));
        let rate = if ms > 600_000 {
            bytes as f64 / ms as f64
        } else if premium {
            32.0
        } else {
            17.0
        };
        let mut seen = HashSet::new();
        let left = tracks.iter().filter(|t| seen.insert(&t.id) && self.loads.shown.get(&t.id).is_none_or(|s| s.state != State::Done));
        (left.map(|t| t.duration_ms.unwrap_or(210_000)).sum::<u64>() as f64 * rate) as u64
    }

    fn drop_list(&mut self, card: &Collection) {
        if let Some(list) = self.prefs.kept.get_mut(&card.id.service) {
            list.retain(|c| c.id != card.id);
        }
        self.save();
        if let Some(store) = self.session.downloads(&card.id.service) {
            store.assign(&list_owner(card), Vec::new());
        }
        self.refresh_downloads();
        let text = self.catalog.get("toast-download-removed");
        self.toast(&text);
    }

    fn toggle_list(&mut self, card: Collection) {
        if !self.can_download_list(&card.id) {
            return;
        }
        if self.is_kept(&card.id) {
            self.refresh_downloads();
            let whole = !self.is_unfinished(&card);
            self.loads.prompt = Some(Prompt::Kept { card, whole });
        } else {
            self.download(Wanted::List(card));
        }
    }

    /// Докачать недостающее в сохранённом списке: и то, что не удалось, и то, что в нём появилось.
    fn finish_list(&mut self, store: &Store, card: Collection) {
        if !store.config().enabled {
            return self.download(Wanted::List(card));
        }
        store.configure(|c| c.paused = false);
        let owner = list_owner(&card);
        for item in store.view().items.iter().filter(|i| i.status.state == State::Failed && i.owners.contains(&owner)) {
            store.retry(Some(&item.track.id));
        }
        if let Some(service) = self.service() {
            let sink = self.sink.clone();
            self.runtime.spawn(async move {
                let result = collect(service, card.clone()).await;
                sink(Msg::ListRefreshed(card.id.service.clone(), card, result));
            });
        }
        self.refresh_downloads();
        self.toast_queued();
    }

    /// Плейлист изменили: скачанное должно ему соответствовать.
    pub(super) fn sync_kept(&mut self, card: &Collection) {
        if !self.is_kept(&card.id) || self.store().is_none() {
            return;
        }
        let Some(service) = self.service() else { return };
        let (sink, card) = (self.sink.clone(), card.clone());
        self.runtime.spawn(async move {
            let result = background(collect(service, card.clone())).await;
            sink(Msg::ListRefreshed(card.id.service.clone(), card, result));
        });
    }

    pub(super) fn act_downloads(&mut self, action: Action) {
        let Some(store) = self.store() else { return };
        match action {
            Action::MenuDownload => match self.menu.take().map(|m: MenuState| m.target) {
                Some(MenuTarget::Track(track)) => self.download(Wanted::Track(track)),
                Some(MenuTarget::Card { card, .. }) => self.toggle_list(card),
                None => {}
            },
            Action::MenuUndownload => {
                if let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take() {
                    store.remove(&track.id);
                    let text = self.catalog.get("toast-download-removed");
                    self.toast(&text);
                }
            }
            Action::MenuRetryDownload => {
                if let Some(MenuState { target: MenuTarget::Track(track), .. }) = self.menu.take() {
                    store.retry(Some(&track.id));
                }
            }
            Action::PageDownload => {
                let Some(state) = self.top().collection.as_deref() else { return };
                let card = match &state.page.load {
                    Load::Ready(page) => {
                        let mut card = Collection { id: state.card.id.clone(), ..page.info.clone() };
                        if card.artwork.0.is_empty() {
                            card.artwork = state.card.artwork.clone();
                        }
                        card
                    }
                    _ => state.card.clone(),
                };
                self.toggle_list(card);
            }
            Action::DownloadsToggle => {
                if store.config().enabled {
                    store.configure(|c| c.enabled = false);
                } else {
                    self.loads.prompt = Some(Prompt::Enable(None));
                }
            }
            Action::DownloadsPause => store.configure(|c| c.paused = !c.paused),
            Action::DownloadsRetry => store.retry(None),
            Action::DownloadsClear => self.clear_downloads(&store),
            Action::DownloadsAuto => {
                store.configure(|c| c.auto = !c.auto);
                self.sync_top();
            }
            Action::DownloadsCount(i) => {
                if let Some(&count) = usize::try_from(i).ok().and_then(|i| COUNTS.get(i)) {
                    store.configure(|c| c.auto_count = count);
                    self.sync_top();
                }
            }
            Action::DownloadsLimit(i) => {
                if let Some(&limit) = usize::try_from(i).ok().and_then(|i| LIMITS.get(i)) {
                    store.configure(|c| c.limit = limit);
                }
            }
            Action::DownloadsFolder => {
                if let Some(pick) = self.folder_picker.clone() {
                    let service = self.active.clone().unwrap_or_default();
                    let picked = pick();
                    self.spawn(async move { Msg::FolderPicked(service, picked.await) });
                }
            }
            Action::DownloadsFolderReset => self.relocate(store, None),
            Action::DownloadsAnswer(yes) => self.answer(&store, yes),
            Action::DownloadsDiscard => {
                if let Some(Prompt::Kept { card, .. }) = self.loads.prompt.take() {
                    self.drop_list(&card);
                }
            }
            _ => {}
        }
        self.refresh_downloads();
    }

    fn answer(&mut self, store: &Store, yes: bool) {
        let Some(prompt) = self.loads.prompt.take().filter(|_| yes) else { return };
        match prompt {
            Prompt::Enable(wanted) => {
                store.configure(|c| c.enabled = true);
                self.refresh_downloads();
                if let Some(wanted) = wanted {
                    self.download(wanted);
                }
                self.refresh_lists();
            }
            Prompt::List { card, tracks, .. } => {
                let kept = self.prefs.kept.entry(card.id.service.clone()).or_default();
                kept.retain(|c| c.id != card.id);
                kept.insert(0, card.clone());
                self.save();
                store.assign(&list_owner(&card), tracks);
                self.refresh_downloads();
                self.toast_queued();
            }
            Prompt::Kept { card, whole: true } => self.drop_list(&card),
            Prompt::Kept { card, whole: false } => self.finish_list(store, card),
        }
    }

    fn clear_downloads(&mut self, store: &Store) {
        if self.confirm.as_ref().is_none_or(|c| c.0 != CLEAR) {
            let seq = self.next_seq();
            self.confirm = Some((CLEAR.into(), seq));
            self.after(super::CONFIRM_TIME, Msg::ConfirmExpired(seq));
            return;
        }
        self.confirm = None;
        // Иначе списки тут же начали бы качаться заново.
        if let Some(service) = self.active.clone() {
            self.prefs.kept.remove(&service);
            self.save();
        }
        store.configure(|c| c.auto = false);
        store.clear();
    }

    pub(super) fn on_folder(&mut self, service: &str, folder: Option<PathBuf>) {
        if let (Some(store), Some(folder)) = (self.session.downloads(service).cloned(), folder) {
            self.relocate(store, Some(folder));
        }
    }

    fn relocate(&self, store: Arc<Store>, folder: Option<PathBuf>) {
        let sink = self.sink.clone();
        self.runtime.spawn_blocking(move || {
            let result = store.relocate(folder);
            if let Err(error) = &result {
                tracing::warn!("папка загрузок не сменилась: {error}");
            }
            sink(Msg::Relocated(result.is_ok()));
        });
    }

    pub(super) fn on_relocated(&mut self, ok: bool) {
        self.refresh_downloads();
        let text = self.catalog.get(if ok { "toast-download-folder" } else { "toast-download-folder-failed" });
        self.toast(&text);
    }

    pub(super) fn top_shelf(&self) -> Shelf {
        let service = self.active.as_deref().unwrap_or_default();
        Shelf { title: "@downloads-top".into(), items: Vec::new(), tracks: self.listens.top(service, 100, &self.prefs.blocklist) }
    }

    pub(super) fn downloads_model(&self) -> DownloadsModel {
        let view = &self.loads.view;
        if self.store().is_none() {
            return DownloadsModel::default();
        }
        let of = |state: State| view.items.iter().filter(|i| i.status.state == state).count();
        let (done, failed) = (of(State::Done), of(State::Failed));
        let waiting = of(State::Queued) + of(State::Active);
        let halt = match view.halt {
            _ if view.moving => Some("downloads-moving"),
            _ if waiting == 0 => None,
            _ if !view.config.enabled => Some("downloads-off"),
            _ if view.config.paused => Some("downloads-paused"),
            Some(Halt::Offline) => Some("downloads-halt-offline"),
            Some(Halt::RateLimited) => Some("downloads-halt-rate"),
            Some(Halt::SignedOut) => Some("downloads-halt-signed-out"),
            Some(Halt::Limit) => Some("downloads-halt-limit"),
            Some(Halt::DiskFull) => Some("downloads-halt-disk"),
            Some(Halt::Folder) => Some("downloads-halt-folder"),
            None => None,
        };
        let note = halt.map(|key| self.catalog.get(key)).unwrap_or_else(|| {
            if waiting > 0 {
                self.catalog.fmt("downloads-left", &[("count", &text::tracks(&self.catalog, waiting as u64))])
            } else {
                String::new()
            }
        });
        let limit = text::size(&self.catalog, view.config.limit);
        let (prompt_title, prompt_text, prompt_action) = self.prompt_model();
        DownloadsModel {
            available: true,
            tab: self.has_downloads_tab(),
            enabled: view.config.enabled,
            auto: view.config.auto,
            count: COUNTS.iter().position(|c| *c == view.config.auto_count).map_or(-1, |i| i as i32),
            limit: LIMITS.iter().position(|l| *l == view.config.limit).map_or(-1, |i| i as i32),
            limits: LIMITS.iter().map(|l| text::size(&self.catalog, *l)).collect(),
            paused: view.config.paused,
            waiting: waiting > 0,
            failed: failed > 0,
            any: !view.items.is_empty(),
            stuck: halt.is_some(),
            moving: view.moving,
            title: text::tracks(&self.catalog, done as u64),
            size: self.catalog.fmt("downloads-used", &[("used", &text::size(&self.catalog, view.used)), ("limit", &limit)]),
            used: (view.used as f64 / view.config.limit.max(1) as f64).min(1.0) as f32,
            note,
            folder: view.config.folder.as_ref().map(|f| f.display().to_string()).unwrap_or_default(),
            can_folder: self.folder_picker.is_some(),
            confirm_clear: self.confirm.as_ref().is_some_and(|c| c.0 == CLEAR),
            prompt: self.loads.prompt.is_some(),
            prompt_title,
            prompt_text,
            prompt_action,
            prompt_discard: matches!(self.loads.prompt, Some(Prompt::Kept { whole: false, .. })),
        }
    }

    fn prompt_model(&self) -> (String, String, String) {
        match &self.loads.prompt {
            None => Default::default(),
            Some(Prompt::Enable(_)) => (
                self.catalog.get("downloads-enable-title"),
                self.catalog.get("downloads-enable-text"),
                self.catalog.get("downloads-enable-action"),
            ),
            Some(Prompt::Kept { card, whole: true }) => (
                self.catalog.fmt("downloads-remove-title", &[("title", &card.title)]),
                self.catalog.get("downloads-remove-text"),
                self.catalog.get("downloads-remove-action"),
            ),
            Some(Prompt::Kept { card, whole: false }) => {
                let (done, failed, all) = self.list_counts(card);
                let (done, all) = (done.to_string(), all.to_string());
                let mut lines = vec![self.catalog.fmt("downloads-partial-text", &[("done", &done), ("all", &all)])];
                if failed > 0 {
                    lines.push(self.catalog.fmt("downloads-partial-failed", &[("count", &failed.to_string())]));
                }
                (
                    self.catalog.fmt("downloads-partial-title", &[("title", &card.title)]),
                    lines.join("\n"),
                    self.catalog.get("action-finish-download"),
                )
            }
            Some(Prompt::List { card, tracks, bytes }) => {
                let (count, size) = (text::tracks(&self.catalog, tracks.len() as u64), text::size(&self.catalog, *bytes));
                let free = self.loads.view.config.limit.saturating_sub(self.loads.view.used);
                let mut lines = vec![self.catalog.fmt("downloads-list-text", &[("count", &count), ("size", &size)])];
                if card.id.kind == Kind::Playlist {
                    lines.push(self.catalog.get("downloads-list-keeps"));
                }
                if *bytes > free {
                    lines.push(self.catalog.fmt("downloads-list-over", &[("free", &text::size(&self.catalog, free))]));
                }
                (
                    self.catalog.fmt("downloads-list-title", &[("title", &card.title)]),
                    lines.join("\n\n"),
                    self.catalog.get("action-download"),
                )
            }
        }
    }
}
