//! Движущаяся картинка на месте обложки: клип или анимированная обложка.
//! Звук играет движок, а картинка догоняет его: опоздавшие кадры пропускаем, ранние ждут.

#[cfg(target_os = "android")]
mod android;
#[cfg(not(target_os = "android"))]
mod ffmpeg;

#[cfg(target_os = "android")]
use android as backend;
#[cfg(not(target_os = "android"))]
use ffmpeg as backend;

use kamerton_core::Clip;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub type Frame = SharedPixelBuffer<Rgba8Pixel>;

/// Что показывать вместо неподвижной обложки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Moving {
    Clip(Clip),
    /// Короткий ролик по кругу, уже скачанный.
    Cover { file: PathBuf, side: u32, fps: u32 },
}

impl Moving {
    fn looped(&self) -> bool {
        matches!(self, Self::Cover { .. })
    }
}

/// Источник кадров платформы. `next` ждёт кадр не раньше `from` (мс) и возвращает его время; `None` — ролик кончился.
trait Frames {
    fn next(&mut self, from: u64) -> io::Result<Option<(u64, Frame)>>;
}

/// Чем останавливают чтение, которое застряло на сети.
#[derive(Default)]
struct Stop {
    stopped: AtomicBool,
    reader: backend::Interrupt,
}

impl Stop {
    fn is_set(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// Умеет ли это устройство показывать видео.
pub fn available() -> bool {
    backend::available()
}

/// Где сейчас звук: место в треке и идёт ли он. `None` — играет уже другой трек.
pub type Clock = Box<dyn FnMut() -> Option<(u64, bool)> + Send>;

pub enum Shown {
    Frame(Frame),
    /// На этом месте песни клип с ней расходится.
    Nothing,
    /// Показать не получилось.
    Failed,
}

/// Идущий показ. Бросили — остановился.
pub struct Show(Arc<Stop>);

impl Drop for Show {
    fn drop(&mut self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        self.0.reader.fire();
    }
}

/// `paint` получает кадры и возвращает `false`, если прошлый кадр ещё не показан.
pub fn start(moving: Arc<Moving>, clock: Clock, mut paint: impl FnMut(Shown) -> bool + Send + 'static) -> Option<Show> {
    let stop = Arc::new(Stop::default());
    let inner = stop.clone();
    std::thread::Builder::new()
        .name("video".into())
        .spawn(move || {
            let open = |at| backend::Reader::open(&moving, at, &inner.reader);
            if !run(&moving, clock, &inner, open, &mut paint) && !inner.is_set() {
                paint(Shown::Failed);
            }
        })
        .ok()?;
    Some(Show(stop))
}

/// Кадр опоздал настолько, что его уже не показываем.
const LATE: i64 = 80;
/// Отстали или убежали дальше — открываем заново с нужного места.
const TOO_LATE: i64 = 3000;
const TOO_EARLY: i64 = 1500;
/// Сколько раз подряд можно не дождаться ни одного кадра.
const TRIES: u32 = 4;
/// После такой паузы соединение не держим.
const LONG_PAUSE: Duration = Duration::from_secs(20);

/// Время картинки: у клипа — место в песне, у обложки — своё, оно идёт, только пока играет музыка.
struct Time<'a> {
    moving: &'a Moving,
    clock: Clock,
    own: f64,
    read: Instant,
}

enum Now {
    /// Место в ролике и идёт ли музыка.
    At(u64, bool),
    Gap,
    Over,
}

impl Time<'_> {
    fn now(&mut self) -> Now {
        let passed = std::mem::replace(&mut self.read, Instant::now());
        let Some((at, playing)) = (self.clock)() else { return Now::Over };
        match self.moving {
            Moving::Clip(clip) => clip.at(at).map_or(Now::Gap, |at| Now::At(at, playing)),
            Moving::Cover { .. } => {
                if playing {
                    self.own += passed.elapsed().as_secs_f64() * 1000.0;
                }
                Now::At(self.own as u64, playing)
            }
        }
    }
}

/// `false` — показать не получилось.
fn run<R: Frames>(
    moving: &Moving,
    clock: Clock,
    stop: &Stop,
    open: impl Fn(u64) -> io::Result<R>,
    paint: &mut dyn FnMut(Shown) -> bool,
) -> bool {
    let mut time = Time { moving, clock, own: 0.0, read: Instant::now() };
    let mut failures = 0;
    // Открытие занимает время: начинаем с места, где песня будет к первому кадру.
    let mut lead = 800;
    let mut hidden = false;
    'open: loop {
        if failures >= TRIES {
            return false;
        }
        if failures > 0 {
            std::thread::sleep(Duration::from_millis(500 << failures));
        }
        let at = loop {
            if stop.is_set() {
                return true;
            }
            match time.now() {
                Now::Over => return true,
                Now::At(at, true) => break at,
                Now::Gap => {
                    if !std::mem::replace(&mut hidden, true) {
                        paint(Shown::Nothing);
                    }
                }
                Now::At(_, false) => {}
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let opened = Instant::now();
        let first = if moving.looped() { 0 } else { at + lead };
        failures += 1;
        let Ok(mut frames) = open(first) else { continue };
        let mut from = first;
        let mut fresh = true;
        loop {
            let (due, frame) = match frames.next(from) {
                Ok(Some(next)) => next,
                Ok(None) if fresh => {
                    // Кадров здесь уже нет: песня длиннее клипа. Ждём, пока её не отмотают назад.
                    failures = 0;
                    if !wait_back(&mut time, stop, first) {
                        return true;
                    }
                    continue 'open;
                }
                Ok(None) => {
                    if !wait_back(&mut time, stop, from.saturating_sub(TOO_EARLY as u64)) {
                        return true;
                    }
                    continue 'open;
                }
                Err(_) if stop.is_set() => return true,
                Err(_) => continue 'open,
            };
            if std::mem::take(&mut fresh) {
                if moving.looped() {
                    time.own = due as f64;
                } else {
                    lead = (opened.elapsed().as_millis() as u64 + 150).clamp(300, 4000);
                }
            }
            let mut paused = Instant::now();
            loop {
                if stop.is_set() {
                    return true;
                }
                let (now, playing) = match time.now() {
                    Now::Over => return true,
                    Now::Gap => continue 'open,
                    Now::At(now, playing) => (now, playing),
                };
                let early = due as i64 - now as i64;
                if !(-TOO_LATE..=TOO_EARLY).contains(&early) {
                    // Перемотали. Если же просто не успеваем, кадра так и не будет, и попытки кончатся.
                    continue 'open;
                }
                if playing {
                    paused = Instant::now();
                } else if paused.elapsed() > LONG_PAUSE {
                    failures = 0;
                    continue 'open;
                }
                if early < -LATE {
                    from = now;
                    break;
                }
                if early <= 4 {
                    if paint(Shown::Frame(frame)) {
                        failures = 0;
                        hidden = false;
                    }
                    from = due + 1;
                    break;
                }
                let wait = if playing { early.min(30) as u64 } else { 50 };
                std::thread::sleep(Duration::from_millis(wait));
            }
        }
    }
}

/// Ролик кончился. `false` — ждать больше нечего.
fn wait_back(time: &mut Time, stop: &Stop, before: u64) -> bool {
    loop {
        if stop.is_set() {
            return false;
        }
        match time.now() {
            Now::Over => return false,
            Now::At(at, _) if at + 200 < before => return true,
            _ => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Плоскость яркости или цвета: байты, шаг строки и шаг точки.
#[cfg(any(target_os = "android", test))]
struct Plane<'a> {
    bytes: &'a [u8],
    row: usize,
    step: usize,
}

/// YUV 4:2:0 (BT.709, ограниченный диапазон) → RGBA. `false` — плоскости короче картинки.
#[cfg(any(target_os = "android", test))]
fn to_rgba(y: &Plane, u: &Plane, v: &Plane, width: usize, height: usize, out: &mut [u8]) -> bool {
    let fits = |p: &Plane, w: usize, h: usize| w > 0 && h > 0 && p.step > 0 && p.bytes.len() > (h - 1) * p.row + (w - 1) * p.step;
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    if !(fits(y, width, height) && y.step == 1 && fits(u, cw, ch) && fits(v, cw, ch) && out.len() == width * height * 4) {
        return false;
    }
    for (row, line) in out.chunks_exact_mut(width * 4).enumerate() {
        let luma = &y.bytes[row * y.row..][..width];
        let (cu, cv) = (&u.bytes[row / 2 * u.row..], &v.bytes[row / 2 * v.row..]);
        for (x, (pair, light)) in line.chunks_mut(8).zip(luma.chunks(2)).enumerate() {
            let (d, e) = (i32::from(cu[x * u.step]) - 128, i32::from(cv[x * v.step]) - 128);
            // Коэффициенты BT.709, умноженные на 1024.
            let (r, g, b) = (1836 * e, -218 * d - 546 * e, 2163 * d);
            for (pixel, &light) in pair.as_chunks_mut::<4>().0.iter_mut().zip(light) {
                let c = 1192 * (i32::from(light) - 16) + 512;
                *pixel = [
                    ((c + r) >> 10).clamp(0, 255) as u8,
                    ((c + g) >> 10).clamp(0, 255) as u8,
                    ((c + b) >> 10).clamp(0, 255) as u8,
                    255,
                ];
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use kamerton_core::Segment;
    use std::sync::Mutex;

    fn clip(segments: Vec<Segment>) -> Moving {
        Moving::Clip(Clip { url: String::new(), headers: Vec::new(), width: 2, height: 2, fps: 25, segments })
    }

    /// Ролик на 25 кадров в секунду, который отдаёт кадры сразу.
    struct Reel {
        at: u64,
        end: u64,
    }

    impl Frames for Reel {
        fn next(&mut self, from: u64) -> io::Result<Option<(u64, Frame)>> {
            self.at = self.at.max(from).next_multiple_of(40);
            if self.at >= self.end {
                return Ok(None);
            }
            Ok(Some((self.at, Frame::new(2, 2))))
        }
    }

    /// Показать ролик под песню, которая через `play` мс кончится, и собрать, что и когда нарисовано.
    fn watch(moving: &Moving, end: u64, play: u64, song: impl Fn(u64) -> (u64, bool) + Send + 'static) -> (bool, Vec<u64>, usize, usize) {
        let start = Instant::now();
        let clock: Clock = Box::new(move || {
            let passed = start.elapsed().as_millis() as u64;
            (passed < play).then(|| song(passed))
        });
        let opens = Mutex::new(0);
        let (mut frames, mut gaps) = (Vec::new(), 0);
        let open = |at| {
            *opens.lock().unwrap() += 1;
            Ok(Reel { at, end })
        };
        let done = run(moving, clock, &Stop::default(), open, &mut |shown| {
            match shown {
                Shown::Frame(_) => frames.push(start.elapsed().as_millis() as u64),
                _ => gaps += 1,
            }
            true
        });
        let opens = *opens.lock().unwrap();
        (done, frames, gaps, opens)
    }

    #[test]
    fn frames_follow_the_song() {
        let (done, frames, _, opens) = watch(&clip(vec![]), 60_000, 1800, |t| (t, true));
        assert!(done && opens == 1);
        // Первые 800 мс уходят на запас открытия, потом 25 кадров в секунду.
        assert!((15..=27).contains(&frames.len()), "{}", frames.len());
    }

    #[test]
    fn pause_holds_the_frame_and_seek_reopens() {
        let (_, frames, _, _) = watch(&clip(vec![]), 60_000, 1500, |t| (t.min(900), t < 900));
        assert!(frames.iter().all(|t| *t < 1000), "на паузе картинка стоит: {frames:?}");
        let (_, frames, _, opens) = watch(&clip(vec![]), 60_000, 2500, |t| (if t < 1000 { t } else { t + 20_000 }, true));
        assert_eq!(opens, 2);
        assert!(frames.iter().any(|t| *t > 1200));
    }

    #[test]
    fn clip_shorter_than_the_song_stops_quietly() {
        let (done, frames, _, opens) = watch(&clip(vec![]), 1200, 2000, |t| (t, true));
        assert!(done && opens == 1 && !frames.is_empty());
    }

    #[test]
    fn mismatched_part_of_the_song_shows_the_cover() {
        let part = Segment { track_ms: 0, clip_ms: 5000, length_ms: 1200 };
        let (_, frames, gaps, _) = watch(&clip(vec![part]), 60_000, 1800, |t| (t, true));
        assert_eq!(gaps, 1);
        assert!(!frames.is_empty() && frames.iter().all(|t| *t < 1300), "{frames:?}");
    }

    #[test]
    fn cover_keeps_its_own_time() {
        let cover = Moving::Cover { file: PathBuf::new(), side: 2, fps: 25 };
        // Песню отматывают, а ролик идёт дальше.
        let (_, frames, _, opens) = watch(&cover, 60_000, 1000, |t| (if t < 500 { t + 90_000 } else { t }, true));
        assert_eq!(opens, 1);
        assert!(frames.len() > 18, "{}", frames.len());
    }

    #[test]
    fn broken_source_gives_up() {
        let mut painted = 0;
        let clock: Clock = Box::new(|| Some((0, true)));
        let open = |_| Err::<Reel, _>(io::Error::other("нет сети"));
        assert!(!run(&clip(vec![]), clock, &Stop::default(), open, &mut |_| {
            painted += 1;
            true
        }));
        assert_eq!(painted, 0);
    }

    #[test]
    fn colors_survive_conversion() {
        let plane = |bytes, row, step| Plane { bytes, row, step };
        // Белый, чёрный и красный столбцы по две точки; цвет записан через точку, как у NV12.
        let y = [235, 235, 16, 16, 63, 63, 0, 235, 235, 16, 16, 63, 63, 0];
        let uv = [128, 128, 128, 128, 102, 240];
        let mut out = vec![0; 6 * 2 * 4];
        assert!(to_rgba(&plane(&y, 7, 1), &plane(&uv, 6, 2), &plane(&uv[1..], 6, 2), 6, 2, &mut out));
        let near = |a: &[u8], b: [u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 3);
        assert!(near(&out[0..4], [255, 255, 255, 255]) && near(&out[8..12], [0, 0, 0, 255]) && near(&out[16..20], [255, 0, 0, 255]), "{out:?}");
        assert!(!to_rgba(&plane(&y[..5], 7, 1), &plane(&uv, 6, 2), &plane(&uv, 6, 2), 6, 2, &mut out));
    }

    /// Настоящий клип с середины: `cargo test -p kamerton real_clip -- --ignored`.
    #[test]
    #[ignore = "ходит в YouTube, нужен ffmpeg"]
    fn plays_a_real_clip() {
        use kamerton_core::{Kind, MediaId, MemorySecrets, Service, Track};
        let track = Track {
            id: MediaId::new("ytmusic", Kind::Track, "kXYiU_JCYtU"),
            title: "Numb".into(),
            artists: Vec::new(),
            album: None,
            album_id: None,
            duration_ms: None,
            added_at: None,
            plays: None,
            artwork: Default::default(),
            url: None,
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let service = kamerton_ytmusic::YtMusic::new(Arc::new(MemorySecrets::default()), None).unwrap();
        let clip = runtime.block_on(service.clip(&track, 480)).unwrap().unwrap();
        let (tx, frames) = std::sync::mpsc::channel();
        let begun = Instant::now();
        let clock: Clock = Box::new(move || Some((60_000 + begun.elapsed().as_millis() as u64, true)));
        let show = start(Arc::new(Moving::Clip(clip)), clock, move |shown| {
            assert!(matches!(shown, Shown::Frame(_)), "клип не показался");
            tx.send(begun.elapsed()).is_ok()
        });
        std::thread::sleep(Duration::from_secs(12));
        drop(show);
        let times: Vec<_> = frames.try_iter().collect();
        println!("первый кадр через {:?}, всего {}", times.first(), times.len());
        assert!(times.len() > 150, "{}", times.len());
    }
}
