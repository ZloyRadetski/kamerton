//! Папка с файлами, которые не жалко потерять: сохранённые страницы и обложки.
//! Держится в заданном объёме, первым уходит то, что давно не открывали.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

/// Недописанные файлы: остаются, если программу прервали посреди записи.
const UNFINISHED: &str = "tmp";

struct Saved {
    size: u64,
    used: SystemTime,
}

#[derive(Default)]
struct Files {
    map: HashMap<String, Saved>,
    bytes: u64,
}

impl Files {
    fn add(&mut self, name: String, size: u64, used: SystemTime) {
        self.forget(&name);
        self.bytes += size;
        self.map.insert(name, Saved { size, used });
    }

    fn forget(&mut self, name: &str) {
        if let Some(old) = self.map.remove(name) {
            self.bytes -= old.size;
        }
    }
}

pub struct Folder {
    dir: PathBuf,
    limit: u64,
    /// Список файлов читается с диска при первом обращении.
    files: Mutex<Option<Files>>,
    next: AtomicU64,
}

impl Folder {
    pub fn new(dir: PathBuf, limit: u64) -> Self {
        Self { dir, limit, files: Mutex::new(None), next: AtomicU64::new(0) }
    }

    fn files(&self) -> MutexGuard<'_, Option<Files>> {
        let mut guard = self.files.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(self.scan());
        }
        guard
    }

    fn scan(&self) -> Files {
        let mut files = Files::default();
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let (Ok(meta), Ok(name)) = (entry.metadata(), entry.file_name().into_string()) else { continue };
            if !meta.is_file() {
                continue;
            }
            if name.ends_with(UNFINISHED) {
                let _ = fs::remove_file(entry.path());
            } else {
                files.add(name, meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
            }
        }
        files
    }

    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        let path = self.dir.join(name);
        {
            let mut files = self.files();
            files.as_mut()?.map.get_mut(name)?.used = SystemTime::now();
        }
        let bytes = fs::read(&path).ok()?;
        // Время файла помнит, когда его открывали: по нему выбираем лишние после перезапуска.
        if let Ok(file) = fs::File::options().append(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
        Some(bytes)
    }

    /// Место готового файла: его прочитают и без нас.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        let path = self.dir.join(name);
        self.files().as_mut()?.map.get_mut(name)?.used = SystemTime::now();
        let file = fs::File::options().append(true).open(&path).ok()?;
        let _ = file.set_modified(SystemTime::now());
        Some(path)
    }

    /// Записать файл целиком. `wanted` спрашиваем перед самой заменой: пока мы писали,
    /// данные могли устареть или их могли попросить удалить.
    pub fn write(&self, name: &str, bytes: &[u8], wanted: impl FnOnce() -> bool) {
        let size = bytes.len() as u64;
        if size > self.limit {
            // Не поместится, но и прежнюю версию оставлять нельзя.
            let mut files = self.files();
            if wanted() {
                self.delete(files.as_mut(), name);
            }
            return;
        }
        let temp = self.dir.join(format!("{}.{UNFINISHED}", self.next.fetch_add(1, Ordering::Relaxed)));
        // Сначала список: он убирает недописанные файлы прошлого запуска.
        drop(self.files());
        if self.make_dir().and_then(|()| fs::write(&temp, bytes)).is_err() {
            let _ = fs::remove_file(&temp);
            return;
        }
        let mut guard = self.files();
        let Some(files) = guard.as_mut() else { return };
        if !wanted() || fs::rename(&temp, self.dir.join(name)).is_err() {
            let _ = fs::remove_file(&temp);
            return;
        }
        files.add(name.to_owned(), size, SystemTime::now());
        if files.bytes > self.limit {
            self.shrink(files);
        }
    }

    /// Подготовить временный файл для потоковой записи, не держа данные целиком в памяти.
    pub fn prepare_temp(&self) -> std::io::Result<PathBuf> {
        drop(self.files());
        self.make_dir()?;
        Ok(self.dir.join(format!("{}.{UNFINISHED}", self.next.fetch_add(1, Ordering::Relaxed))))
    }

    /// Зафиксировать уже записанный временный файл под именем `name`.
    pub fn commit(&self, name: &str, temp: &Path, size: u64, wanted: impl FnOnce() -> bool) -> bool {
        if size > self.limit {
            let _ = fs::remove_file(temp);
            let mut files = self.files();
            if wanted() {
                self.delete(files.as_mut(), name);
            }
            return false;
        }
        let mut guard = self.files();
        let Some(files) = guard.as_mut() else {
            let _ = fs::remove_file(temp);
            return false;
        };
        if !wanted() || fs::rename(temp, self.dir.join(name)).is_err() {
            let _ = fs::remove_file(temp);
            return false;
        }
        files.add(name.to_owned(), size, SystemTime::now());
        if files.bytes > self.limit {
            self.shrink(files);
        }
        true
    }

    /// Освобождаем с запасом, чтобы не выбирать лишние файлы на каждой записи.
    fn shrink(&self, files: &mut Files) {
        let mut order: Vec<(SystemTime, String)> = files.map.iter().map(|(n, s)| (s.used, n.clone())).collect();
        order.sort();
        for (_, name) in order {
            if files.bytes <= self.limit / 10 * 9 || files.map.len() == 1 {
                break;
            }
            self.delete(Some(files), &name);
        }
    }

    fn delete(&self, files: Option<&mut Files>, name: &str) {
        let _ = fs::remove_file(self.dir.join(name));
        if let Some(files) = files {
            files.forget(name);
        }
    }

    pub fn remove_where(&self, gone: impl Fn(&str) -> bool) {
        let mut guard = self.files();
        let Some(files) = guard.as_mut() else { return };
        let names: Vec<String> = files.map.keys().filter(|n| gone(n)).cloned().collect();
        for name in names {
            self.delete(Some(files), &name);
        }
    }

    /// В папке видно, что человек слушает: другим пользователям компьютера её не показываем.
    fn make_dir(&self) -> std::io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.dir)
    }
}

/// Папка для проверок, своя у каждой; удаляется в конце.
#[cfg(test)]
pub struct Temp(pub PathBuf);

#[cfg(test)]
impl Temp {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("kamerton-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
}

#[cfg(test)]
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_to_the_limit_and_survives_restart() {
        let temp = Temp::new("disk-limit");
        let folder = Folder::new(temp.0.clone(), 100);
        for name in ["a", "b", "c"] {
            folder.write(name, &[1; 30], || true);
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert!(folder.read("a").is_some(), "«a» открывали последним");

        fs::write(temp.0.join("7.tmp"), [0; 50]).unwrap();
        let folder = Folder::new(temp.0.clone(), 100);
        folder.write("d", &[1; 30], || true);
        assert!(folder.read("b").is_none(), "дольше всех не открывали");
        assert!(folder.read("a").is_some() && folder.read("c").is_some() && folder.read("d").is_some());
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 3, "недописанное убрали");

        folder.write("d", &[1; 101], || true);
        assert!(folder.read("d").is_none(), "слишком большое не храним, прежнее тоже");
    }

    #[test]
    fn unwanted_write_leaves_nothing() {
        let temp = Temp::new("disk-unwanted");
        let folder = Folder::new(temp.0.clone(), 100);
        folder.write("a", &[1; 10], || false);
        assert!(folder.read("a").is_none());
        folder.write("a", &[1; 10], || true);
        folder.remove_where(|_| true);
        assert!(folder.read("a").is_none());
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 0);
    }
}
