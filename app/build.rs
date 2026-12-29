use std::collections::BTreeSet;

fn parse_keys(path: &str) -> BTreeSet<String> {
    let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("не удалось прочитать {path}: {e}"));
    let mut keys = BTreeSet::new();
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with(' ') || line.starts_with('\t') || trimmed == "}" {
            continue;
        }
        if let Some((k, _)) = line.split_once('=') {
            let k = k.trim();
            if !k.is_empty() {
                assert!(keys.insert(k.to_owned()), "повтор ключа {k} в {path}");
            }
        }
    }
    keys
}

fn main() {
    println!("cargo:rerun-if-changed=../locales/ru.ftl");
    println!("cargo:rerun-if-changed=../locales/en.ftl");
    let ru = parse_keys("../locales/ru.ftl");
    let en = parse_keys("../locales/en.ftl");
    let missing_ru: Vec<_> = en.difference(&ru).collect();
    let missing_en: Vec<_> = ru.difference(&en).collect();
    assert!(missing_ru.is_empty(), "в locales/ru.ftl не хватает ключей: {missing_ru:?}");
    assert!(missing_en.is_empty(), "в locales/en.ftl не хватает ключей: {missing_en:?}");

    slint_build::compile("ui/app.slint").expect("интерфейс не собрался");
}
