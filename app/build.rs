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

/// Встроить иконку и версию в `kamerton.exe` при сборке под Windows.
fn embed_windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = std::path::Path::new("../packaging/windows/kamerton.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    let Ok(ico_abs) = std::fs::canonicalize(ico) else {
        println!("cargo:warning=не найдена иконка {}", ico.display());
        return;
    };
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_path = out_dir.join("kamerton.rc");
    let res_path = out_dir.join("kamerton.res");

    let ver_str = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".into());
    let base = ver_str.split('-').next().unwrap_or("0.1.0");
    let mut parts = base.split('.').filter_map(|p| p.parse::<u16>().ok());
    let (maj, min, pat) = (parts.next().unwrap_or(0), parts.next().unwrap_or(1), parts.next().unwrap_or(0));

    // Убираем префикс `\\?\` от canonicalize на Windows и экранируем слэши для .rc.
    let ico_clean = ico_abs.to_string_lossy().trim_start_matches(r"\\?\").replace('\\', "\\\\");
    let rc = format!(
        r#"1 ICON "{ico_clean}"
1 VERSIONINFO
FILEVERSION {maj},{min},{pat},0
PRODUCTVERSION {maj},{min},{pat},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "ProductName", "Kamerton\0"
            VALUE "FileDescription", "Kamerton Music Player\0"
            VALUE "FileVersion", "{ver_str}\0"
            VALUE "ProductVersion", "{ver_str}\0"
            VALUE "OriginalFilename", "kamerton.exe\0"
            VALUE "InternalName", "kamerton\0"
            VALUE "LegalCopyright", "GPL-3.0-only\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    );
    std::fs::write(&rc_path, rc).expect("не удалось записать kamerton.rc");

    let Some(rc_tool) = find_windows_rc() else {
        println!("cargo:warning=rc.exe не найден; иконка Windows не встроена");
        return;
    };
    let status = std::process::Command::new(&rc_tool)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bin=kamerton={}", res_path.display());
        }
        Ok(s) => println!("cargo:warning=rc.exe завершился с кодом {s}"),
        Err(e) => println!("cargo:warning=не удалось запустить rc.exe: {e}"),
    }
}

fn find_windows_rc() -> Option<std::path::PathBuf> {
    if std::process::Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(std::path::PathBuf::from("rc.exe"));
    }
    let kits = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = std::fs::read_dir(kits).ok()?;
    let mut versions: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    versions.sort();
    for dir in versions.into_iter().rev() {
        let candidate = dir.join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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

    embed_windows_resources();
    slint_build::compile("ui/app.slint").expect("интерфейс не собрался");
}
