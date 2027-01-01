//! Форматирование чисел, времени и дат с учётом языка.

use crate::i18n::{Catalog, Locale};

pub fn tracks(cat: &Catalog, n: u64) -> String {
    cat.count("count-tracks", n)
}

pub fn albums(cat: &Catalog, n: u64) -> String {
    cat.count("count-albums", n)
}

/// Место на диске: «187 МБ», «1,2 ГБ».
pub fn size(cat: &Catalog, bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MB;
    if mb < 1000.0 {
        return cat.fmt("size-mb", &[("n", &format!("{}", mb.ceil()))]);
    }
    let gb = format!("{:.1}", mb / 1024.0);
    let gb = gb.strip_suffix(".0").unwrap_or(&gb);
    let gb = if cat.locale() == Locale::Ru { gb.replace('.', ",") } else { gb.to_owned() };
    cat.fmt("size-gb", &[("n", &gb)])
}

/// Время трека: «3:14», «1:02:05».
pub fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Дата добавления: «сегодня» / «today», «3 дня назад» / «3 days ago», «12 мар. 2026» / «12 Mar 2026».
pub fn added_date(cat: &Catalog, ts: i64, now: i64) -> String {
    let day = ts.div_euclid(86_400);
    let today = now.div_euclid(86_400);
    let diff = today - day;
    if diff == 0 {
        return cat.get("date-today");
    }
    if diff == 1 {
        return cat.get("date-yesterday");
    }
    if (2..=6).contains(&diff) {
        return cat.count("date-days-ago", diff as u64);
    }
    let (y, m, d) = civil_from_days(day);
    format!("{d} {} {y}", month(cat, m))
}

/// День без года по номеру от 1970-01-01: «12 мар.» / «12 Mar».
pub fn day_month(cat: &Catalog, day: u32) -> String {
    let (_, m, d) = civil_from_days(day.into());
    format!("{d} {}", month(cat, m))
}

/// «6 мар. – 12 мар.».
pub fn day_range(cat: &Catalog, from: u32, to: u32) -> String {
    format!("{} – {}", day_month(cat, from), day_month(cat, to))
}

/// День недели по номеру дня от 1970-01-01: «пт» / «Fri».
pub fn weekday(cat: &Catalog, day: u32) -> &'static str {
    const RU: [&str; 7] = ["пн", "вт", "ср", "чт", "пт", "сб", "вс"];
    const EN: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let names = match cat.locale() {
        Locale::Ru => RU,
        Locale::En => EN,
    };
    // 1970-01-01 был четвергом.
    names[(day as usize + 3) % 7]
}

fn month(cat: &Catalog, month: i64) -> &'static str {
    const RU: [&str; 12] = ["янв.", "фев.", "мар.", "апр.", "мая", "июн.", "июл.", "авг.", "сен.", "окт.", "ноя.", "дек."];
    const EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let names = match cat.locale() {
        Locale::Ru => RU,
        Locale::En => EN,
    };
    names.get((month - 1) as usize).copied().unwrap_or("")
}

/// Формула Howard Hinnant: (год, месяц 1..=12, день 1..=31) из дней с 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_and_english_plurals() {
        let ru = Catalog::new(Locale::Ru);
        let got: Vec<String> = [1, 2, 5, 11, 12, 21, 22, 25, 111].into_iter().map(|n| tracks(&ru, n)).collect();
        assert_eq!(got, ["1 трек", "2 трека", "5 треков", "11 треков", "12 треков", "21 трек", "22 трека", "25 треков", "111 треков"]);
        let en = Catalog::new(Locale::En);
        assert_eq!(tracks(&en, 1), "1 track");
        assert_eq!(tracks(&en, 2), "2 tracks");
    }

    #[test]
    fn size_formats() {
        let (ru, en) = (Catalog::new(Locale::Ru), Catalog::new(Locale::En));
        assert_eq!(size(&ru, 0), "0 МБ");
        assert_eq!(size(&ru, 187 * 1024 * 1024), "187 МБ");
        assert_eq!(size(&ru, 5 * 1024 * 1024 * 1024), "5 ГБ");
        assert_eq!(size(&ru, 1_288_490_189), "1,2 ГБ");
        assert_eq!(size(&en, 1_288_490_189), "1.2 GB");
    }

    #[test]
    fn rate_wait_formats() {
        let ru = Catalog::new(Locale::Ru);
        let wait = |secs| crate::bind::rate_wait(&ru, secs);
        assert_eq!(wait("7"), "Сервис просит подождать 7 с.");
        assert_eq!(wait("90"), "Сервис просит подождать примерно 2 мин.");
        assert!(wait("42589").ends_with("примерно 12 ч."));
    }

    #[test]
    fn clock_formats() {
        assert_eq!(clock(194_000), "3:14");
        assert_eq!(clock(3_725_000), "1:02:05");
    }

    #[test]
    fn day_formats() {
        let (ru, en) = (Catalog::new(Locale::Ru), Catalog::new(Locale::En));
        // 20819 — пятница, 1 января 2027 года.
        assert_eq!((weekday(&ru, 20_819), weekday(&en, 20_819)), ("пт", "Fri"));
        assert_eq!(weekday(&ru, 0), "чт");
        assert_eq!(day_month(&ru, 20_819), "1 янв.");
        assert_eq!(day_range(&en, 20_813, 20_819), "26 Dec – 1 Jan");
    }

    #[test]
    fn added_date_formats() {
        let ru = Catalog::new(Locale::Ru);
        let en = Catalog::new(Locale::En);
        let base = 20_524 * 86_400 + 43_200;
        assert_eq!(added_date(&ru, base, base), "сегодня");
        assert_eq!(added_date(&ru, base - 86_400, base), "вчера");
        assert_eq!(added_date(&ru, base - 3 * 86_400, base), "3 дня назад");
        assert_eq!(added_date(&ru, base - 5 * 86_400, base), "5 дней назад");
        assert_eq!(added_date(&ru, base, base + 20 * 86_400), "12 мар. 2026");
        assert_eq!(added_date(&en, base, base), "today");
        assert_eq!(added_date(&en, base - 3 * 86_400, base), "3 days ago");
        assert_eq!(added_date(&en, base, base + 20 * 86_400), "12 Mar 2026");
    }
}
