//! Кадры от `ffmpeg`, который стоит почти в любой системе. Нет его — обложки остаются неподвижными.

use super::{Frame, Frames, Moving};
use std::{
    io::{self, Read},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    sync::{Mutex, OnceLock},
};

/// Больше на обложке не разглядеть, а копировать каждый кадр приходится целиком.
const WIDEST: u32 = 1280;
/// Без деления на куски YouTube отдаёт видео в темпе показа.
const PART: &str = "2000000";

const PROGRAM: &str = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

pub fn available() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| std::env::var_os("PATH").is_some_and(|dirs| std::env::split_paths(&dirs).any(|d| d.join(PROGRAM).is_file())))
}

/// Процесс, который надо убить, чтобы чтение не висело.
#[derive(Default)]
pub struct Interrupt(Mutex<(bool, Option<Child>)>);

impl Interrupt {
    pub fn fire(&self) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.0 = true;
        end(slot.1.take());
    }

    fn put(&self, child: Option<Child>) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        end(slot.1.take());
        if slot.0 { end(child) } else { slot.1 = child }
    }
}

fn end(child: Option<Child>) {
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

pub struct Reader<'a> {
    out: ChildStdout,
    interrupt: &'a Interrupt,
    size: (u32, u32),
    fps: u32,
    start: u64,
    count: u64,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        self.interrupt.put(None);
    }
}

fn even(value: u32) -> u32 {
    (value / 2 * 2).max(2)
}

fn arguments(moving: &Moving, at: u64) -> (Vec<String>, (u32, u32), u32) {
    let mut args: Vec<String> = ["-v", "error", "-nostdin", "-threads", "2"].map(String::from).to_vec();
    let mut add = |list: &[&str]| args.extend(list.iter().map(|s| (*s).to_owned()));
    let (width, height, fps) = match moving {
        Moving::Clip(clip) => {
            let headers: String = clip.headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
            // `httpproxy` — для системы, где в сеть ходят через прокси.
            add(&["-protocol_whitelist", "https,http,httpproxy,tls,tcp", "-rw_timeout", "15000000"]);
            add(&["-request_size", PART, "-multiple_requests", "1", "-reconnect", "1", "-reconnect_delay_max", "4"]);
            add(&["-headers", &headers, "-ss", &format!("{:.3}", at as f64 / 1000.0), "-i", &clip.url]);
            (clip.width, clip.height, clip.fps)
        }
        Moving::Cover { file, side, fps } => {
            add(&["-protocol_whitelist", "file", "-stream_loop", "-1", "-i", &file_url(file)]);
            (*side, *side, *fps)
        }
    };
    let widest = width.max(height);
    let fit = |v: u32| even(if widest > WIDEST { (u64::from(v) * u64::from(WIDEST) / u64::from(widest)) as u32 } else { v });
    let size = (fit(width), fit(height));
    let fps = fps.clamp(1, 30);
    // Ровный шаг кадров: время каждого считаем по номеру.
    let filter = format!("fps={fps},scale={}:{}", size.0, size.1);
    add(&["-an", "-sn", "-vf", &filter, "-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"]);
    (args, size, fps)
}

fn file_url(file: &Path) -> String {
    format!("file:{}", file.display())
}

impl<'a> Reader<'a> {
    pub fn open(moving: &Moving, at: u64, interrupt: &'a Interrupt) -> io::Result<Self> {
        let (args, size, fps) = arguments(moving, at);
        let mut command = Command::new(PROGRAM);
        command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        let mut child = command.spawn()?;
        let out = child.stdout.take();
        interrupt.put(Some(child));
        let out = out.ok_or_else(|| io::Error::other("нет вывода ffmpeg"))?;
        Ok(Self { out, interrupt, size, fps, start: at, count: 0 })
    }

    fn finished_well(&self) -> bool {
        let mut slot = self.interrupt.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.1.as_mut().and_then(|c| c.wait().ok()).is_some_and(|s| s.success())
    }
}

impl Frames for Reader<'_> {
    fn next(&mut self, from: u64) -> io::Result<Option<(u64, Frame)>> {
        let mut frame = Frame::new(self.size.0, self.size.1);
        loop {
            if let Err(error) = self.out.read_exact(frame.make_mut_bytes()) {
                let ended = error.kind() == io::ErrorKind::UnexpectedEof && self.finished_well();
                return if ended { Ok(None) } else { Err(error) };
            }
            let at = self.start + self.count * 1000 / u64::from(self.fps);
            self.count += 1;
            if at >= from {
                return Ok(Some((at, frame)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Настоящий ffmpeg: ролик с меняющимся цветом, по кругу и с пропуском кадров.
    #[test]
    fn reads_and_loops_a_real_file() {
        if !available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("kamerton-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ролик.mp4");
        let made = Command::new(PROGRAM)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=red:s=64x64:r=20:d=0.5", "-f", "lavfi", "-i", "color=blue:s=64x64:r=20:d=0.5"])
            .args(["-filter_complex", "[0][1]concat=n=2", "-pix_fmt", "yuv420p"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(made.success());
        let interrupt = Interrupt::default();
        let mut reader = Reader::open(&Moving::Cover { file, side: 64, fps: 20 }, 0, &interrupt).unwrap();
        let mut color = |from| {
            let (at, frame) = reader.next(from).unwrap().unwrap();
            assert_eq!((frame.width(), at), (64, from));
            let pixel = frame.as_slice()[64 * 32 + 32];
            if pixel.r > 200 { 'R' } else if pixel.b > 200 { 'B' } else { '?' }
        };
        assert_eq!([color(0), color(700), color(1200), color(1700)], ['R', 'B', 'R', 'B']);
        interrupt.fire();
        while reader.next(0).is_ok_and(|f| f.is_some()) {}
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn large_clip_is_shrunk() {
        let clip = kamerton_core::Clip { url: "u".into(), headers: vec![], width: 1920, height: 804, fps: 60, segments: vec![] };
        let (args, size, fps) = arguments(&Moving::Clip(clip), 1500);
        assert_eq!((size, fps), ((1280, 536), 30));
        assert!(args.windows(2).any(|a| a == ["-ss", "1.500"]));
        assert!(args.iter().any(|a| a.contains("httpproxy")), "через прокси клип тоже идёт");
    }
}
