//! Скачанные треки: указатель, файлы на диске и очередь загрузок. Сеть здесь не нужна —
//! качает плеер, а интерфейс только просит и смотрит.

use crate::{Lyrics, MediaId, Track};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub const GB: u64 = 1024 * 1024 * 1024;
/// Одновременных загрузок.
pub const PARALLEL: usize = 2;
/// После нехватки сети игре ждём ещё немного, чтобы буфер успел наполниться.
const HOLD_AFTER: Duration = Duration::from_secs(4);
const SAVE_EVERY: Duration = Duration::from_secs(1);
/// Наша папка внутри выбранной: чужие файлы рядом не трогаем.
const SUBFOLDER: &str = "kamerton-music";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    /// Своя папка. `None` — рядом с данными программы.
    pub folder: Option<PathBuf>,
    /// Сколько места можно занять, байты.
    pub limit: u64,
    /// Держать скачанными самые прослушиваемые треки.
    pub auto: bool,
    pub auto_count: u32,
    pub paused: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { enabled: false, folder: None, limit: 5 * GB, auto: false, auto_count: 50, paused: false }
    }
}

/// Зачем трек лежит на диске. Когда причин не осталось, файл удаляется.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Owner {
    Manual,
    Top,
    /// Скачанный альбом или плейлист.
    List(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Queued,
    #[serde(skip_deserializing)]
    Active,
    Done,
    Failed,
}

/// Почему загрузки стоят.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    Offline,
    RateLimited,
    SignedOut,
    /// Вышли за отведённое место.
    Limit,
    DiskFull,
    /// Папка недоступна, например диск не подключён.
    Folder,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    track: Track,
    owners: BTreeSet<Owner>,
    #[serde(default)]
    state: State,
    /// Полный размер файла, когда он известен.
    #[serde(default)]
    len: Option<u64>,
    #[serde(default)]
    mime: String,
    #[serde(default)]
    duration_ms: Option<u64>,
    /// Текст уже искали.
    #[serde(default)]
    lyrics: bool,
    #[serde(skip)]
    got: u64,
    /// Порядок добавления.
    #[serde(skip)]
    seq: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    config: Config,
    /// Что пользователь удалил сам: автоматически такое больше не качаем.
    skip: HashSet<MediaId>,
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    /// Сколько процентов уже есть.
    pub percent: u8,
}

/// Строка списка загрузок.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub track: Track,
    pub owners: BTreeSet<Owner>,
    pub status: Status,
    pub bytes: u64,
}

/// Снимок для интерфейса.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub config: Config,
    pub items: Vec<Item>,
    /// Занято на диске, байты.
    pub used: u64,
    pub halt: Option<Halt>,
    pub moving: bool,
}

/// Готовый файл.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    pub path: PathBuf,
    pub mime: String,
    pub len: u64,
    pub duration_ms: Option<u64>,
}

/// Задание загрузчику.
#[derive(Debug, Clone)]
pub struct Job {
    pub track: Track,
    /// Недокачанный файл.
    pub part: PathBuf,
    /// Полный размер, если он уже был известен.
    pub len: Option<u64>,
    pub cover: Option<(String, PathBuf)>,
}

/// Чем кончилась попытка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Продолжить позже с того же места.
    Again,
    Failed,
}

/// Что делать загрузчику с очередным куском.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Go,
    /// Сеть нужна играющему треку.
    Wait,
    Stop,
}

struct Inner {
    config: Config,
    skip: HashSet<MediaId>,
    entries: HashMap<MediaId, Entry>,
    next_seq: u64,
    /// Эти файлы сейчас пишет загрузчик, даже если запись уже удалили.
    busy: HashSet<MediaId>,
    halt: Option<(Halt, Option<Instant>)>,
    hold: (bool, Option<Instant>),
    moving: bool,
    dirty: bool,
    saved_at: Option<Instant>,
}

pub struct Store {
    data: PathBuf,
    inner: Mutex<Inner>,
    ready: AtomicBool,
    changed: watch::Sender<u64>,
}

fn hex(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

/// Регистр в номерах треков важен, а на некоторых дисках нет, поэтому имя — шестнадцатеричное.
fn name(id: &MediaId) -> String {
    format!("{}-{}", hex(&id.service), hex(&id.raw))
}

fn ours(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    stem.len() > 2 && stem.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Имя обложки: у треков одного альбома она общая. FNV-1a не меняется между сборками.
fn cover_name(url: &str) -> String {
    let hash = |seed: u64| url.bytes().fold(seed, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{:016x}{:016x}", hash(0xcbf2_9ce4_8422_2325), hash(0x9e37_79b9_7f4a_7c15))
}

fn cover_key(track: &Track) -> Option<&str> {
    track.artwork.0.first().map(|a| a.url.as_str())
}

/// Обложки такого размера хватает и плееру, и спискам.
const COVER: u32 = 544;

impl Inner {
    fn root(&self, data: &Path) -> PathBuf {
        match &self.config.folder {
            Some(folder) => folder.join(SUBFOLDER),
            None => data.join("downloads"),
        }
    }

    fn used(&self) -> u64 {
        self.entries.values().map(|e| if e.state == State::Done { e.len.unwrap_or(0) } else { e.got }).sum()
    }

    /// Папка на месте. Пустая точка подключения диска местом не считается.
    fn folder_ready(&self, data: &Path) -> bool {
        let root = self.root(data);
        if root.join("audio").is_dir() {
            return true;
        }
        let lost = self.config.folder.is_some() && self.entries.values().any(|e| e.state == State::Done);
        if lost || self.config.folder.as_ref().is_some_and(|f| !f.is_dir()) {
            return false;
        }
        ["audio", "covers", "lyrics"].iter().all(|d| std::fs::create_dir_all(root.join(d)).is_ok())
    }

    /// Убрать запись и её файлы. То, что сейчас пишется, удалит сам загрузчик.
    fn erase(&mut self, data: &Path, id: &MediaId) {
        let Some(entry) = self.entries.remove(id) else { return };
        self.dirty = true;
        let root = self.root(data);
        let name = name(id);
        let _ = std::fs::remove_file(root.join("audio").join(&name));
        if !self.busy.contains(id) {
            let _ = std::fs::remove_file(root.join("audio").join(format!("{name}.part")));
        }
        let _ = std::fs::remove_file(root.join("lyrics").join(format!("{name}.json")));
        if let Some(key) = cover_key(&entry.track)
            && !self.entries.values().any(|e| cover_key(&e.track) == Some(key))
        {
            let _ = std::fs::remove_file(root.join("covers").join(cover_name(key)));
        }
        // Место освободилось.
        if matches!(self.halt, Some((Halt::Limit | Halt::DiskFull, _))) {
            self.halt = None;
        }
    }

    /// Сверить указатель с диском.
    fn reconcile(&mut self, data: &Path) {
        let audio = self.root(data).join("audio");
        for (id, entry) in &mut self.entries {
            if self.busy.contains(id) {
                continue;
            }
            let path = audio.join(name(id));
            let size = std::fs::metadata(&path).ok().map(|m| m.len());
            if size.is_some() && size == entry.len {
                if entry.state != State::Done {
                    entry.state = State::Done;
                    self.dirty = true;
                }
                continue;
            }
            if size.is_some() {
                let _ = std::fs::remove_file(&path);
            }
            if entry.state == State::Done {
                entry.state = State::Queued;
                self.dirty = true;
            }
            entry.got = std::fs::metadata(audio.join(format!("{}.part", name(id)))).map_or(0, |m| m.len());
        }
    }

    /// Файлы с нашими именами, которых нет в указателе, — следы прерванных удалений.
    fn sweep(&self, data: &Path) {
        let known: HashSet<String> = self.entries.keys().chain(&self.busy).map(name).collect();
        let covers: HashSet<String> = self.entries.values().filter_map(|e| cover_key(&e.track)).map(cover_name).collect();
        for (dir, known) in [("audio", &known), ("lyrics", &known), ("covers", &covers)] {
            let Ok(files) = std::fs::read_dir(self.root(data).join(dir)) else { continue };
            for file in files.flatten() {
                let file_name = file.file_name();
                let Some(file_name) = file_name.to_str() else { continue };
                let stem = file_name.split('.').next().unwrap_or_default();
                if ours(file_name) && !known.contains(stem) {
                    let _ = std::fs::remove_file(file.path());
                }
            }
        }
    }

    fn insert(&mut self, track: Track, owner: Owner) {
        self.dirty = true;
        if let Some(entry) = self.entries.get_mut(&track.id) {
            entry.owners.insert(owner);
            if entry.state == State::Failed {
                entry.state = State::Queued;
            }
            return;
        }
        self.next_seq += 1;
        let id = track.id.clone();
        let entry = Entry {
            track,
            owners: BTreeSet::from([owner]),
            state: State::Queued,
            len: None,
            mime: String::new(),
            duration_ms: None,
            lyrics: false,
            got: 0,
            seq: self.next_seq,
        };
        self.entries.insert(id, entry);
    }

    fn halted(&mut self) -> Option<Halt> {
        if self.halt.is_some_and(|(_, until)| until.is_some_and(|u| u <= Instant::now())) {
            self.halt = None;
        }
        self.halt.map(|(h, _)| h)
    }

    fn held(&self) -> bool {
        self.hold.0 || self.hold.1.is_some_and(|until| until > Instant::now())
    }
}

impl Store {
    /// `data` — папка данных программы: там лежит указатель, а по умолчанию и музыка.
    pub fn open(data: &Path) -> Arc<Self> {
        let index = data.join("downloads.json");
        let mut lost = false;
        let saved: Saved = match std::fs::read(&index) {
            Err(_) => Saved::default(),
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "указатель загрузок повреждён, начинаем заново");
                let _ = std::fs::rename(&index, data.join("downloads.broken"));
                lost = true;
                Saved::default()
            }),
        };
        let mut inner = Inner {
            config: saved.config,
            skip: saved.skip,
            next_seq: saved.entries.len() as u64,
            entries: saved.entries.into_iter().zip(1..).map(|(e, seq)| (e.track.id.clone(), Entry { seq, ..e })).collect(),
            busy: HashSet::new(),
            halt: None,
            hold: (false, None),
            moving: false,
            dirty: false,
            saved_at: None,
        };
        if !inner.entries.is_empty() {
            if inner.folder_ready(data) {
                inner.reconcile(data);
                if !lost {
                    inner.sweep(data);
                }
            } else {
                inner.halt = Some((Halt::Folder, None));
            }
        }
        Arc::new(Self { data: data.into(), inner: Mutex::new(inner), ready: AtomicBool::new(false), changed: watch::Sender::new(0) })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Изменить и сообщить об этом.
    fn edit<T>(&self, change: impl FnOnce(&mut Inner) -> T) -> T {
        let result = change(&mut self.lock());
        self.changed.send_modify(|n| *n += 1);
        result
    }

    /// Срабатывает на каждое изменение, в том числе на ход загрузки.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn config(&self) -> Config {
        self.lock().config.clone()
    }

    /// Папку меняет `relocate`.
    pub fn configure(&self, change: impl FnOnce(&mut Config)) {
        self.edit(|inner| {
            let folder = inner.config.folder.clone();
            change(&mut inner.config);
            inner.config.folder = folder;
            inner.halt = inner.halt.filter(|(h, _)| *h == Halt::Folder);
            inner.dirty = true;
        });
        self.flush(true);
    }

    /// Вход в сервис поднят, можно качать.
    pub fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::Relaxed);
        self.edit(|inner| {
            if ready {
                inner.halt = inner.halt.filter(|(h, _)| *h != Halt::SignedOut);
            }
        });
    }

    /// Играющему треку не хватает сети: загрузки ждут.
    pub fn hold(&self, on: bool) {
        let mut inner = self.lock();
        if inner.hold.0 && !on {
            inner.hold.1 = Some(Instant::now() + HOLD_AFTER);
        }
        inner.hold.0 = on;
    }

    pub fn add(&self, tracks: impl IntoIterator<Item = Track>, owner: Owner) {
        self.edit(|inner| {
            for track in tracks {
                if owner == Owner::Manual {
                    inner.skip.remove(&track.id);
                } else if inner.skip.contains(&track.id) {
                    continue;
                }
                inner.insert(track, owner.clone());
            }
        });
        self.flush(false);
    }

    /// Удалить по просьбе пользователя. Сам по себе такой трек больше не скачается.
    pub fn remove(&self, id: &MediaId) {
        self.edit(|inner| {
            if inner.entries.get(id).is_some_and(|e| e.owners.iter().any(|o| *o != Owner::Manual)) {
                inner.skip.insert(id.clone());
            }
            inner.erase(&self.data, id);
        });
        self.flush(false);
    }

    /// Оставить у `owner` ровно эти треки: новые скачать, лишние отпустить.
    pub fn assign(&self, owner: &Owner, tracks: Vec<Track>) {
        self.edit(|inner| {
            let keep: HashSet<&MediaId> = tracks.iter().map(|t| &t.id).collect();
            let mut gone = Vec::new();
            for (id, entry) in &mut inner.entries {
                if !keep.contains(id) && entry.owners.remove(owner) {
                    inner.dirty = true;
                    if entry.owners.is_empty() {
                        gone.push(id.clone());
                    }
                }
            }
            for id in gone {
                inner.erase(&self.data, &id);
            }
            for track in tracks {
                let known = inner.entries.get(&track.id).is_some_and(|e| e.owners.contains(owner));
                if !known && !inner.skip.contains(&track.id) {
                    inner.insert(track, owner.clone());
                }
            }
        });
        self.flush(false);
    }

    /// Список сменил имя: его треки остаются на диске под новым.
    pub fn rename_owner(&self, from: &Owner, to: &Owner) {
        if !self.lock().entries.values().any(|e| e.owners.contains(from)) {
            return;
        }
        self.edit(|inner| {
            for entry in inner.entries.values_mut() {
                if entry.owners.remove(from) {
                    entry.owners.insert(to.clone());
                    inner.dirty = true;
                }
            }
        });
        self.flush(false);
    }

    /// Удалить всё: и музыку, и память о ней. Настройки остаются.
    pub fn clear(&self) {
        self.edit(|inner| {
            for id in inner.entries.keys().cloned().collect::<Vec<_>>() {
                inner.erase(&self.data, &id);
            }
            inner.sweep(&self.data);
            inner.skip.clear();
            inner.halt = None;
            inner.dirty = true;
        });
        self.flush(true);
    }

    /// Повторить неудачные. `None` — все.
    pub fn retry(&self, id: Option<&MediaId>) {
        self.edit(|inner| {
            for (key, entry) in &mut inner.entries {
                if entry.state == State::Failed && id.is_none_or(|id| id == key) {
                    entry.state = State::Queued;
                    inner.dirty = true;
                }
            }
            inner.halt = inner.halt.filter(|(h, _)| *h == Halt::Folder);
        });
        self.flush(false);
    }

    pub fn status(&self, id: &MediaId) -> Option<Status> {
        self.lock().entries.get(id).map(status)
    }

    pub fn is_empty(&self) -> bool {
        self.lock().entries.is_empty()
    }

    /// Нужно ли будить фонового загрузчика по таймеру (есть временная пауза, отложенная запись или очередь).
    pub fn needs_poll(&self) -> bool {
        let inner = self.lock();
        if inner.dirty {
            return true;
        }
        if !inner.config.enabled || inner.config.paused || inner.moving {
            return false;
        }
        let has_queued = inner.entries.values().any(|e| e.state == State::Queued);
        if !has_queued {
            return false;
        }
        inner.hold.1.is_some() || inner.halt.is_some_and(|(_, until)| until.is_some())
    }

    pub fn is_dirty(&self) -> bool {
        self.lock().dirty
    }

    pub fn view(&self) -> View {
        let mut inner = self.lock();
        let halt = inner.halted();
        let mut entries: Vec<&Entry> = inner.entries.values().collect();
        entries.sort_by_key(|e| e.seq);
        let items = entries
            .into_iter()
            .map(|e| Item {
                track: e.track.clone(),
                owners: e.owners.clone(),
                status: status(e),
                bytes: if e.state == State::Done { e.len.unwrap_or(0) } else { e.got },
            })
            .collect();
        View { config: inner.config.clone(), items, used: inner.used(), halt, moving: inner.moving }
    }

    /// Готовый файл трека, если он на месте и цел по размеру.
    pub fn file(&self, id: &MediaId) -> Option<Local> {
        let inner = self.lock();
        let entry = inner.entries.get(id).filter(|e| e.state == State::Done)?;
        let path = inner.root(&self.data).join("audio").join(name(id));
        let len = entry.len?;
        let local = Local { path, mime: entry.mime.clone(), len, duration_ms: entry.duration_ms };
        drop(inner);
        std::fs::metadata(&local.path).is_ok_and(|m| m.len() == len).then_some(local)
    }

    /// Файл не читается: выбросить и скачать ещё раз.
    pub fn broken(&self, id: &MediaId) {
        self.edit(|inner| {
            let audio = inner.root(&self.data).join("audio");
            // Диск отключили посреди игры: файл не виноват.
            if !audio.is_dir() {
                return;
            }
            let path = audio.join(name(id));
            if let Some(entry) = inner.entries.get_mut(id).filter(|e| e.state == State::Done) {
                let _ = std::fs::remove_file(path);
                (entry.state, entry.len, entry.got) = (State::Queued, None, 0);
                inner.dirty = true;
            }
        });
        self.flush(false);
    }

    /// Обложка на диске для этого набора картинок: ключ — адрес первой из них.
    pub fn cover(&self, url: &str) -> Option<PathBuf> {
        let inner = self.lock();
        if inner.entries.is_empty() {
            return None;
        }
        let path = inner.root(&self.data).join("covers").join(cover_name(url));
        drop(inner);
        path.is_file().then_some(path)
    }

    /// `None` — ещё не искали, `Some(None)` — текста нет.
    pub fn lyrics(&self, id: &MediaId) -> Option<Option<Lyrics>> {
        let inner = self.lock();
        inner.entries.get(id).filter(|e| e.lyrics)?;
        let path = inner.root(&self.data).join("lyrics").join(format!("{}.json", name(id)));
        drop(inner);
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    pub fn save_lyrics(&self, id: &MediaId, lyrics: Option<&Lyrics>) {
        self.edit(|inner| {
            if inner.moving {
                return;
            }
            let path = inner.root(&self.data).join("lyrics").join(format!("{}.json", name(id)));
            let Some(entry) = inner.entries.get_mut(id) else { return };
            let written = serde_json::to_vec(&lyrics).is_ok_and(|json| std::fs::write(path, json).is_ok());
            entry.lyrics = written;
            inner.dirty |= written;
        });
    }

    /// Скачанный трек, для которого ещё не искали текст.
    pub fn without_lyrics(&self, tried: &HashSet<MediaId>) -> Option<Track> {
        let inner = self.lock();
        let entry = inner.entries.values().filter(|e| e.state == State::Done && !e.lyrics && !tried.contains(&e.track.id));
        entry.min_by_key(|e| e.seq).map(|e| e.track.clone())
    }

    /// Взять следующий трек в работу. Закончить нужно `release`.
    pub fn claim(&self) -> Option<Job> {
        if !self.ready.load(Ordering::Relaxed) {
            return None;
        }
        let mut inner = self.lock();
        if !inner.config.enabled || inner.config.paused || inner.moving || inner.held() || inner.busy.len() >= PARALLEL {
            return None;
        }
        // Диск могли подключить обратно.
        if inner.halted() == Some(Halt::Folder) && inner.folder_ready(&self.data) {
            inner.halt = None;
            inner.reconcile(&self.data);
        }
        if inner.halt.is_some() {
            return None;
        }
        // Попросили сами — раньше автоматических.
        let next = inner.entries.values().filter(|e| e.state == State::Queued && !inner.busy.contains(&e.track.id));
        let id = next.min_by_key(|e| (!e.owners.contains(&Owner::Manual), e.seq)).map(|e| e.track.id.clone())?;
        let halt = if !inner.folder_ready(&self.data) {
            Some(Halt::Folder)
        } else if inner.used() >= inner.config.limit {
            Some(Halt::Limit)
        } else {
            None
        };
        if let Some(halt) = halt {
            inner.halt = Some((halt, None));
            drop(inner);
            self.edit(|_| ());
            return None;
        }
        let root = inner.root(&self.data);
        inner.busy.insert(id.clone());
        let entry = inner.entries.get_mut(&id)?;
        entry.state = State::Active;
        let cover = entry.track.artwork.best(COVER).zip(cover_key(&entry.track));
        let cover = cover.map(|(url, key)| (url.to_owned(), root.join("covers").join(cover_name(key)))).filter(|(_, p)| !p.is_file());
        let job = Job { track: entry.track.clone(), part: root.join("audio").join(format!("{}.part", name(&id))), len: entry.len, cover };
        drop(inner);
        self.edit(|_| ());
        Some(job)
    }

    /// Записано `got` байт из `len`.
    pub fn progress(&self, id: &MediaId, got: u64, len: Option<u64>) -> Flow {
        self.edit(|inner| {
            let stop = !inner.config.enabled || inner.config.paused || inner.moving || inner.halt.is_some();
            let limit = inner.config.limit;
            let used = inner.used();
            let held = inner.held();
            let Some(entry) = inner.entries.get_mut(id).filter(|e| e.state == State::Active) else { return Flow::Stop };
            if entry.len != len && len.is_some() {
                entry.len = len;
                inner.dirty = true;
                // Целиком не поместится — не начинаем.
                if used - entry.got + len.unwrap_or(0) > limit {
                    entry.got = got;
                    inner.halt = Some((Halt::Limit, None));
                    return Flow::Stop;
                }
            }
            entry.got = got;
            if stop {
                Flow::Stop
            } else if held {
                Flow::Wait
            } else {
                Flow::Go
            }
        })
    }

    /// Начать файл сначала: у сервиса он теперь другой.
    pub fn restart(&self, id: &MediaId) {
        self.edit(|inner| {
            if let Some(entry) = inner.entries.get_mut(id) {
                (entry.len, entry.got) = (None, 0);
                inner.dirty = true;
            }
        });
    }

    /// Закончить попытку. Для `Done` недокачанный файл уже полон и записан на диск.
    pub fn release(&self, id: &MediaId, outcome: Outcome, mime: &str, duration_ms: Option<u64>) {
        self.edit(|inner| {
            inner.busy.remove(id);
            let path = inner.root(&self.data).join("audio").join(name(id));
            let part = path.with_extension("part");
            let Some(entry) = inner.entries.get_mut(id) else {
                let _ = std::fs::remove_file(part);
                return;
            };
            inner.dirty = true;
            if entry.state != State::Active {
                // Трек удалили и добавили снова, пока старая загрузка останавливалась.
                entry.got = std::fs::metadata(&part).map_or(0, |m| m.len());
                return;
            }
            entry.state = match outcome {
                Outcome::Done => {
                    let whole = std::fs::metadata(&part).is_ok_and(|m| Some(m.len()) == entry.len);
                    if whole && std::fs::rename(&part, &path).is_ok() {
                        entry.mime = mime.into();
                        entry.duration_ms = duration_ms.or(entry.track.duration_ms);
                        State::Done
                    } else {
                        State::Failed
                    }
                }
                Outcome::Again => State::Queued,
                Outcome::Failed => State::Failed,
            };
        });
        self.flush(false);
    }

    /// Остановить все загрузки. Без `pause` ждём действия пользователя.
    pub fn halt(&self, reason: Halt, pause: Option<Duration>) {
        self.edit(|inner| inner.halt = Some((reason, pause.map(|p| Instant::now() + p))));
    }

    /// Сохранить указатель, если есть что. Без `now` — не чаще раза в секунду.
    pub fn flush(&self, now: bool) {
        let mut inner = self.lock();
        if !inner.dirty || !now && inner.saved_at.is_some_and(|at| at.elapsed() < SAVE_EVERY) {
            return;
        }
        let mut entries: Vec<&Entry> = inner.entries.values().collect();
        entries.sort_by_key(|e| e.seq);
        let saved = Saved {
            config: inner.config.clone(),
            skip: inner.skip.clone(),
            entries: entries
                .into_iter()
                .map(|e| Entry { state: if e.state == State::Active { State::Queued } else { e.state }, ..e.clone() })
                .collect(),
        };
        let write = || -> io::Result<()> {
            std::fs::create_dir_all(&self.data)?;
            let temp = self.data.join("downloads.json.new");
            std::fs::write(&temp, serde_json::to_vec(&saved)?)?;
            std::fs::rename(temp, self.data.join("downloads.json"))
        };
        inner.saved_at = Some(Instant::now());
        match write() {
            Ok(()) => inner.dirty = false,
            Err(error) => tracing::warn!("указатель загрузок не сохранён: {error}"),
        }
    }

    /// Переехать в другую папку вместе с файлами. Долго: звать вне потока интерфейса.
    /// Старое удаляется, только когда всё новое на месте.
    pub fn relocate(&self, folder: Option<PathBuf>) -> io::Result<()> {
        if self.lock().config.folder == folder {
            return Ok(());
        }
        if self.edit(|inner| std::mem::replace(&mut inner.moving, true)) {
            return Err(io::Error::other("переезд уже идёт"));
        }
        let result = self.relocate_inner(folder);
        self.edit(|inner| inner.moving = false);
        self.flush(true);
        result
    }

    fn relocate_inner(&self, folder: Option<PathBuf>) -> io::Result<()> {
        // Загрузчик замечает переезд на ближайшем куске.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.lock().busy.is_empty() {
            if Instant::now() > deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let old = self.lock().root(&self.data);
        let new = match &folder {
            Some(folder) => folder.join(SUBFOLDER),
            None => self.data.join("downloads"),
        };
        let mut copied = Vec::new();
        let copy = |copied: &mut Vec<(PathBuf, PathBuf)>| -> io::Result<()> {
            for dir in ["audio", "covers", "lyrics"] {
                std::fs::create_dir_all(new.join(dir))?;
                let Ok(files) = std::fs::read_dir(old.join(dir)) else { continue };
                for file in files {
                    let file = file?;
                    if !file.file_name().to_str().is_some_and(ours) {
                        continue;
                    }
                    let to = new.join(dir).join(file.file_name());
                    copied.push((file.path(), to.clone()));
                    std::fs::copy(file.path(), to)?;
                }
            }
            Ok(())
        };
        if let Err(error) = copy(&mut copied) {
            for (_, to) in copied {
                let _ = std::fs::remove_file(to);
            }
            return Err(error);
        }
        self.edit(|inner| {
            inner.config.folder = folder;
            inner.halt = None;
            inner.dirty = true;
            inner.reconcile(&self.data);
            // Пока копировали, что-то могли удалить.
            inner.sweep(&self.data);
        });
        self.flush(true);
        for (from, _) in copied {
            let _ = std::fs::remove_file(from);
        }
        for dir in ["audio", "covers", "lyrics", ""] {
            // Удаляется только пустая.
            let _ = std::fs::remove_dir(old.join(dir));
        }
        Ok(())
    }
}

fn status(entry: &Entry) -> Status {
    let percent = match (entry.state, entry.len) {
        (State::Done, _) => 100,
        (_, Some(len)) if len > 0 => (entry.got * 100 / len).min(99) as u8,
        _ => 0,
    };
    Status { state: entry.state, percent }
}

#[cfg(test)]
#[path = "downloads_tests.rs"]
mod tests;
