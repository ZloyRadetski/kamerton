use super::*;
use crate::{Artwork, ArtworkSize, Kind};

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("kamerton-dl-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn track(raw: &str) -> Track {
    Track {
        id: MediaId::new("ytmusic", Kind::Track, raw),
        title: raw.into(),
        artists: vec![],
        album: None,
        album_id: None,
        duration_ms: Some(1000),
        added_at: None,
        plays: None,
        artwork: Artwork(vec![ArtworkSize { url: "http://x/album".into(), width: 60 }]),
        url: None,
    }
}

fn store(dir: &Dir) -> Arc<Store> {
    let store = Store::open(&dir.0);
    store.configure(|c| c.enabled = true);
    store.set_ready(true);
    store
}

/// Скачать всё, что стоит в очереди, по `len` байт.
fn finish(store: &Store, len: usize) {
    while let Some(job) = store.claim() {
        std::fs::write(&job.part, vec![1; len]).unwrap();
        if let Some((_, path)) = job.cover {
            std::fs::write(path, b"cover").unwrap();
        }
        store.progress(&job.track.id, len as u64, Some(len as u64));
        store.release(&job.track.id, Outcome::Done, "audio/mp4", None);
    }
}

#[test]
fn off_by_default_and_waits_for_login() {
    let dir = Dir::new("off");
    let store = Store::open(&dir.0);
    store.add([track("a")], Owner::Manual);
    assert!(store.claim().is_none());
    store.configure(|c| c.enabled = true);
    assert!(store.claim().is_none(), "без входа не качаем");
    store.set_ready(true);
    assert!(store.claim().is_some());
}

#[test]
fn finished_file_survives_restart_and_partial_is_never_ready() {
    let dir = Dir::new("restart");
    let first = store(&dir);
    first.add([track("a")], Owner::Manual);
    finish(&first, 10);
    first.add([track("b")], Owner::Manual);
    let job = first.claim().unwrap();
    std::fs::write(&job.part, [1; 4]).unwrap();
    assert_eq!(first.progress(&job.track.id, 4, Some(10)), Flow::Go);
    assert!(first.file(&job.track.id).is_none());
    first.flush(true);
    drop(first);

    let again = Store::open(&dir.0);
    let local = again.file(&track("a").id).unwrap();
    assert_eq!((local.len, local.mime.as_str(), local.duration_ms), (10, "audio/mp4", Some(1000)));
    assert_eq!(again.status(&track("b").id), Some(Status { state: State::Queued, percent: 40 }));
    again.set_ready(true);
    assert_eq!(again.claim().unwrap().len, Some(10), "докачиваем с того же места");
}

#[test]
fn damaged_file_is_downloaded_again() {
    let dir = Dir::new("damaged");
    let first = store(&dir);
    first.add([track("a"), track("b")], Owner::Manual);
    finish(&first, 10);
    let path = first.file(&track("a").id).unwrap().path;
    std::fs::write(&path, [1; 3]).unwrap();
    assert!(first.file(&track("a").id).is_none());
    first.flush(true);
    let again = store(&dir);
    assert_eq!(again.status(&track("a").id).unwrap().state, State::Queued);
    again.broken(&track("b").id);
    assert_eq!(again.status(&track("b").id).unwrap().state, State::Queued);
    finish(&again, 10);
    assert!(again.file(&track("a").id).is_some() && again.file(&track("b").id).is_some());
}

#[test]
fn owners_decide_what_stays() {
    let dir = Dir::new("owners");
    let store = store(&dir);
    store.add([track("mine")], Owner::Manual);
    store.assign(&Owner::Top, vec![track("mine"), track("top"), track("gone")]);
    finish(&store, 10);
    let gone = store.file(&track("gone").id).unwrap().path;
    store.assign(&Owner::Top, vec![track("top")]);
    assert!(store.file(&track("mine").id).is_some(), "скачанное вручную не удаляем");
    assert!(store.file(&track("top").id).is_some());
    assert!(!gone.exists());
    assert!(store.cover("http://x/album").is_some(), "обложка общая");
    // Удалённое руками автоматически не возвращается.
    store.remove(&track("top").id);
    store.assign(&Owner::Top, vec![track("top")]);
    assert!(store.status(&track("top").id).is_none());
    store.add([track("top")], Owner::Manual);
    assert!(store.status(&track("top").id).is_some());
    store.clear();
    assert!(store.is_empty() && store.cover("http://x/album").is_none());
    assert_eq!(std::fs::read_dir(dir.0.join("downloads/audio")).unwrap().count(), 0);
}

#[test]
fn renamed_list_keeps_its_files() {
    let dir = Dir::new("rename");
    let store = store(&dir);
    let [old, new] = ["old", "new"].map(|n| Owner::List(n.into()));
    store.assign(&old, vec![track("a")]);
    finish(&store, 10);
    store.rename_owner(&old, &new);
    store.assign(&old, Vec::new());
    assert!(store.file(&track("a").id).is_some(), "старое имя файл больше не держит");
    store.assign(&new, Vec::new());
    assert!(store.file(&track("a").id).is_none());
}

#[test]
fn limit_stops_new_downloads_and_keeps_files() {
    let dir = Dir::new("limit");
    let store = store(&dir);
    store.configure(|c| c.limit = 15);
    store.add([track("a"), track("b")], Owner::Manual);
    let job = store.claim().unwrap();
    std::fs::write(&job.part, [1; 10]).unwrap();
    assert_eq!(store.progress(&job.track.id, 10, Some(10)), Flow::Go);
    store.release(&job.track.id, Outcome::Done, "", None);
    let job = store.claim().unwrap();
    assert_eq!(store.progress(&job.track.id, 1, Some(10)), Flow::Stop);
    store.release(&job.track.id, Outcome::Again, "", None);
    assert_eq!(store.view().halt, Some(Halt::Limit));
    assert!(store.claim().is_none());
    assert!(store.file(&track("a").id).is_some());
    store.configure(|c| c.limit = 100);
    assert!(store.claim().is_some());
}

#[test]
fn removed_while_downloading() {
    let dir = Dir::new("cancel");
    let store = store(&dir);
    store.add([track("a")], Owner::Manual);
    let job = store.claim().unwrap();
    std::fs::write(&job.part, [1; 4]).unwrap();
    store.remove(&job.track.id);
    store.add([track("a")], Owner::Manual);
    assert!(store.claim().is_none(), "старая загрузка ещё пишет в этот файл");
    assert_eq!(store.progress(&job.track.id, 5, Some(10)), Flow::Stop);
    store.release(&job.track.id, Outcome::Again, "", None);
    assert!(store.claim().is_some());
    store.remove(&job.track.id);
    store.release(&job.track.id, Outcome::Again, "", None);
    assert!(!job.part.exists());
}

#[test]
fn playback_goes_first() {
    let dir = Dir::new("hold");
    let store = store(&dir);
    store.add([track("a"), track("b")], Owner::Manual);
    let job = store.claim().unwrap();
    store.hold(true);
    assert_eq!(store.progress(&job.track.id, 1, None), Flow::Wait);
    assert!(store.claim().is_none());
    store.hold(false);
    assert_eq!(store.progress(&job.track.id, 1, None), Flow::Wait, "буфер ещё наполняется");
}

#[test]
fn moves_with_files_and_survives_missing_disk() {
    let dir = Dir::new("move");
    let store = store(&dir);
    store.add([track("a")], Owner::Manual);
    finish(&store, 10);
    store.save_lyrics(&track("a").id, None);
    let old = store.file(&track("a").id).unwrap().path;
    let disk = dir.0.join("disk");
    std::fs::create_dir_all(&disk).unwrap();
    std::fs::write(disk.join("чужое.mp3"), b"x").unwrap();
    store.relocate(Some(disk.clone())).unwrap();
    let new = store.file(&track("a").id).unwrap().path;
    assert!(new.starts_with(&disk) && !old.exists());
    assert_eq!(store.lyrics(&track("a").id), Some(None));
    assert!(disk.join("чужое.mp3").exists());
    drop(store);

    let away = dir.0.join("away");
    std::fs::rename(&disk, &away).unwrap();
    std::fs::create_dir(&disk).unwrap();
    let store = Store::open(&dir.0);
    store.set_ready(true);
    assert_eq!(store.view().halt, Some(Halt::Folder));
    assert!(store.file(&track("a").id).is_none() && store.claim().is_none());
    assert_eq!(store.status(&track("a").id).unwrap().state, State::Done, "не качаем заново");
    std::fs::remove_dir(&disk).unwrap();
    std::fs::rename(&away, &disk).unwrap();
    store.claim();
    assert!(store.file(&track("a").id).is_some() && store.view().halt.is_none());
}
