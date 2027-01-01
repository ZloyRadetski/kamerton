//! Выдуманный каталог с макетов.

use kamerton_core::{ArtistRef, Artwork, ArtworkSize, Collection, Kind, LyricLine, Lyrics, MediaId, Shelf, Track};

/// Название, исполнитель, длина в секундах, обложка.
const TRACKS: [(&str, &str, u64, &str); 9] = [
    ("Выше тона", "Ночная смена", 194, "fork"),
    ("Кислотный май", "Лимонад 95", 168, "lime"),
    ("Три волны", "Берег слышит", 221, "blue"),
    ("Сердце 220", "Ток", 160, "pink"),
    ("Семь полос", "Тише едешь", 245, "violet"),
    ("Полдень", "Южный двор", 202, "sun"),
    ("Без света", "Ночная смена", 182, "fork"),
    ("Берегом", "Берег слышит", 235, "blue"),
    ("Искра", "Ток", 178, "pink"),
];

const LYRICS: [&[&str]; 3] = [
    &[
        "Город гудит на одной струне",
        "Я настраиваю тишину",
        "Громче, пока дрожит стекло",
        "Выше тона, чем я могу",
        "Держи эту ноту, держи",
        "Пусть она рвётся наружу",
        "Мы звучим, когда всё молчит",
        "Выше тона, ещё на полтона",
        "И город поёт нам в ответ",
    ],
    &[
        "Зелёный свет на весь квартал",
        "Май начинается с баса",
        "Кто-то танцует на крыше",
        "Кто-то забыл, где живёт",
        "Кислотный май, не выключай",
        "Мы ещё не всё сказали",
        "Солнце встаёт слишком рано",
        "Дай нам ещё один круг",
        "Кислотный май, не выключай",
    ],
    &[
        "Первая смоет следы",
        "Вторая вернёт имена",
        "Третья накроет с головой",
        "И станет слышно до дна",
        "Дыши, пока держит вода",
        "Считай до трёх и ныряй",
        "Мы звук без берегов",
        "Три волны, и опять тишина",
        "Дыши, пока держит вода",
    ],
];

fn art(name: &str) -> Artwork {
    Artwork(vec![ArtworkSize { url: format!("demo:{name}"), width: 900 }])
}

fn artist_id(service: &str, name: &str) -> MediaId {
    MediaId::new(service, Kind::Artist, name)
}

pub fn track(service: &str, index: usize) -> Track {
    let (title, artist, seconds, cover) = TRACKS[index % TRACKS.len()];
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1_798_500_000, |d| d.as_secs() as i64);
    let days_ago = match index % 6 {
        0 => 0,
        1 => 1,
        2 => 3,
        3 => 12,
        4 => 45,
        _ => 180,
    };
    Track {
        id: MediaId::new(service, Kind::Track, format!("{index}")),
        title: title.into(),
        artists: vec![ArtistRef { name: artist.into(), id: Some(artist_id(service, artist)) }],
        album: Some("Выше тона".into()),
        album_id: Some(MediaId::new(service, Kind::Album, "Выше тона")),
        duration_ms: Some(seconds * 1000),
        added_at: Some(now - days_ago * 86_400),
        plays: (service == "ytmusic").then(|| format!("{} млн", 12 + (index * 7) % 90)),
        artwork: art(cover),
        url: Some(format!("https://example.org/{service}/{index}")),
    }
}

/// Длинный список для замера памяти: у каждого трека своя картинка.
pub fn long_list(service: &str, count: usize) -> Vec<Track> {
    (0..count)
        .map(|i| {
            let mut t = track(service, i);
            t.artwork = art(&format!("{}#{i}", TRACKS[i % TRACKS.len()].3));
            t
        })
        .collect()
}

/// Все треки, начиная с указанного.
pub fn tracks_from(service: &str, first: usize) -> Vec<Track> {
    (0..TRACKS.len()).map(|i| track(service, (first + i) % TRACKS.len())).collect()
}

/// Три месяца прослушиваний для вкладки «Статистика»: трек и сколько дней назад он звучал.
/// Случайности здесь нет: последовательность та же, что на макете, и снимки не меняются.
pub fn listening(service: &str) -> impl Iterator<Item = (Track, u32)> + '_ {
    /// Кого слушают чаще: номера треков, любимые повторяются.
    const TASTE: [usize; 16] = [0, 0, 0, 2, 2, 2, 1, 1, 4, 4, 3, 8, 5, 6, 7, 0];
    let mut seed = 7u32;
    (0..91u32).rev().flat_map(move |ago| {
        seed = (seed * 73 + 41) % 997;
        // Изредка тихий день, по «выходным» и в последний месяц слушают больше.
        let plays = if seed % 97 < 10 { 0 } else { 3 + seed % 13 + if ago % 7 < 2 { 7 } else { 0 } + u32::from(ago < 30) };
        let pick = seed;
        (0..plays).map(move |n| (with_album(track(service, TASTE[((pick + n * n + n * 5) % 16) as usize])), ago))
    })
}

/// На макетах у каждого исполнителя свой альбом.
fn with_album(track: Track) -> Track {
    let album = match track.artists.first().map(|a| a.name.as_str()) {
        Some("Ночная смена") => "Выше тона",
        Some("Берег слышит") => "Прилив",
        Some("Ток") => "Напряжение",
        Some("Лимонад 95") => "Май",
        Some("Тише едешь") => "Семь полос",
        _ => "Дворы",
    };
    let album_id = MediaId::new(&track.id.service, Kind::Album, album);
    Track { album: Some(album.into()), album_id: Some(album_id), ..track }
}

pub fn lyrics(track: &Track) -> Option<Lyrics> {
    let lines = LYRICS.get(track.id.raw.parse::<usize>().ok()?)?;
    let length = track.duration_ms?;
    Some(Lyrics {
        lines: lines
            .iter()
            .enumerate()
            .map(|(i, text)| LyricLine::timed((i as u64 * length).div_ceil(lines.len() as u64), *text))
            .collect(),
        source: "демо".into(),
    })
}

pub fn collection(service: &str, kind: Kind, title: &str, subtitle: &str, count: u32, cover: &str) -> Collection {
    Collection {
        id: MediaId::new(service, kind, title),
        title: title.into(),
        subtitle: subtitle.into(),
        track_count: (count > 0).then_some(count),
        artwork: art(cover),
        url: None,
    }
}

fn playlist(service: &str, title: &str, count: u32, cover: &str) -> Collection {
    collection(service, Kind::Playlist, title, "", count, cover)
}

pub fn home(service: &str) -> Vec<Shelf> {
    let items = if service == "spotify" {
        vec![
            collection(service, Kind::Playlist, "Ночью вслух", "30 треков, 1 ч 52 мин. Тише едешь, Ночная смена, Ток", 30, "violet"),
            playlist(service, "На репите", 24, "pink"),
            playlist(service, "Кислота", 18, "lime"),
            playlist(service, "Море рядом", 41, "blue"),
            playlist(service, "До рассвета", 33, "sun"),
        ]
    } else {
        vec![
            collection(service, Kind::Playlist, "До рассвета", "42 трека, 2 ч 31 мин. Южный двор, Берег слышит, Ток", 42, "sun"),
            playlist(service, "Живьём", 12, "fork"),
            playlist(service, "Волны", 27, "blue"),
            playlist(service, "Семь полос", 9, "violet"),
            playlist(service, "Ток", 36, "pink"),
        ]
    };
    vec![
        Shelf::collections("@shelf-recent", items),
        Shelf::tracks("@shelf-mix", tracks_from(service, 0).into_iter().take(5).collect()),
    ]
}

/// Полки треков разной длины: проверить раскладку.
pub fn track_shelves(service: &str) -> Vec<Shelf> {
    [1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 18]
        .iter()
        .map(|&n| Shelf::tracks(format!("{n}"), tracks_from(service, 0).into_iter().cycle().take(n).collect()))
        .collect()
}

pub fn playlists(service: &str) -> Vec<Collection> {
    let list: [(&str, u32, &str); 6] = if service == "spotify" {
        [
            ("Любимое", 9, "fork"),
            ("Дорога", 31, "blue"),
            ("Громко", 22, "pink"),
            ("Утро", 16, "sun"),
            ("Ночью вслух", 30, "violet"),
            ("Кислота", 18, "lime"),
        ]
    } else {
        [
            ("Понравилось", 9, "pink"),
            ("Каверы", 14, "violet"),
            ("Зелёный свет", 25, "lime"),
            ("Концерты", 12, "fork"),
            ("Волны", 27, "blue"),
            ("До рассвета", 42, "sun"),
        ]
    };
    list.iter().map(|&(title, count, cover)| playlist(service, title, count, cover)).collect()
}

pub fn albums(service: &str) -> Vec<Collection> {
    [
        ("Выше тона", "Ночная смена", "fork"),
        ("Три волны", "Берег слышит", "blue"),
        ("Полдень", "Южный двор", "sun"),
        ("Семь полос", "Тише едешь", "violet"),
    ]
    .iter()
    .map(|&(title, artist, cover)| collection(service, Kind::Album, title, artist, 0, cover))
    .collect()
}

pub fn artists(service: &str) -> Vec<Collection> {
    [
        ("Ночная смена", 2, "fork"),
        ("Берег слышит", 2, "blue"),
        ("Ток", 2, "pink"),
        ("Лимонад 95", 1, "lime"),
        ("Тише едешь", 1, "violet"),
        ("Южный двор", 1, "sun"),
    ]
    .iter()
    .map(|&(name, count, cover)| Collection { id: artist_id(service, name), ..collection(service, Kind::Artist, name, "", count, cover) })
    .collect()
}

pub fn artist_albums(service: &str, name: &str) -> Vec<Collection> {
    let album = |title: &str, year: &str, cover: &str| collection(service, Kind::Album, title, year, 0, cover);
    if name == "Ночная смена" {
        vec![album("Выше тона", "2026", "fork"), album("Без света", "2024", "violet"), album("Ночная", "2023", "sun")]
    } else {
        Vec::new()
    }
}

/// Загрузки во всех состояниях. Файлы пустые внутри, но нужного размера.
pub fn downloads(dir: &std::path::Path) -> std::sync::Arc<kamerton_core::downloads::Store> {
    use kamerton_core::downloads::{Outcome, Owner, Store};
    let store = Store::open(dir);
    store.configure(|c| c.enabled = true);
    store.set_ready(true);
    let add = |index: usize, percent: u64, outcome: Option<Outcome>| {
        let track = track(super::YTMUSIC, index);
        store.add([track], Owner::Manual);
        let Some(job) = store.claim() else { return };
        let len = track_bytes(&job.track);
        let got = len * percent / 100;
        if let Ok(file) = std::fs::File::create(&job.part) {
            let _ = file.set_len(got);
        }
        store.progress(&job.track.id, got, Some(len));
        if let Some(outcome) = outcome {
            store.release(&job.track.id, outcome, "audio/mp4", None);
        }
    };
    for index in [0, 2, 3, 5] {
        add(index, 100, Some(Outcome::Done));
    }
    add(6, 10, Some(Outcome::Failed));
    add(1, 42, None);
    store.add([track(super::YTMUSIC, 4)], Owner::Manual);
    store
}

fn track_bytes(track: &Track) -> u64 {
    track.duration_ms.unwrap_or(200_000) * 32
}
