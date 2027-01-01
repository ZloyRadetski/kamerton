//! Обложки: грузятся по запросу видимого, декодируются под нужный размер,
//! лежат в LRU с жёстким лимитом по байтам. Из них же берётся цвет интерфейса.

use crate::{
    disk::Folder,
    ui::{AppWindow, Covers},
};
use kamerton_core::{Artwork, downloads::Store};
use slint::{Color, ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::Semaphore};

const CACHE_LIMIT: usize = 10 * 1024 * 1024;
/// Сколько скачанных обложек держим на диске.
const DISK_LIMIT: u64 = 160 * 1024 * 1024;
const DOWNLOAD_LIMIT: usize = 8 * 1024 * 1024;
/// Не удавшуюся обложку пробуем снова не раньше.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// Верхний предел сохранённых цветов обложек в памяти.
const COLORS_LIMIT: usize = 512;

/// Номера обложек: интерфейс держит число, а не список адресов.
#[derive(Default)]
pub struct Registry {
    ids: HashMap<String, i32>,
    arts: Vec<Artwork>,
    /// Где лежат обложки скачанных треков.
    stores: Vec<Arc<Store>>,
}

impl Registry {
    /// Ноль означает «обложки нет».
    pub fn id(&mut self, art: &Artwork) -> i32 {
        let Some(first) = art.0.first() else { return 0 };
        if let Some(id) = self.ids.get(&first.url) {
            return *id;
        }
        self.arts.push(art.clone());
        let id = self.arts.len() as i32;
        self.ids.insert(first.url.clone(), id);
        id
    }

    pub fn url(&self, id: i32, width: u32) -> Option<String> {
        let art = self.arts.get(usize::try_from(id).ok()?.checked_sub(1)?)?;
        // Скачанная обложка видна и без сети.
        let local = art.0.first().and_then(|first| self.stores.iter().find_map(|s| s.cover(&first.url)));
        local.map(|p| p.display().to_string()).or_else(|| art.best(width).map(str::to_owned))
    }

    pub fn add_store(&mut self, store: Arc<Store>) {
        self.stores.push(store);
    }
}

pub struct Lru<K, V> {
    map: HashMap<K, (V, usize, u64)>,
    bytes: usize,
    limit: usize,
    tick: u64,
}

impl<K: Hash + Eq + Clone, V> Lru<K, V> {
    pub fn new(limit: usize) -> Self {
        Self { map: HashMap::new(), bytes: 0, limit, tick: 0 }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(key).map(|e| {
            e.2 = tick;
            &e.0
        })
    }

    pub fn insert(&mut self, key: K, value: V, bytes: usize) {
        self.tick += 1;
        if let Some(old) = self.map.insert(key.clone(), (value, bytes, self.tick)) {
            self.bytes -= old.1;
        }
        self.bytes += bytes;
        while self.bytes > self.limit {
            let oldest = self.map.iter().filter(|(k, _)| **k != key).min_by_key(|(_, e)| e.2).map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            if let Some(e) = self.map.remove(&oldest) {
                self.bytes -= e.1;
            }
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.map.keys()
    }

    #[cfg(any(test, feature = "demo"))]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    /// Яркий цвет обложки для кнопки «играть» и полосы перемотки.
    pub accent: [u8; 3],
    /// Тёмный цвет фона обложки.
    pub tint: [u8; 3],
    /// Главный цвет обложки, притемнённый под белый текст: верх градиента за шапкой страницы.
    pub deep: [u8; 3],
}

pub struct Decoded {
    pub buffer: SharedPixelBuffer<Rgba8Pixel>,
    pub colors: Colors,
}

/// Размеры декодирования: близкие запросы делят одну копию.
pub fn bucket(px: u32) -> u32 {
    match px {
        0..=64 => 64,
        65..=128 => 128,
        129..=192 => 192,
        193..=256 => 256,
        257..=384 => 384,
        _ => px.min(1280).div_ceil(128) * 128,
    }
}

pub fn decode(bytes: &[u8], size: u32) -> Option<Decoded> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    let full = reader.decode().ok()?;
    let side = full.width().min(full.height());
    if side == 0 {
        return None;
    }
    let square = full.crop_imm((full.width() - side) / 2, (full.height() - side) / 2, side, side);
    let small = if side > size { square.resize_exact(size, size, image::imageops::FilterType::Triangle) } else { square };
    let rgba = small.to_rgba8();
    let colors = colors(&rgba);
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height());
    Some(Decoded { buffer, colors })
}

fn luminance([r, g, b]: [u8; 3]) -> f32 {
    let lin = |c: u8| {
        let c = c as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

pub fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Цвет по умолчанию, когда в обложке нет ничего яркого.
pub const DEFAULT_ACCENT: [u8; 3] = [0xff, 0x5a, 0x1f];
const PANEL: [u8; 3] = [0x1f, 0x1f, 0x1f];
/// Фон окна, как `Theme.bg`.
const BG: [u8; 3] = [0x11, 0x11, 0x11];
/// Верх шапки у обложки без яркого цвета.
const GREY: [u8; 3] = [0x4a, 0x4a, 0x4a];

fn colors(img: &image::RgbaImage) -> Colors {
    // Самый заметный насыщенный оттенок: корзины по тону с весом насыщенности и яркости.
    let mut bins = [[0f32; 4]; 36];
    let step = (img.width() / 64).max(1);
    for y in (0..img.height()).step_by(step as usize) {
        for x in (0..img.width()).step_by(step as usize) {
            let [r, g, b, _] = img.get_pixel(x, y).0.map(|c| c as f32);
            let max = r.max(g).max(b);
            let delta = max - r.min(g).min(b);
            if max < 90.0 || delta / max < 0.35 {
                continue;
            }
            let hue = if max == r {
                ((g - b) / delta).rem_euclid(6.0)
            } else if max == g {
                (b - r) / delta + 2.0
            } else {
                (r - g) / delta + 4.0
            };
            let weight = (delta / max) * (max / 255.0).powi(2);
            let bin = &mut bins[(hue * 6.0) as usize % 36];
            for (sum, v) in bin.iter_mut().zip([r, g, b, 1.0]) {
                *sum += v * weight;
            }
        }
    }
    let best = bins.iter().max_by(|a, b| a[3].total_cmp(&b[3])).copied().unwrap_or_default();
    let mut accent = if best[3] > 4.0 { [0, 1, 2].map(|i| (best[i] / best[3]).round() as u8) } else { DEFAULT_ACCENT };
    // Среднее по корзине тусклее самой обложки: доводим до полной яркости.
    let top = accent.into_iter().max().unwrap_or(0).max(1) as u16;
    accent = accent.map(|c| (c as u16 * 255 / top) as u8);
    // Светлим, пока чёрный значок на цвете и сам цвет на панели не станут читаться.
    for _ in 0..24 {
        if contrast(accent, [0, 0, 0]) >= 4.5 && contrast(accent, PANEL) >= 3.0 {
            break;
        }
        accent = accent.map(|c| c + ((255 - c) as f32 * 0.12).ceil() as u8);
    }

    let (w, h) = img.dimensions();
    let n = (w / 16).max(1);
    let mut sum = [0u32; 3];
    for (cx, cy) in [(0, 0), (w - n, 0), (0, h - n), (w - n, h - n)] {
        for y in cy..cy + n {
            for x in cx..cx + n {
                let p = img.get_pixel(x, y).0;
                for (s, v) in sum.iter_mut().zip([p[0], p[1], p[2]]) {
                    *s += v as u32;
                }
            }
        }
    }
    let mut tint = sum.map(|s| (s / (4 * n * n)) as u8);
    // Белый текст поверх должен читаться.
    for _ in 0..24 {
        if contrast(tint, [0xd6, 0xd6, 0xd6]) >= 7.0 {
            break;
        }
        tint = tint.map(|c| (c as f32 * 0.8) as u8);
    }
    let mut deep = if best[3] > 4.0 { accent } else { GREY };
    for _ in 0..24 {
        if contrast(deep, [255, 255, 255]) >= 5.5 {
            break;
        }
        deep = deep.map(|c| (c as f32 * 0.92) as u8);
    }
    Colors { accent, tint, deep }
}

pub fn color([r, g, b]: [u8; 3]) -> Color {
    Color::from_rgb_u8(r, g, b)
}

async fn fetch(client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    #[cfg(feature = "demo")]
    if let Some(name) = url.strip_prefix("demo:") {
        return crate::demo::art(name).map(<[u8]>::to_vec);
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        let mut response = client.get(url).send().await.ok()?.error_for_status().ok()?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > DOWNLOAD_LIMIT {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        return Some(body);
    }
    let path = url.strip_prefix("file://").unwrap_or(url);
    tokio::fs::read(path).await.ok()
}

/// Общий предел одновременных декодирований: ограничивает пиковое ОЗУ.
static DECODES: Semaphore = Semaphore::const_new(2);

/// Скачанные обложки на диске.
struct Saved {
    folder: Folder,
    /// Сколько раз папку очищали: скачанное до очистки уже не сохраняем.
    cleared: AtomicU64,
}

impl Saved {
    fn name(url: &str) -> Option<String> {
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return None;
        }
        let mut hasher = DefaultHasher::new();
        url.hash(&mut hasher);
        Some(format!("{:016x}", hasher.finish()))
    }

    fn clear(&self) {
        self.cleared.fetch_add(1, Ordering::SeqCst);
        self.folder.remove_where(|_| true);
    }
}

/// Обложка с диска, а если её там нет, из сети. Сохраняем только то, что открылось как картинка.
async fn load(client: &reqwest::Client, saved: Option<Arc<Saved>>, slots: Arc<Semaphore>, url: &str, size: u32) -> Option<Decoded> {
    let saved = saved.and_then(|s| Some((s, Saved::name(url)?)));
    if let Some((s, name)) = saved.clone() {
        // Чтение с диска не ждёт сети, но декодировать всё разом памяти не хватит.
        let _place = DECODES.acquire().await;
        let found = tokio::task::spawn_blocking(move || decode(&s.folder.read(&name)?, size)).await.ok().flatten();
        if found.is_some() {
            return found;
        }
    }
    let cleared = saved.as_ref().map(|(s, _)| s.cleared.load(Ordering::SeqCst));
    let _slot = slots.acquire_owned().await;
    let bytes = fetch(client, url).await?;
    let _place = DECODES.acquire().await;
    tokio::task::spawn_blocking(move || {
        let decoded = decode(&bytes, size)?;
        if let Some((s, name)) = saved {
            s.folder.write(&name, &bytes, || Some(s.cleared.load(Ordering::SeqCst)) == cleared);
        }
        Some(decoded)
    })
    .await
    .ok()
    .flatten()
}

type Key = (i32, u32);

struct Cache {
    images: Lru<Key, Image>,
    colors: HashMap<i32, Colors>,
    pending: HashSet<Key>,
    failed: HashMap<Key, Instant>,
    generation: i32,
    dropped: i32,
    visible: bool,
    registry: Arc<Mutex<Registry>>,
    runtime: Handle,
    client: reqwest::Client,
    slots: Arc<Semaphore>,
    saved: Option<Arc<Saved>>,
    ui: slint::Weak<AppWindow>,
    loaded: std::rc::Rc<dyn Fn(i32)>,
}

thread_local! {
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
}

impl Cache {
    fn request(&mut self, key: Key) {
        if !self.visible || self.pending.contains(&key) || self.failed.get(&key).is_some_and(|at| at.elapsed() < RETRY_AFTER) {
            return;
        }
        self.pending.insert(key);
        let (registry, client, slots, saved) = (self.registry.clone(), self.client.clone(), self.slots.clone(), self.saved.clone());
        self.runtime.spawn(async move {
            // Проверка локального файла (`Store::cover` -> stat) идёт в фоне, не блокируя поток UI.
            let url = tokio::task::spawn_blocking(move || registry.lock().unwrap_or_else(|e| e.into_inner()).url(key.0, key.1))
                .await
                .ok()
                .flatten();
            let decoded = match url {
                Some(url) => load(&client, saved, slots, &url, key.1).await,
                None => None,
            };
            let _ = slint::invoke_from_event_loop(move || finish(key, decoded));
        });
    }

    /// Картинка нужного размера или хоть какая-то, пока грузится нужная.
    fn image(&mut self, id: i32, size: u32) -> Image {
        if !self.visible {
            return Image::default();
        }
        if let Some(image) = self.images.get(&(id, size)) {
            return image.clone();
        }
        self.request((id, size));
        let other = self.images.keys().filter(|k| k.0 == id).max_by_key(|k| k.1).copied();
        other.and_then(|k| self.images.get(&k).cloned()).unwrap_or_default()
    }

    /// Нужный размер уже лежит в кэше или загрузка завершилась ошибкой.
    fn is_ready(&self, id: i32, size: u32) -> bool {
        if !self.visible {
            return false;
        }
        self.images.map.contains_key(&(id, size)) || self.failed.contains_key(&(id, size))
    }
}

/// Освободить декодированные обложки (например, когда окно спрятано в трей).
/// Пока окно скрыто, новые запросы не запускаются, а `Cover` обнуляет `root.img`.
pub fn drop_images() {
    CACHE.with_borrow_mut(|cache| {
        if let Some(cache) = cache.as_mut() {
            cache.visible = false;
            cache.images = Lru::new(CACHE_LIMIT);
            cache.pending.clear();
            cache.failed.retain(|_, at| at.elapsed() < RETRY_AFTER);
            cache.dropped = cache.dropped.wrapping_add(1);
            cache.generation = cache.generation.wrapping_add(1);
            if let Some(ui) = cache.ui.upgrade() {
                ui.global::<Covers>().set_dropped(cache.dropped);
                ui.global::<Covers>().set_generation(cache.generation);
            }
        }
    });
    crate::trim_heap();
}

/// Вернуть загрузку обложек при показе окна из трея или возврате из фона.
pub fn restore_images() {
    CACHE.with_borrow_mut(|cache| {
        if let Some(cache) = cache.as_mut()
            && !cache.visible
        {
            cache.visible = true;
            cache.dropped = cache.dropped.wrapping_add(1);
            cache.generation = cache.generation.wrapping_add(1);
            if let Some(ui) = cache.ui.upgrade() {
                ui.global::<Covers>().set_dropped(cache.dropped);
                ui.global::<Covers>().set_generation(cache.generation);
            }
        }
    });
}

fn finish(key: Key, decoded: Option<Decoded>) {
    let notify = CACHE.with_borrow_mut(|cache| {
        let cache = cache.as_mut()?;
        cache.pending.remove(&key);
        if !cache.visible {
            return None;
        }
        match decoded {
            Some(d) => {
                let bytes = d.buffer.as_bytes().len();
                if cache.colors.len() >= COLORS_LIMIT && !cache.colors.contains_key(&key.0) {
                    let keep: HashSet<i32> = cache.images.keys().map(|k| k.0).collect();
                    cache.colors.retain(|id, _| keep.contains(id));
                }
                cache.colors.insert(key.0, d.colors);
                // Альфа везде 255, поэтому premultiplied совпадает с обычным RGBA и отдаётся в Skia без копирования.
                cache.images.insert(key, Image::from_rgba8_premultiplied(d.buffer), bytes);
                cache.failed.remove(&key);
            }
            None => {
                if cache.failed.len() >= COLORS_LIMIT {
                    cache.failed.retain(|_, at| at.elapsed() < RETRY_AFTER);
                }
                cache.failed.insert(key, Instant::now());
                return None;
            }
        }
        cache.generation = cache.generation.wrapping_add(1);
        Some((cache.ui.clone(), cache.generation, cache.loaded.clone()))
    });
    // Свойства меняем, уже отпустив кэш: привязки снова придут за картинками.
    if let Some((ui, generation, loaded)) = notify
        && let Some(ui) = ui.upgrade()
    {
        ui.global::<Covers>().set_generation(generation);
        loaded(key.0);
    }
}

/// Удалить обложки с диска: по ним видно, что слушали в аккаунте, из которого вышли.
/// Чьи они, папка не знает, поэтому уходят все, остальные скачаются заново.
pub fn forget_saved() {
    CACHE.with_borrow(|c| {
        if let Some(saved) = c.as_ref().and_then(|c| c.saved.as_ref()) {
            saved.clear();
        }
    });
}

/// Подключить кэш к окну. `loaded` зовётся после каждой загрузки, `saved` — папка для скачанного.
pub fn install(ui: &AppWindow, registry: Arc<Mutex<Registry>>, runtime: Handle, saved: Option<PathBuf>, loaded: impl Fn(i32) + 'static) {
    let client = crate::shared_http().unwrap_or_else(|| {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        crate::http().timeout(Duration::from_secs(20)).build().unwrap_or_default()
    });
    CACHE.set(Some(Cache {
        images: Lru::new(CACHE_LIMIT),
        colors: HashMap::new(),
        pending: HashSet::new(),
        failed: HashMap::new(),
        generation: 0,
        dropped: 0,
        visible: true,
        registry,
        runtime,
        client,
        slots: Arc::new(Semaphore::new(3)),
        saved: saved.map(|dir| Arc::new(Saved { folder: Folder::new(dir, DISK_LIMIT), cleared: AtomicU64::new(0) })),
        ui: ui.as_weak(),
        loaded: std::rc::Rc::new(loaded),
    }));
    let weak = ui.as_weak();
    ui.global::<Covers>().on_get(move |id, width, _generation| {
        let scale = weak.upgrade().map_or(1.0, |ui| ui.window().scale_factor());
        let px = (width * scale).ceil() as u32;
        if id == 0 || px == 0 {
            return Image::default();
        }
        CACHE.with_borrow_mut(|c| c.as_mut().map(|c| c.image(id, bucket(px))).unwrap_or_default())
    });
    let weak_ready = ui.as_weak();
    ui.global::<Covers>().on_ready(move |id, width| {
        let scale = weak_ready.upgrade().map_or(1.0, |ui| ui.window().scale_factor());
        let px = (width * scale).ceil() as u32;
        if id == 0 || px == 0 {
            return true;
        }
        CACHE.with_borrow(|c| c.as_ref().is_some_and(|c| c.is_ready(id, bucket(px))))
    });
    ui.global::<Covers>().on_deep(|id, _generation| colors_of(id).map_or(color(BG), |c| color(c.deep)));
    ui.global::<Covers>().on_tint(|id, _generation| colors_of(id).map_or(color(PANEL), |c| color(c.tint)));
}

pub fn colors_of(id: i32) -> Option<Colors> {
    CACHE.with_borrow(|c| c.as_ref()?.colors.get(&id).copied())
}

/// Загрузить заранее: соседние треки и цвет текущего.
pub fn prefetch(id: i32, px: u32) {
    if id == 0 {
        return;
    }
    CACHE.with_borrow_mut(|c| {
        if let Some(c) = c.as_mut() {
            let size = bucket(px);
            if c.images.get(&(id, size)).is_none() {
                c.request((id, size));
            }
        }
    });
}

/// Сколько обложек ещё в пути и сколько занято.
#[cfg(feature = "demo")]
pub fn stats() -> (usize, usize) {
    CACHE.with_borrow(|c| c.as_ref().map_or((0, 0), |c| (c.pending.len(), c.images.bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_keeps_byte_limit_and_drops_oldest() {
        let mut lru = Lru::new(100);
        lru.insert(1, "a", 40);
        lru.insert(2, "b", 40);
        assert_eq!(lru.get(&1), Some(&"a"));
        lru.insert(3, "c", 40);
        assert!(lru.bytes() <= 100);
        assert!(lru.get(&2).is_none());
        assert!(lru.get(&1).is_some() && lru.get(&3).is_some());
    }

    #[test]
    fn accent_is_readable_for_any_art() {
        for pixel in [[0, 0, 0, 255], [255, 255, 255, 255], [10, 20, 200, 255], [200, 10, 10, 255], [90, 0, 120, 255], [250, 250, 0, 255]] {
            let c = colors(&image::RgbaImage::from_pixel(64, 64, image::Rgba(pixel)));
            assert!(contrast(c.accent, [0, 0, 0]) >= 4.5, "{pixel:?} → {:?}", c.accent);
            assert!(contrast(c.accent, PANEL) >= 3.0, "{pixel:?} → {:?}", c.accent);
            assert!(contrast(c.tint, [255, 255, 255]) >= 4.5, "{pixel:?} → {:?}", c.tint);
            assert!(contrast(c.deep, [255, 255, 255]) >= 5.5, "{pixel:?} → {:?}", c.deep);
        }
    }

    #[test]
    fn registry_reuses_ids() {
        let art = |u: &str| Artwork(vec![kamerton_core::ArtworkSize { url: u.into(), width: 100 }]);
        let mut r = Registry::default();
        assert_eq!(r.id(&Artwork::default()), 0);
        let a = r.id(&art("a"));
        assert_eq!(r.id(&art("a")), a);
        assert_ne!(r.id(&art("b")), a);
        assert_eq!(r.url(a, 50).as_deref(), Some("a"));
        assert_eq!(r.url(0, 50), None);
    }

    #[test]
    fn saved_cover_needs_no_network() {
        let temp = crate::disk::Temp::new("covers");
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let mut png = Vec::new();
        image::RgbImage::from_pixel(80, 80, image::Rgb([200, 40, 40]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cover", server.local_addr().unwrap());
        // Сервер отвечает ровно один раз.
        let answer = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut socket, _) = server.accept().unwrap();
            let _ = socket.read(&mut [0; 2048]).unwrap();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len()).unwrap();
            socket.write_all(&png).unwrap();
        });
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
        let saved = || Some(Arc::new(Saved { folder: Folder::new(temp.0.clone(), DISK_LIMIT), cleared: AtomicU64::new(0) }));
        let get = |s: Option<Arc<Saved>>| runtime.block_on(load(&client, s, Arc::new(Semaphore::new(1)), &url, 64)).is_some();
        assert!(get(saved()));
        answer.join().unwrap();
        let after_restart = saved();
        assert!(get(after_restart.clone()), "второй раз берём с диска");
        after_restart.as_ref().unwrap().clear();
        assert!(!get(after_restart), "после очистки пришлось бы идти в сеть");
    }
}
