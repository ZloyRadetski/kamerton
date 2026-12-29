//! Поток трека: качает, разбирает, декодирует и кладёт сэмплы в дорожку.

use crate::{
    http::{Cancel, Fail, Origin, Remote},
    mp4::Spliced,
    render::{Deck, DeckShared},
    resample::{Resampler, to_stereo},
};
use kamerton_core::{Error, Track, downloads::Local};
use rtrb::Producer;
use std::{
    fs::File,
    io,
    sync::{Arc, Mutex, atomic::Ordering::*},
    thread::{self, JoinHandle},
    time::Duration,
};
use symphonia::core::{
    codecs::audio::AudioDecoderOptions,
    errors::{Error as DecodeError, SeekErrorKind},
    formats::{FormatOptions, SeekMode, SeekTo, TrackType, probe::Hint},
    io::{MediaSource, MediaSourceStream},
    meta::MetadataOptions,
    units::Time,
};
use tokio::{runtime::Handle, sync::watch};

/// Декодированный звук впереди и запас перед стартом, в миллисекундах.
const RING_MS: usize = 2000;
const PREBUFFER_MS: usize = 200;
/// Столько битых пакетов подряд терпим в скачанном файле.
const BAD_PACKETS: usize = 20;

#[derive(Default)]
pub(crate) struct Info {
    pub duration_ms: Option<u64>,
    pub error: Option<Error>,
}

/// То, что движок держит о работающем потоке трека.
pub(crate) struct Pipe {
    pub track: Track,
    pub start_ms: u64,
    pub shared: Arc<DeckShared>,
    pub info: Arc<Mutex<Info>>,
    pub origin: Arc<Origin>,
    cancel: watch::Sender<bool>,
    thread: Option<JoinHandle<()>>,
}

impl Pipe {
    /// Запустить поток трека. Дорожку нужно отдать рендереру.
    pub fn spawn(track: Track, start_ms: u64, rate: u32, origin: Origin, io_handle: Handle) -> io::Result<(Pipe, Deck)> {
        let (deck, samples) = Deck::new(rate as usize * RING_MS / 1000, rate as usize * PREBUFFER_MS / 1000);
        let (cancel, cancelled) = watch::channel(false);
        let origin = Arc::new(origin);
        let info = Arc::new(Mutex::new(Info::default()));
        let job = Job {
            origin: origin.clone(),
            io: io_handle,
            cancel: Cancel(cancelled),
            shared: deck.shared.clone(),
            info: info.clone(),
            samples,
            rate,
            track_ms: track.duration_ms,
            reached: Duration::ZERO,
        };
        let thread = thread::Builder::new().name("player-decode".into()).spawn(move || job.run(start_ms))?;
        let pipe = Pipe { track, start_ms, shared: deck.shared.clone(), info, origin, cancel, thread: Some(thread) };
        Ok((pipe, deck))
    }

    /// Остановить поток, не дожидаясь его.
    pub fn cancel(mut self) -> Option<JoinHandle<()>> {
        let _ = self.cancel.send(true);
        let thread = self.thread.take();
        if let Some(t) = &thread {
            t.thread().unpark();
        }
        thread
    }
}

struct Job {
    origin: Arc<Origin>,
    io: Handle,
    cancel: Cancel,
    shared: Arc<DeckShared>,
    info: Arc<Mutex<Info>>,
    samples: Producer<f32>,
    rate: u32,
    track_ms: Option<u64>,
    /// До какого места уже разобрали.
    reached: Duration,
}

enum Stop {
    Cancelled,
    /// Файл по новому адресу другой: открыть заново с этого времени.
    Reopen(Duration),
    Failed(Error),
}

fn unsupported() -> Error {
    Error::Unavailable("формат не поддерживается".into())
}

impl Job {
    fn run(mut self, start_ms: u64) {
        let mut at = Duration::from_millis(start_ms);
        let mut reopened = 0;
        let done = loop {
            let local = self.origin.local();
            match self.decode(at, local.as_ref()) {
                Err(Stop::Cancelled) => break Err(Stop::Cancelled),
                Err(_) if local.is_some() => {
                    tracing::warn!("скачанный файл не читается, играем из сети");
                    self.origin.drop_local();
                    at = self.reached;
                }
                Err(Stop::Reopen(from)) if reopened < 2 => {
                    reopened += 1;
                    at = from;
                    self.origin.reset_len();
                }
                other => break other,
            }
        };
        match done {
            Ok(()) => self.shared.eof.store(true, Release),
            Err(Stop::Cancelled) => {}
            Err(stop) => {
                let error = match stop {
                    Stop::Failed(e) => e,
                    _ => Error::Unavailable("поток всё время меняется".into()),
                };
                self.info.lock().unwrap_or_else(|e| e.into_inner()).error = Some(error);
                self.shared.failed.store(true, Release);
            }
        }
    }

    /// Причина остановки: сеть важнее того, как её увидел разборщик.
    fn stop(&self, failed: &Mutex<Option<Fail>>, at: Duration, decode: Error) -> Stop {
        if self.cancel.is_set() {
            return Stop::Cancelled;
        }
        match failed.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(Fail::Changed) => Stop::Reopen(at),
            Some(Fail::Error(e)) => Stop::Failed(e),
            None => Stop::Failed(decode),
        }
    }

    /// Декодировать с момента `at` до конца.
    fn decode(&mut self, at: Duration, local: Option<&Local>) -> Result<(), Stop> {
        self.reached = at;
        let mut failed = Arc::default();
        let input = match local {
            Some(local) => {
                let file = File::open(&local.path).map_err(|_| self.stop(&failed, at, unsupported()))?;
                Source::Disk(file, local.len)
            }
            None => {
                let mut remote = Remote::new(self.origin.clone(), self.io.clone(), self.cancel.clone());
                failed = remote.failed.clone();
                remote.prime().map_err(|_| self.stop(&failed, at, unsupported()))?;
                Source::Net(remote)
            }
        };
        let (source, base) = if at.is_zero() {
            (Spliced::whole(input), Duration::ZERO)
        } else {
            Spliced::from(input, at).map_err(|_| self.stop(&failed, at, unsupported()))?
        };

        let (mime, known_ms) = match local {
            Some(local) => (Some(local.mime.clone()), local.duration_ms),
            None => self.origin.known().map_or((None, None), |s| (Some(s.mime), s.duration_ms)),
        };
        let mut hint = Hint::new();
        if let Some(mime) = mime.as_deref().and_then(|m| m.split(';').next()) {
            hint.mime_type(mime.trim());
        }
        let mss = MediaSourceStream::new(Box::new(source), Default::default());
        let mut format = symphonia::default::get_probe()
            .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
            .map_err(|_| self.stop(&failed, at, unsupported()))?;

        let track = format.default_track(TrackType::Audio).ok_or_else(|| self.stop(&failed, at, unsupported()))?;
        let track_id = track.id;
        let time_base = track.time_base.ok_or_else(|| Stop::Failed(unsupported()))?;
        let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or_else(|| Stop::Failed(unsupported()))?;
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|_| Stop::Failed(unsupported()))?;

        // Длительность: от сервиса, из файла, из описания трека.
        let from_file = track
            .duration
            .and_then(|d| time_base.calc_time(symphonia::core::units::Timestamp::new(i64::try_from(d.get()).ok()?)))
            .map(|t| t.as_millis() as u64)
            .filter(|&ms| ms > 0);
        let duration = known_ms.or(from_file).or(self.track_ms);
        self.info.lock().unwrap_or_else(|e| e.into_inner()).duration_ms = duration;

        let target = at.saturating_sub(base);
        if !target.is_zero() {
            let time = Time::try_from_secs_f64(target.as_secs_f64()).unwrap_or_default();
            match format.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(track_id) }) {
                Ok(_) => decoder.reset(),
                // Переход за конец — это конец трека.
                Err(DecodeError::SeekError(SeekErrorKind::OutOfRange)) => return Ok(()),
                Err(_) => {
                    return Err(self.stop(&failed, at, Error::Unavailable("переход не поддерживается".into())));
                }
            }
        }

        let mut resampler: Option<(u32, Resampler)> = None;
        let (mut raw, mut stereo, mut out) = (vec![], vec![], vec![]);
        let mut bad = 0;
        loop {
            if self.cancel.is_set() {
                return Err(Stop::Cancelled);
            }
            let packet = match format.next_packet() {
                Ok(Some(packet)) => packet,
                // Обрыв сети разборщик мог принять за конец.
                Ok(None) if failed.lock().unwrap_or_else(|e| e.into_inner()).is_none() => break,
                Err(DecodeError::IoError(e))
                    if e.kind() == io::ErrorKind::UnexpectedEof
                        && !self.cancel.is_set()
                        && failed.lock().unwrap_or_else(|e| e.into_inner()).is_none() =>
                {
                    break;
                }
                _ => {
                    return Err(self.stop(&failed, self.reached, Error::Unavailable("файл повреждён".into())));
                }
            };
            if packet.track_id != track_id {
                continue;
            }
            let buffer = match decoder.decode(&packet) {
                Ok(buffer) => buffer,
                // Один битый пакет пропускаем. Много подряд на диске — файл испорчен.
                Err(DecodeError::DecodeError(_) | DecodeError::IoError(_)) => {
                    bad += 1;
                    if local.is_some() && bad > BAD_PACKETS {
                        return Err(Stop::Failed(unsupported()));
                    }
                    continue;
                }
                Err(_) => return Err(Stop::Failed(unsupported())),
            };
            bad = 0;
            let spec = buffer.spec();
            let (rate, channels) = (spec.rate(), spec.channels().count());
            buffer.copy_to_vec_interleaved(&mut raw);
            let channels = channels.max(1);

            // Обрезка: служебные кадры кодера и всё, что раньше места перехода.
            let frames = raw.len() / channels;
            let to_frames = |ticks: u64| {
                let ts = symphonia::core::units::Timestamp::new(i64::try_from(ticks).unwrap_or(0));
                time_base.calc_time(ts).map_or(0, |t| (t.as_secs_f64() * f64::from(rate)).round() as usize)
            };
            let started = time_base.calc_time(packet.pts).map_or(0.0, |t| t.as_secs_f64()) + base.as_secs_f64();
            let early = ((at.as_secs_f64() - started).max(0.0) * f64::from(rate)).round() as usize;
            let from = early.max(to_frames(packet.trim_start.get())).min(frames);
            let to = frames.saturating_sub(to_frames(packet.trim_end.get())).max(from);
            self.reached = self.reached.max(Duration::from_secs_f64((started + frames as f64 / f64::from(rate)).max(0.0)));

            stereo.clear();
            to_stereo(&raw[from * channels..to * channels], channels, &mut stereo);
            if resampler.as_ref().is_none_or(|(r, _)| *r != rate) {
                resampler = Some((rate, Resampler::new(rate, self.rate)));
            }
            out.clear();
            if let Some((_, r)) = &mut resampler {
                r.process(&stereo, &mut out);
            }
            self.push(&out)?;
        }
        out.clear();
        if let Some((_, r)) = &mut resampler {
            r.flush(&mut out);
        }
        self.push(&out)
    }

    fn push(&mut self, mut data: &[f32]) -> Result<(), Stop> {
        // Пока очередь полна, просыпаемся всё реже: в ней секунды звука.
        let mut wait = Duration::from_millis(20);
        while !data.is_empty() {
            // Только целыми кадрами.
            let n = self.samples.slots().min(data.len()) & !1;
            if n == 0 {
                if self.cancel.is_set() {
                    return Err(Stop::Cancelled);
                }
                thread::park_timeout(wait);
                wait = (wait * 2).min(Duration::from_millis(320));
                continue;
            }
            let (now, rest) = data.split_at(n);
            if let Ok(chunk) = self.samples.write_chunk_uninit(n) {
                chunk.fill_from_iter(now.iter().copied());
                self.shared.produced.fetch_add(n as u64 / 2, Release);
            }
            data = rest;
            wait = Duration::from_millis(20);
        }
        Ok(())
    }
}

/// Источник для Symphonia: сеть или скачанный файл.
enum Source {
    Net(Remote),
    Disk(File, u64),
}

impl io::Read for Source {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Source::Net(remote) => remote.read(out),
            Source::Disk(file, _) => file.read(out),
        }
    }
}

impl io::Seek for Source {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        match self {
            Source::Net(remote) => remote.seek(to),
            Source::Disk(file, _) => file.seek(to),
        }
    }
}

impl MediaSource for Source {
    fn is_seekable(&self) -> bool {
        self.byte_len().is_some()
    }
    fn byte_len(&self) -> Option<u64> {
        match self {
            Source::Net(remote) => remote.len(),
            Source::Disk(_, len) => Some(*len),
        }
    }
}
