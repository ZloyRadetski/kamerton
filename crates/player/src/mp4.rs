//! Быстрый переход по фрагментированному mp4 (такой отдаёт YouTube).
//!
//! Symphonia ищет место, обходя все фрагменты подряд, а это по запросу на фрагмент.
//! Поэтому по таблице `sidx` вырезаем фрагменты до нужного: заголовок + хвост файла.

use std::{
    io::{self, Read, Seek, SeekFrom},
    time::Duration,
};
use symphonia::core::io::MediaSource;

const HEAD_LIMIT: u64 = 512 * 1024;

/// Источник с вырезанным куском: сначала `head` из памяти, дальше файл со сдвигом `skip`.
pub(crate) struct Spliced<S> {
    head: Vec<u8>,
    skip: u64,
    pos: u64,
    inner: S,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Вложенный блок по имени.
fn child<'a>(mut body: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    loop {
        let size = be32(body, 0)? as usize;
        if size < 8 || size > body.len() {
            return None;
        }
        if &body[4..8] == name {
            return Some(&body[8..size]);
        }
        body = &body[size..];
    }
}

/// Последний фрагмент, начинающийся не позже `target`: его место и время.
fn locate(sidx: &[u8], sidx_end: u64, target: Duration) -> Option<(u64, Duration)> {
    let version = *sidx.first()?;
    let timescale = u64::from(be32(sidx, 8)?).max(1);
    let (first, mut at) = if version == 0 { (u64::from(be32(sidx, 16)?), 20) } else { (be64(sidx, 20)?, 28) };
    let count = u16::from_be_bytes(sidx.get(at + 2..at + 4)?.try_into().ok()?);
    at += 4;
    let target = (target.as_secs_f64() * timescale as f64) as u64;
    let (mut offset, mut time) = (sidx_end.checked_add(first)?, 0u64);
    for _ in 0..count {
        let size = be32(sidx, at)?;
        // Ссылка на ещё одну таблицу: такие файлы не режем.
        if size & 0x8000_0000 != 0 {
            return None;
        }
        let duration = u64::from(be32(sidx, at + 4)?);
        if time + duration > target {
            break;
        }
        offset += u64::from(size);
        time += duration;
        at += 12;
    }
    Some((offset, Duration::from_secs_f64(time as f64 / timescale as f64)))
}

impl<S: Read + Seek> Spliced<S> {
    pub fn whole(inner: S) -> Self {
        Self { head: vec![], skip: 0, pos: 0, inner }
    }

    /// Подготовить переход к `target`. Вместе с источником возвращает время, с которого он начинается.
    pub fn from(mut inner: S, target: Duration) -> io::Result<(Self, Duration)> {
        let found = Self::scan(&mut inner, target)?;
        inner.seek(SeekFrom::Start(0))?;
        Ok(match found {
            Some((head, offset, start)) if offset > head.len() as u64 => {
                let skip = offset - head.len() as u64;
                (Self { head, skip, pos: 0, inner }, start)
            }
            _ => (Self::whole(inner), Duration::ZERO),
        })
    }

    /// Всё до первого `moof`, место нужного фрагмента и его время.
    fn scan(inner: &mut S, target: Duration) -> io::Result<Option<(Vec<u8>, u64, Duration)>> {
        inner.seek(SeekFrom::Start(0))?;
        let mut head = vec![];
        let mut fragment = None;
        loop {
            let at = head.len() as u64;
            let mut header = [0; 8];
            if inner.read_exact(&mut header).is_err() {
                return Ok(None);
            }
            let size = u64::from(be32(&header, 0).unwrap_or(0));
            let name = &header[4..8];
            if at == 0 && name != b"ftyp" {
                return Ok(None);
            }
            if name == b"moof" {
                let Some((offset, start)) = fragment else {
                    return Ok(None);
                };
                if !(8..=HEAD_LIMIT).contains(&size) {
                    return Ok(None);
                }
                // Абсолютные смещения внутри фрагмента вырезание сломало бы.
                let mut moof = vec![0; size as usize - 8];
                inner.read_exact(&mut moof)?;
                let flags = child(&moof, b"traf").and_then(|t| child(t, b"tfhd")).and_then(|t| be32(t, 0));
                return Ok(flags.filter(|f| f & 1 == 0).map(|_| (head, offset, start)));
            }
            if name == b"mdat" || !(8..=HEAD_LIMIT).contains(&size) || at + size > HEAD_LIMIT {
                return Ok(None);
            }
            let is_sidx = name == b"sidx";
            head.extend_from_slice(&header);
            head.resize((at + size) as usize, 0);
            inner.read_exact(&mut head[at as usize + 8..])?;
            if is_sidx && fragment.is_none() {
                fragment = locate(&head[at as usize + 8..], at + size, target);
            }
        }
    }
}

impl<S: Read + Seek> Read for Spliced<S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let head = self.head.len() as u64;
        let n = if self.pos < head {
            let from = self.pos as usize;
            let n = out.len().min(self.head.len() - from);
            out[..n].copy_from_slice(&self.head[from..from + n]);
            n
        } else {
            self.inner.seek(SeekFrom::Start(self.pos + self.skip))?;
            self.inner.read(out)?
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl<S: MediaSource> Seek for Spliced<S> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.byte_len().and_then(|len| len.checked_add_signed(d)),
        };
        self.pos = target.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

impl<S: MediaSource> MediaSource for Spliced<S> {
    fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }
    fn byte_len(&self) -> Option<u64> {
        self.inner.byte_len().map(|len| len - self.skip)
    }
}
