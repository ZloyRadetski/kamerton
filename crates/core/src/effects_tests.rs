use super::*;
use crate::model::LyricWord;

fn words(matcher: &Matcher, text: &str) -> Vec<(String, String)> {
    let found = matcher.find(text);
    found.iter().map(|f| (text[f.range.clone()].to_owned(), matcher.effects()[f.effect].id.clone())).collect()
}

fn ids(matcher: &Matcher, text: &str) -> Vec<String> {
    words(matcher, text).into_iter().map(|(_, id)| id).collect()
}

#[test]
fn builtin_files_load() {
    let (matcher, errors) = Matcher::load(None);
    assert_eq!(errors, Vec::<String>::new());
    assert_eq!(matcher.effects().len(), BUILTIN.len());
    assert_eq!(matcher.effects()[0].name("ru"), "Любовь");
    assert_eq!(matcher.effects()[0].name("de"), "Love");
}

#[test]
fn declensions_and_languages_lead_to_one_effect() {
    let matcher = Matcher::builtin();
    for text in ["любовь", "Любви!", "люблю", "любимая", "влюблён", "LOVE", "loving,", "amor", "looooove", "lovin'"]
    {
        assert_eq!(ids(&matcher, text), ["love"], "{text}");
    }
    for text in ["огонь", "огня", "горит"] {
        assert_eq!(ids(&matcher, text), ["fire"], "{text}");
    }
    assert_eq!(ids(&matcher, "дождём"), ["rain"]);
    assert_eq!(ids(&matcher, "ночь-ночь"), ["night", "night"]);
    assert_eq!(words(&matcher, "Я тебя люблю, my heart"), [("люблю".into(), "love".into()), ("heart".into(), "heart".into())]);
}

#[test]
fn every_effect_answers_its_words() {
    let matcher = Matcher::builtin();
    let cases: [(&str, &[&str]); 12] = [
        ("kiss", &["поцелуй", "поцелуями", "целовались", "kisses"]),
        ("eyes", &["глаза", "глазами", "взглядом", "eyes"]),
        ("flowers", &["цветы", "розами", "весной", "blooming"]),
        ("wind", &["ветер", "ветром", "ветерок", "windy"]),
        ("storm", &["гроза", "молнии", "громом", "thunder"]),
        ("sky", &["небо", "небесах", "облаками", "heaven"]),
        ("angel", &["ангел", "ангелами", "раю", "angels"]),
        ("broken", &["разбито", "разобьешь", "болью", "broken"]),
        ("time", &["время", "временами", "вечность", "forever"]),
        ("party", &["праздник", "вечеринке", "гуляем", "party"]),
        ("smoke", &["дым", "туманом", "fog", "smoking"]),
        ("crown", &["король", "королеву", "короной", "queen"]),
    ];
    for (effect, texts) in cases {
        for text in texts {
            assert_eq!(ids(&matcher, text), [effect], "{text}");
        }
    }
}

/// Иначе слово молча досталось бы тому эффекту, что загружен позже.
#[test]
fn no_word_belongs_to_two_effects() {
    let mut owners: BTreeMap<String, &str> = BTreeMap::new();
    for (_, id, text) in BUILTIN {
        let file: File = toml::from_str(text).unwrap();
        for word in file.words.values().chain(file.forms.values()).flatten() {
            if let Some(other) = owners.insert(normalize(word), id) {
                assert_eq!(other, id, "{word}");
            }
        }
    }
}

#[test]
fn similar_words_stay_silent() {
    let matcher = Matcher::builtin();
    for text in [
        "любой",
        "любые",
        "лето",
        "бабка",
        "glove",
        "lovely",
        "огород",
        "снова",
        "мор",
        "с",
        "",
        "цвет",
        "час",
        "громкий",
        "целый",
        "window",
        "broke",
    ] {
        assert_eq!(ids(&matcher, text), Vec::<String>::new(), "{text}");
    }
}

#[test]
fn own_files_replace_add_and_guess_forms() {
    let dir = std::env::temp_dir().join(format!("kamerton-effects-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    write(
        "cat.toml",
        "name = 'Кот'\nmotion = 'burst'\ncolors = ['#ffaa00']\n[words]\nru = ['кошка']\nja = ['猫']\n[skip]\nru = ['кошки']\n",
    );
    write("rain.toml", "name = 'Rain'\nmotion = 'snow'\ncolors = ['#ffffff']\n[words]\nen = ['drizzle']\n");
    write("fire.toml", "это не файл эффекта");
    let (matcher, errors) = Matcher::load(Some(&dir));
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(ids(&matcher, "кошку кошками"), ["cat", "cat"]);
    assert_eq!(ids(&matcher, "кошки"), Vec::<String>::new(), "исключённая форма");
    assert_eq!(ids(&matcher, "黒い猫だ"), ["cat"]);
    assert_eq!(ids(&matcher, "drizzle"), ["rain"]);
    assert_eq!(ids(&matcher, "дождь"), Vec::<String>::new(), "свой файл заменил встроенный");
    assert_eq!(ids(&matcher, "огонь"), ["fire"], "испорченная замена не отняла встроенный");
}

#[test]
fn line_timed_words_fire_when_the_line_lights_up() {
    let matcher = Matcher::builtin();
    let lines = [LyricLine::plain("love без времени"), LyricLine::timed(5_000, "и снова дождь идёт")];
    let cues = matcher.schedule(&lines, |_| true);
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].line, cues[0].first, cues[0].count, cues[0].at_ms), (1, 2, 1, 5_000));
}

#[test]
fn a_word_sung_by_syllables_is_found_and_timed_by_its_start() {
    let matcher = Matcher::builtin();
    let word = |at_ms, text: &str, join_next| LyricWord { at_ms, end_ms: None, text: text.into(), join_next };
    let line = LyricLine {
        at_ms: Some(1_000),
        text: "my sunshine".into(),
        words: vec![word(1_000, "my", false), word(1_400, "sun", true), word(1_900, "shine", false)],
    };
    let cues = matcher.schedule(&[line], |_| true);
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].first, cues[0].count, cues[0].at_ms), (1, 2, 1_400));
}

#[test]
fn repeats_and_crowds_are_thinned_out() {
    let matcher = Matcher::builtin();
    let lines = [LyricLine::timed(1_000, "love love love"), LyricLine::timed(2_000, "love rain fire"), LyricLine::timed(3_500, "love")];
    let cues = matcher.schedule(&lines, |_| true);
    let seen: Vec<(&str, u64)> = cues.iter().map(|c| (matcher.effects()[c.effect].id.as_str(), c.at_ms)).collect();
    // Огонь третий одновременный — не помещается.
    assert_eq!(seen, [("love", 1_000), ("rain", 2_000), ("love", 3_500)]);

    let quiet = matcher.schedule(&lines, |e| e.id != "love");
    let seen: Vec<&str> = quiet.iter().map(|c| matcher.effects()[c.effect].id.as_str()).collect();
    assert_eq!(seen, ["rain", "fire"]);
}

#[test]
fn settings_show_effects_by_groups_with_sample_words() {
    let matcher = Matcher::builtin();
    let effects = matcher.effects();
    // Разделы идут подряд и в том порядке, в котором их показывают.
    let groups: Vec<Group> = effects.iter().map(|e| e.group).collect();
    let order = |g: &Group| Group::ALL.iter().position(|other| other == g);
    assert!(groups.is_sorted_by_key(order));
    assert!(!groups.contains(&Group::Own));

    let rain = effects.iter().find(|e| e.id == "rain").unwrap();
    assert_eq!(rain.sample_words("ru"), "дождь, ливень, rain");
    assert_eq!(rain.sample_words("en").split(", ").count(), 3);
    assert!(!rain.sample_words("de").is_empty());
}
