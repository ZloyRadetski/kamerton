use crate::{MediaId, Track};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

/// Один и тот же трек может стоять в очереди дважды, поэтому у места свой номер.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    pub uid: u64,
    pub track: Track,
    /// Плейлист, альбом или исполнитель, откуда запустили. У добавленных вручную пусто.
    #[serde(default)]
    pub source: Option<MediaId>,
    /// Добавлено автопродолжением, а не выбрано пользователем.
    #[serde(default)]
    pub auto: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    items: Vec<QueueItem>,
    current: usize,
    next_uid: u64,
    pub repeat: Repeat,
    /// Порядок до перемешивания, есть только пока оно включено.
    original: Option<Vec<u64>>,
    /// Откуда запущен список: его остаток приходит позже.
    #[serde(default)]
    source: Option<MediaId>,
}

impl Queue {
    pub fn items(&self) -> &[QueueItem] {
        &self.items
    }
    pub fn current(&self) -> Option<&QueueItem> {
        self.items.get(self.current)
    }
    pub fn upcoming(&self) -> &[QueueItem] {
        self.items.get(self.current + 1..).unwrap_or_default()
    }
    pub fn shuffled(&self) -> bool {
        self.original.is_some()
    }

    fn wrap(&mut self, track: Track) -> QueueItem {
        self.next_uid += 1;
        QueueItem { uid: self.next_uid, track, source: None, auto: false }
    }

    /// Новая очередь, `start` становится текущим. Повтор и перемешивание сохраняются.
    pub fn replace(&mut self, tracks: Vec<Track>, start: usize, source: Option<MediaId>) {
        self.replace_with_auto(tracks, start, source, None);
    }

    /// То же, что `replace`, но треки начиная с индекса `auto_from` помечаются как рекомендации.
    pub fn replace_with_auto(&mut self, tracks: Vec<Track>, start: usize, source: Option<MediaId>, auto_from: Option<usize>) {
        let shuffle = self.shuffled();
        self.original = None;
        self.items = tracks
            .into_iter()
            .enumerate()
            .map(|(i, t)| QueueItem {
                source: source.clone(),
                auto: auto_from.is_some_and(|from| i >= from),
                ..self.wrap(t)
            })
            .collect();
        self.source = source;
        self.current = start.min(self.items.len().saturating_sub(1));
        if shuffle {
            self.set_shuffle(true);
        }
    }

    pub fn append(&mut self, track: Track) {
        let item = self.wrap(track);
        if let Some(o) = &mut self.original {
            o.push(item.uid);
        }
        self.items.push(item);
    }

    /// Дослать остаток списка, который играет. При перемешивании новые треки
    /// встают в случайные места, но не раньше уже подготовленного следующего.
    pub fn extend(&mut self, tracks: Vec<Track>) {
        let shuffled = self.shuffled();
        for track in tracks {
            self.append(track);
            let last = self.items.len() - 1;
            self.items[last].source = self.source.clone();
            let first = self.current + 2;
            if shuffled && first < last {
                self.items.swap(fastrand::usize(first..=last), last);
            }
        }
    }

    /// Добавить треки автопродолжения в конец очереди.
    pub fn extend_auto(&mut self, tracks: Vec<Track>) {
        for track in tracks {
            self.append(track);
            let last = self.items.len() - 1;
            self.items[last].auto = true;
        }
    }

    pub fn insert_next(&mut self, track: Track) {
        let item = self.wrap(track);
        if let Some(o) = &mut self.original {
            let at = self.items.get(self.current).and_then(|c| o.iter().position(|u| *u == c.uid)).map_or(o.len(), |i| i + 1);
            o.insert(at, item.uid);
        }
        let at = (self.current + 1).min(self.items.len());
        self.items.insert(at, item);
    }

    /// Убрать один из следующих треков. Текущий так не убрать.
    pub fn remove(&mut self, uid: u64) -> bool {
        let Some(i) = self.upcoming_index(uid) else {
            return false;
        };
        self.items.remove(i);
        if let Some(o) = &mut self.original {
            o.retain(|u| *u != uid);
        }
        true
    }

    /// Поставить следующий трек на место `to`, считая от нуля среди следующих.
    pub fn move_to(&mut self, uid: u64, to: usize) -> bool {
        let Some(i) = self.upcoming_index(uid) else {
            return false;
        };
        let item = self.items.remove(i);
        let at = (self.current + 1 + to).min(self.items.len());
        self.items.insert(at, item);
        i != at
    }

    pub fn clear_upcoming(&mut self) {
        self.items.truncate(self.current + 1);
        if let Some(o) = &mut self.original {
            o.retain(|u| self.items.iter().any(|i| i.uid == *u));
        }
    }

    pub fn jump(&mut self, uid: u64) -> bool {
        let found = self.items.iter().position(|i| i.uid == uid);
        if let Some(i) = found {
            self.current = i;
        }
        found.is_some()
    }

    fn upcoming_index(&self, uid: u64) -> Option<usize> {
        self.items.iter().position(|i| i.uid == uid).filter(|i| *i > self.current)
    }

    fn next_index(&self, auto: bool) -> Option<usize> {
        if self.items.is_empty() {
            None
        } else if auto && self.repeat == Repeat::One {
            Some(self.current)
        } else if self.current + 1 < self.items.len() {
            Some(self.current + 1)
        } else {
            (self.repeat != Repeat::Off).then_some(0)
        }
    }

    /// Что заиграет само после текущего.
    pub fn peek_next(&self) -> Option<&QueueItem> {
        self.next_index(true).map(|i| &self.items[i])
    }

    /// `auto`: трек доиграл сам, а не нажали «дальше».
    pub fn advance(&mut self, auto: bool) -> Option<&QueueItem> {
        self.current = self.next_index(auto)?;
        self.current()
    }

    pub fn back(&mut self) -> Option<&QueueItem> {
        if self.current == 0 {
            if self.repeat == Repeat::Off || self.items.is_empty() {
                return None;
            }
            self.current = self.items.len() - 1;
        } else {
            self.current -= 1;
        }
        self.current()
    }

    /// Мешаем только то, что впереди. При выключении возвращаем исходный порядок.
    pub fn set_shuffle(&mut self, on: bool) {
        match (on, self.original.take()) {
            (true, None) => {
                self.original = Some(self.items.iter().map(|i| i.uid).collect());
                // Непройденное до текущего тоже должно прозвучать: текущий ставим первым.
                if !self.items.is_empty() {
                    self.items.swap(0, self.current);
                    self.current = 0;
                    fastrand::shuffle(&mut self.items[1..]);
                }
            }
            (false, Some(order)) => {
                let uid = self.current().map(|c| c.uid);
                let rank = |u: u64| order.iter().position(|o| *o == u).unwrap_or(usize::MAX);
                self.items.sort_by_key(|i| rank(i.uid));
                self.current = self.items.iter().position(|i| Some(i.uid) == uid).unwrap_or(0);
            }
            (_, kept) => self.original = kept,
        }
    }

    /// Привести в порядок данные, прочитанные с диска.
    pub(crate) fn sanitize(&mut self) {
        self.current = self.current.min(self.items.len().saturating_sub(1));
        self.next_uid = self.next_uid.max(self.items.iter().map(|i| i.uid).max().unwrap_or(0));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{Artwork, Kind, MediaId};

    pub fn track(service: &str, n: usize) -> Track {
        Track {
            id: MediaId::new(service, Kind::Track, n.to_string()),
            title: format!("Трек {n}"),
            artists: vec![],
            album: None,
            album_id: None,
            duration_ms: Some(180_000),
            added_at: None,
            plays: None,
            artwork: Artwork::default(),
            url: None,
        }
    }
    fn queue(n: usize, start: usize) -> Queue {
        let mut q = Queue::default();
        q.replace((0..n).map(|i| track("a", i)).collect(), start, None);
        q
    }
    #[test]
    fn items_remember_their_source() {
        let list = MediaId::new("a", Kind::Playlist, "p");
        let mut q = Queue::default();
        q.replace(vec![track("a", 0)], 0, Some(list.clone()));
        q.insert_next(track("a", 1));
        q.extend(vec![track("a", 2)]);
        let sources: Vec<_> = q.items().iter().map(|i| i.source.clone()).collect();
        assert_eq!(sources, [Some(list.clone()), None, Some(list)]);
    }

    /// Очереди, сохранённые прошлыми версиями, должны открываться.
    #[test]
    fn old_saved_queue_opens() {
        let mut value = serde_json::to_value(queue(2, 1)).unwrap();
        value.as_object_mut().unwrap().remove("source");
        for item in value["items"].as_array_mut().unwrap() {
            item.as_object_mut().unwrap().remove("source");
        }
        assert_eq!(serde_json::from_value::<Queue>(value).unwrap(), queue(2, 1));
    }

    fn raws(q: &[QueueItem]) -> Vec<String> {
        q.iter().map(|i| i.track.id.raw.clone()).collect()
    }

    #[test]
    fn repeat_modes() {
        let mut q = queue(2, 1);
        assert!(q.peek_next().is_none());
        assert!(q.advance(true).is_none());
        q.repeat = Repeat::One;
        assert_eq!(q.peek_next().unwrap().track.id.raw, "1");
        assert_eq!(q.advance(false).unwrap().track.id.raw, "0");
        q.repeat = Repeat::All;
        assert_eq!(q.back().unwrap().track.id.raw, "1");
        assert_eq!(q.advance(true).unwrap().track.id.raw, "0");
    }

    #[test]
    fn extend_keeps_shuffle() {
        let mut q = queue(3, 0);
        q.set_shuffle(true);
        let next = q.peek_next().unwrap().uid;
        q.extend((3..40).map(|i| track("a", i)).collect());
        assert_eq!((q.items().len(), q.peek_next().unwrap().uid), (40, next));
        let ordered: Vec<_> = (0..40).map(|i| i.to_string()).collect();
        assert_ne!(raws(q.items()), ordered);
        q.set_shuffle(false);
        assert_eq!(raws(q.items()), ordered);
    }

    #[test]
    fn edit_upcoming_only() {
        let mut q = queue(4, 1);
        let uids: Vec<_> = q.items().iter().map(|i| i.uid).collect();
        assert!(!q.remove(uids[0]) && !q.remove(uids[1]));
        assert!(q.move_to(uids[3], 0));
        assert_eq!(raws(q.upcoming()), ["3", "2"]);
        assert!(q.remove(uids[2]));
        q.insert_next(track("a", 9));
        assert_eq!(raws(q.upcoming()), ["9", "3"]);
        q.clear_upcoming();
        assert!(q.upcoming().is_empty());
        assert_eq!(q.current().unwrap().track.id.raw, "1");
    }

    #[test]
    fn shuffle_keeps_everything_and_restores() {
        let mut q = queue(30, 7);
        q.set_shuffle(true);
        assert_eq!(q.current().unwrap().track.id.raw, "7");
        assert_eq!(q.upcoming().len(), 29);
        q.insert_next(track("a", 100));
        q.append(track("a", 101));
        q.set_shuffle(false);
        let got = raws(q.items());
        let mut want: Vec<_> = (0..30).map(|i| i.to_string()).collect();
        want.insert(8, "100".into());
        want.push("101".into());
        assert_eq!(got, want);
        assert_eq!(q.current().unwrap().track.id.raw, "7");
    }

    #[test]
    fn empty_is_safe() {
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.set_shuffle(false);
        q.clear_upcoming();
        q.repeat = Repeat::All;
        assert!(q.advance(true).is_none() && q.back().is_none() && q.current().is_none());
        q.append(track("a", 1));
        assert_eq!(q.current().unwrap().track.id.raw, "1");
    }

    #[test]
    fn replace_with_auto_marks_recommended_tracks_and_keeps_flag_on_advance() {
        let mut q = Queue::default();
        q.replace_with_auto(vec![track("a", 0), track("a", 1), track("a", 2)], 0, None, Some(1));
        assert!(!q.current().unwrap().auto, "исходный seed-трек не помечается");
        assert!(q.upcoming().iter().all(|i| i.auto), "радио-треки помечены как auto");

        q.advance(false);
        assert!(q.current().unwrap().auto, "при переходе к радио-треку флаг auto сохраняется");
    }
}
