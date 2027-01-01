//! Проверка и установка обновлений Kamerton из GitHub Releases.

use ring::digest::{Context, SHA256};
use serde::Deserialize;
use std::{
    cmp::Ordering,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

pub const REPO_URL: &str = "https://github.com/ZloyRadetski/kamerton";
pub const RELEASES_URL: &str = "https://github.com/ZloyRadetski/kamerton/releases";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Не проверяем обновления автоматически чаще раза в 12 часов.
pub const AUTO_CHECK_INTERVAL_SECS: u64 = 12 * 3600;

const API_LATEST: &str = "https://api.github.com/repos/ZloyRadetski/kamerton/releases/latest";
const CHECKSUMS_NAME: &str = "SHA256SUMS.txt";

/// Путь, который надо запустить после корректного выхода `App::stop()`.
static RELAUNCH: Mutex<Option<PathBuf>> = Mutex::new(None);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreId {
    Num(u64),
    Text(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Text(_)) => Ordering::Less,
            (Self::Text(_), Self::Num(_)) => Ordering::Greater,
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Упрощённый SemVer 2.0.0 (`major.minor.patch[-pre.1][+build]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreId>,
}

impl Version {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().strip_prefix('v').or_else(|| raw.trim().strip_prefix('V')).unwrap_or(raw.trim());
        let s = s.split('+').next()?;
        let (core, pre_str) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let mut nums = core.split('.');
        let major = nums.next()?.parse().ok()?;
        let minor = nums.next()?.parse().ok()?;
        let patch = nums.next()?.parse().ok()?;
        if nums.next().is_some() {
            return None;
        }
        let mut pre = Vec::new();
        if let Some(p) = pre_str {
            if p.is_empty() {
                return None;
            }
            for part in p.split('.') {
                if part.is_empty() {
                    return None;
                }
                if part.bytes().all(|b| b.is_ascii_digit()) {
                    pre.push(PreId::Num(part.parse().ok()?));
                } else {
                    pre.push(PreId::Text(part.to_owned()));
                }
            }
        }
        Some(Self { major, minor, patch, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetInfo {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    pub notes: String,
    pub asset: Option<AssetInfo>,
    pub checksums_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
    Available(ReleaseInfo),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    /// Замена запущенного AppImage на месте.
    LinuxAppImage(PathBuf),
    /// Переименование и замена `kamerton.exe` на месте.
    WindowsExe(PathBuf),
    /// Установка APK через Android PackageInstaller.
    AndroidApk,
    /// Автоустановка невозможна (read-only путь или ручная сборка без AppImage) — открываем GitHub.
    ManualOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Файл заменён на диске; можно перезапускать приложение по этому пути.
    ReadyToRestart(PathBuf),
    /// Android открыл системный диалог подтверждения установки.
    AndroidPrompted,
    /// Android открыл настройки «Установка неизвестных приложений».
    AndroidPermissionNeeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    LinuxX64,
    WindowsX64,
    AndroidArm64,
    Other,
}

impl TargetPlatform {
    pub fn current() -> Self {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            Self::LinuxX64
        }
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            Self::WindowsX64
        }
        #[cfg(all(target_os = "android", target_arch = "aarch64"))]
        {
            Self::AndroidArm64
        }
        #[cfg(not(any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "android", target_arch = "aarch64")
        )))]
        {
            Self::Other
        }
    }

    fn asset_suffix(self) -> Option<&'static str> {
        match self {
            Self::LinuxX64 => Some("-linux-x86_64.AppImage"),
            Self::WindowsX64 => Some("-windows-x86_64.zip"),
            Self::AndroidArm64 => Some("-android-arm64.apk"),
            Self::Other => None,
        }
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Можно ли выполнять автоматическую проверку сейчас.
pub fn should_auto_check(enabled: bool, last_check: u64, now: u64) -> bool {
    enabled && now.saturating_sub(last_check) >= AUTO_CHECK_INTERVAL_SECS
}

/// Какой способ установки доступен для текущего экземпляра приложения.
pub fn install_method() -> InstallMethod {
    #[cfg(target_os = "android")]
    {
        InstallMethod::AndroidApk
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(appimage) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()).map(PathBuf::from)
            && appimage.is_file()
            && dir_writable(appimage.parent())
        {
            return InstallMethod::LinuxAppImage(appimage);
        }
        InstallMethod::ManualOnly
    }
    #[cfg(windows)]
    {
        if let Ok(exe) = std::env::current_exe()
            && exe.is_file()
            && dir_writable(exe.parent())
        {
            return InstallMethod::WindowsExe(exe);
        }
        InstallMethod::ManualOnly
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "android")))]
    {
        InstallMethod::ManualOnly
    }
}

#[cfg(any(target_os = "linux", windows))]
fn dir_writable(dir: Option<&Path>) -> bool {
    let Some(dir) = dir else { return false };
    let probe = dir.join(format!(".kamerton-update-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub fn can_self_update() -> bool {
    !matches!(install_method(), InstallMethod::ManualOnly)
}

/// Убрать временные файлы от предыдущего обновления при запуске.
pub fn cleanup_after_start(data_dir: Option<&Path>) {
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(sibling_with_suffix(&exe, ".old"));
        let _ = std::fs::remove_file(sibling_with_suffix(&exe, ".new"));
    }
    #[cfg(target_os = "linux")]
    if let Some(appimage) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()).map(PathBuf::from) {
        let _ = std::fs::remove_file(sibling_with_suffix(&appimage, ".new"));
    }
    #[cfg(target_os = "android")]
    if let Some(dir) = data_dir {
        let _ = std::fs::remove_dir_all(dir.join("updates"));
    }
    #[cfg(not(target_os = "android"))]
    let _ = data_dir;
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Запомнить путь для запуска нового экземпляра сразу после `App::stop()`.
pub fn schedule_relaunch(path: PathBuf) {
    if let Ok(mut slot) = RELAUNCH.lock() {
        *slot = Some(path);
    }
}

/// Запустить обновлённый экземпляр, если пользователь нажал «Перезапустить».
pub fn relaunch_if_requested() {
    let path = RELAUNCH.lock().ok().and_then(|mut s| s.take());
    let Some(exe) = path else { return };
    let mut cmd = std::process::Command::new(&exe);
    #[cfg(target_os = "linux")]
    {
        cmd.env_remove("APPIMAGE").env_remove("APPDIR").env_remove("OWD").env_remove("ARGV0");
    }
    if let Err(error) = cmd.spawn() {
        tracing::warn!("не удалось перезапустить Kamerton ({}): {error}", exe.display());
    }
}

/// Разрешаем скачивание и переходы только по официальным адресам GitHub Releases.
pub fn is_trusted_url(url: &str) -> bool {
    url.starts_with("https://github.com/ZloyRadetski/kamerton/")
        || url.starts_with("https://objects.githubusercontent.com/")
        || url.starts_with("https://release-assets.githubusercontent.com/")
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Разобрать ответ GitHub Releases и решить, новее ли релиз текущей версии.
pub fn parse_release(json: &str, current: &str, platform: TargetPlatform) -> Result<CheckOutcome, String> {
    let rel: GhRelease = serde_json::from_str(json).map_err(|e| format!("некорректный ответ GitHub: {e}"))?;
    if rel.draft || rel.prerelease {
        return Ok(CheckOutcome::UpToDate);
    }
    let Some(remote_ver) = Version::parse(&rel.tag_name) else {
        return Err(format!("непонятная версия релиза: {}", rel.tag_name));
    };
    let Some(local_ver) = Version::parse(current) else {
        return Err(format!("непонятная текущая версия: {current}"));
    };
    if remote_ver <= local_ver {
        return Ok(CheckOutcome::UpToDate);
    }
    let html_url = if is_trusted_url(&rel.html_url) { rel.html_url } else { RELEASES_URL.to_owned() };
    let suffix = platform.asset_suffix();
    let asset = suffix.and_then(|suf| {
        rel.assets.iter().find(|a| a.name.ends_with(suf) && is_trusted_url(&a.browser_download_url)).map(|a| AssetInfo {
            name: a.name.clone(),
            url: a.browser_download_url.clone(),
            size: a.size,
        })
    });
    let checksums_url = rel
        .assets
        .iter()
        .find(|a| a.name == CHECKSUMS_NAME && is_trusted_url(&a.browser_download_url))
        .map(|a| a.browser_download_url.clone());

    let clean_ver = rel
        .tag_name
        .trim()
        .strip_prefix('v')
        .or_else(|| rel.tag_name.trim().strip_prefix('V'))
        .unwrap_or(rel.tag_name.trim())
        .to_owned();

    Ok(CheckOutcome::Available(ReleaseInfo {
        version: clean_ver,
        tag: rel.tag_name,
        html_url,
        notes: rel.body.unwrap_or_default(),
        asset,
        checksums_url,
    }))
}

/// Найти ожидаемый SHA-256 для указанного имени файла в `SHA256SUMS.txt`.
pub fn parse_checksum(checksums_text: &str, file_name: &str) -> Option<String> {
    for line in checksums_text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let hash = parts.next()?.trim();
        let rest = parts.next()?.trim().trim_start_matches('*');
        let base = rest.rsplit(['/', '\\']).next().unwrap_or(rest);
        if base == file_name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn update_client() -> Result<reqwest::Client, String> {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::http()
        .user_agent(concat!("Kamerton/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("не удалось создать HTTP-клиент: {e}"))
}

/// Проверить наличие нового релиза на GitHub.
pub async fn check_latest() -> Result<CheckOutcome, String> {
    let client = update_client()?;
    let resp = client
        .get(API_LATEST)
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("нет связи с GitHub: {e}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(CheckOutcome::UpToDate);
    }
    if !resp.status().is_success() {
        return Err(format!("GitHub ответил кодом {}", resp.status().as_u16()));
    }
    let body = resp.text().await.map_err(|e| format!("ошибка чтения ответа GitHub: {e}"))?;
    parse_release(&body, CURRENT_VERSION, TargetPlatform::current())
}

/// Скачать релиз, проверить SHA-256 и применить обновление для текущей платформы.
pub async fn download_and_install(
    release: ReleaseInfo,
    data_dir: Option<PathBuf>,
    mut on_progress: impl FnMut(u8) + Send,
) -> Result<InstallOutcome, String> {
    let method = install_method();
    if matches!(method, InstallMethod::ManualOnly) {
        return Err("автообновление недоступно для этого способа установки".into());
    }
    let asset = release.asset.ok_or_else(|| "в релизе нет сборки для этой системы".to_owned())?;
    let checksums_url = release.checksums_url.ok_or_else(|| "в релизе отсутствует SHA256SUMS.txt".to_owned())?;
    if !is_trusted_url(&asset.url) || !is_trusted_url(&checksums_url) {
        return Err("недоверенный адрес загрузки".into());
    }

    let client = update_client()?;
    let sums_resp = client
        .get(&checksums_url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("не удалось скачать SHA256SUMS.txt: {e}"))?;
    if !sums_resp.status().is_success() {
        return Err(format!("SHA256SUMS.txt недоступен ({})", sums_resp.status().as_u16()));
    }
    let sums_text = sums_resp.text().await.map_err(|e| format!("ошибка чтения SHA256SUMS.txt: {e}"))?;
    let expected_sha =
        parse_checksum(&sums_text, &asset.name).ok_or_else(|| format!("в SHA256SUMS.txt нет контрольной суммы для {}", asset.name))?;

    let stage_path = match &method {
        InstallMethod::LinuxAppImage(target) => sibling_with_suffix(target, ".new"),
        InstallMethod::WindowsExe(target) => sibling_with_suffix(target, ".zip.tmp"),
        InstallMethod::AndroidApk => {
            let base = data_dir.ok_or_else(|| "не найдена папка данных для загрузки APK".to_owned())?;
            let dir = base.join("updates");
            std::fs::create_dir_all(&dir).map_err(|e| format!("не удалось создать папку обновлений: {e}"))?;
            dir.join(&asset.name)
        }
        InstallMethod::ManualOnly => unreachable!(),
    };

    on_progress(0);
    let mut resp = client
        .get(&asset.url)
        .send()
        .await
        .map_err(|e| format!("не удалось начать загрузку: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("ошибка загрузки файла ({})", resp.status().as_u16()));
    }
    let total = resp.content_length().filter(|&n| n > 0).unwrap_or(asset.size);

    let mut file = std::fs::File::create(&stage_path).map_err(|e| format!("не удалось создать файл обновления: {e}"))?;
    let mut hasher = Context::new(&SHA256);
    let mut downloaded: u64 = 0;
    let mut last_pct: u8 = 0;

    let download_res: Result<(), String> = async {
        while let Some(chunk) = resp.chunk().await.map_err(|e| format!("обрыв загрузки: {e}"))? {
            file.write_all(&chunk).map_err(|e| format!("ошибка записи на диск: {e}"))?;
            hasher.update(&chunk);
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if total > 0 {
                let pct = ((downloaded.saturating_mul(100)) / total).min(100) as u8;
                if pct != last_pct {
                    last_pct = pct;
                    on_progress(pct);
                }
            }
        }
        file.flush().map_err(|e| format!("ошибка сброса файла на диск: {e}"))?;
        Ok(())
    }
    .await;

    drop(file);
    if let Err(err) = download_res {
        let _ = std::fs::remove_file(&stage_path);
        return Err(err);
    }

    let actual_sha = hex_lower(hasher.finish().as_ref());
    if actual_sha != expected_sha {
        let _ = std::fs::remove_file(&stage_path);
        return Err("контрольная сумма SHA-256 не совпала — файл повреждён".into());
    }
    on_progress(100);

    apply_staged(method, stage_path)
}

fn apply_staged(method: InstallMethod, stage_path: PathBuf) -> Result<InstallOutcome, String> {
    match method {
        #[cfg(target_os = "linux")]
        InstallMethod::LinuxAppImage(target) => {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = std::fs::set_permissions(&stage_path, std::fs::Permissions::from_mode(0o755)) {
                let _ = std::fs::remove_file(&stage_path);
                return Err(format!("не удалось выставить права на запуск: {e}"));
            }
            if let Err(e) = std::fs::rename(&stage_path, &target) {
                let _ = std::fs::remove_file(&stage_path);
                return Err(format!("не удалось заменить AppImage: {e}"));
            }
            Ok(InstallOutcome::ReadyToRestart(target))
        }
        #[cfg(windows)]
        InstallMethod::WindowsExe(target) => {
            let zip_bytes = std::fs::read(&stage_path).map_err(|e| format!("не удалось прочитать архив: {e}"))?;
            let _ = std::fs::remove_file(&stage_path);
            let exe_bytes = extract_exe_from_zip(&zip_bytes, "kamerton.exe")?;
            let new_exe = sibling_with_suffix(&target, ".new");
            let old_exe = sibling_with_suffix(&target, ".old");
            std::fs::write(&new_exe, &exe_bytes).map_err(|e| format!("не удалось записать новый exe: {e}"))?;
            let _ = std::fs::remove_file(&old_exe);
            if let Err(e) = std::fs::rename(&target, &old_exe) {
                let _ = std::fs::remove_file(&new_exe);
                return Err(format!("не удалось подготовить замену exe: {e}"));
            }
            if let Err(e) = std::fs::rename(&new_exe, &target) {
                // Откат старого файла на место.
                let _ = std::fs::rename(&old_exe, &target);
                let _ = std::fs::remove_file(&new_exe);
                return Err(format!("не удалось заменить kamerton.exe: {e}"));
            }
            Ok(InstallOutcome::ReadyToRestart(target))
        }
        #[cfg(target_os = "android")]
        InstallMethod::AndroidApk => match crate::android::install_apk(&stage_path)? {
            crate::android::ApkInstall::Prompted => Ok(InstallOutcome::AndroidPrompted),
            crate::android::ApkInstall::PermissionNeeded => Ok(InstallOutcome::AndroidPermissionNeeded),
        },
        _ => {
            let _ = std::fs::remove_file(&stage_path);
            Err("установка на этой платформе не поддерживается".into())
        }
    }
}

/// Извлечь указанный файл по базовому имени из стандартного ZIP (Stored / Deflate).
/// Используется на Windows (и проверяется тестами на Linux) без дополнительных крейтов.
#[cfg(any(windows, test))]
pub(crate) fn extract_exe_from_zip(data: &[u8], wanted_basename: &str) -> Result<Vec<u8>, String> {
    const EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    const CD_SIG: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
    const LFH_SIG: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];

    if data.len() < 22 {
        return Err("архив ZIP повреждён (слишком короткий)".into());
    }
    let min_eocd = data.len().saturating_sub(22 + 65_535);
    let eocd_pos = (min_eocd..=data.len() - 22)
        .rev()
        .find(|&i| data[i..i + 4] == EOCD_SIG)
        .ok_or_else(|| "в архиве не найден заголовок ZIP".to_owned())?;

    let read_u16 = |off: usize| -> Result<u16, String> {
        let slice = data.get(off..off + 2).ok_or_else(|| "выход за пределы ZIP".to_owned())?;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    };
    let read_u32 = |off: usize| -> Result<u32, String> {
        let slice = data.get(off..off + 4).ok_or_else(|| "выход за пределы ZIP".to_owned())?;
        Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };

    let entries = read_u16(eocd_pos + 10)? as usize;
    let cd_size = read_u32(eocd_pos + 12)? as usize;
    let cd_offset = read_u32(eocd_pos + 16)? as usize;
    if cd_offset.saturating_add(cd_size) > data.len() {
        return Err("некорректная таблица файлов ZIP".into());
    }

    let mut pos = cd_offset;
    for _ in 0..entries {
        if data.get(pos..pos + 4) != Some(&CD_SIG) {
            return Err("повреждённая запись в ZIP".into());
        }
        let method = read_u16(pos + 10)?;
        let comp_size = read_u32(pos + 20)? as usize;
        let name_len = read_u16(pos + 28)? as usize;
        let extra_len = read_u16(pos + 30)? as usize;
        let comment_len = read_u16(pos + 32)? as usize;
        let local_offset = read_u32(pos + 42)? as usize;

        let name_bytes = data.get(pos + 46..pos + 46 + name_len).ok_or_else(|| "битое имя файла в ZIP".to_owned())?;
        let name = std::str::from_utf8(name_bytes).unwrap_or("");
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);

        if base.eq_ignore_ascii_case(wanted_basename) {
            if data.get(local_offset..local_offset + 4) != Some(&LFH_SIG) {
                return Err("битый локальный заголовок ZIP".into());
            }
            let l_name_len = read_u16(local_offset + 26)? as usize;
            let l_extra_len = read_u16(local_offset + 28)? as usize;
            let payload_start = local_offset + 30 + l_name_len + l_extra_len;
            let payload = data
                .get(payload_start..payload_start.saturating_add(comp_size))
                .ok_or_else(|| "битые данные файла в ZIP".to_owned())?;
            return match method {
                0 => Ok(payload.to_vec()),
                8 => miniz_oxide::inflate::decompress_to_vec(payload)
                    .map_err(|e| format!("ошибка распаковки deflate из ZIP: {e:?}")),
                other => Err(format!("неподдерживаемый метод сжатия ZIP: {other}")),
            };
        }

        pos = pos + 46 + name_len + extra_len + comment_len;
    }

    Err(format!("в архиве не найден файл {wanted_basename}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_ordering() {
        let v010 = Version::parse("v0.1.0").unwrap();
        let v010_rc1 = Version::parse("v0.1.0-rc.1").unwrap();
        let v010_rc2 = Version::parse("0.1.0-rc.2").unwrap();
        let v010_rc10 = Version::parse("0.1.0-rc.10").unwrap();
        let v011 = Version::parse("v0.1.1+build.5").unwrap();
        let v020 = Version::parse("0.2.0").unwrap();
        let v100 = Version::parse("v1.0.0").unwrap();

        assert!(v010_rc1 < v010_rc2);
        assert!(v010_rc2 < v010_rc10);
        assert!(v010_rc10 < v010);
        assert!(v010 < v011);
        assert!(v011 < v020);
        assert!(v020 < v100);
        assert_eq!(Version::parse("v0.1.0"), Version::parse("0.1.0"));
        assert!(Version::parse("not-a-version").is_none());
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("1.2.3-").is_none());
    }

    #[test]
    fn parses_github_release_and_picks_platform_asset() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/ZloyRadetski/kamerton/releases/tag/v0.2.0",
            "body": "Новые эффекты и исправления",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "kamerton-v0.2.0-linux-x86_64.AppImage",
                    "browser_download_url": "https://github.com/ZloyRadetski/kamerton/releases/download/v0.2.0/kamerton-v0.2.0-linux-x86_64.AppImage",
                    "size": 12345678
                },
                {
                    "name": "kamerton-v0.2.0-windows-x86_64.zip",
                    "browser_download_url": "https://github.com/ZloyRadetski/kamerton/releases/download/v0.2.0/kamerton-v0.2.0-windows-x86_64.zip",
                    "size": 9876543
                },
                {
                    "name": "kamerton-v0.2.0-android-arm64.apk",
                    "browser_download_url": "https://github.com/ZloyRadetski/kamerton/releases/download/v0.2.0/kamerton-v0.2.0-android-arm64.apk",
                    "size": 11111111
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/ZloyRadetski/kamerton/releases/download/v0.2.0/SHA256SUMS.txt",
                    "size": 256
                }
            ]
        }"#;

        let linux = parse_release(json, "0.1.0", TargetPlatform::LinuxX64).unwrap();
        let CheckOutcome::Available(rel) = linux else { panic!("ожидалось обновление") };
        assert_eq!(rel.version, "0.2.0");
        assert_eq!(rel.asset.as_ref().unwrap().name, "kamerton-v0.2.0-linux-x86_64.AppImage");
        assert!(rel.checksums_url.is_some());

        let win = parse_release(json, "0.1.0", TargetPlatform::WindowsX64).unwrap();
        let CheckOutcome::Available(rel_w) = win else { panic!("ожидалось обновление") };
        assert_eq!(rel_w.asset.as_ref().unwrap().name, "kamerton-v0.2.0-windows-x86_64.zip");

        let android = parse_release(json, "0.1.0", TargetPlatform::AndroidArm64).unwrap();
        let CheckOutcome::Available(rel_a) = android else { panic!("ожидалось обновление") };
        assert_eq!(rel_a.asset.as_ref().unwrap().name, "kamerton-v0.2.0-android-arm64.apk");

        assert_eq!(parse_release(json, "0.2.0", TargetPlatform::LinuxX64).unwrap(), CheckOutcome::UpToDate);
        assert_eq!(parse_release(json, "0.3.0", TargetPlatform::LinuxX64).unwrap(), CheckOutcome::UpToDate);
    }

    #[test]
    fn rejects_untrusted_asset_urls() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://evil.example/release",
            "assets": [
                {
                    "name": "kamerton-v0.2.0-linux-x86_64.AppImage",
                    "browser_download_url": "https://evil.example/kamerton.AppImage",
                    "size": 10
                }
            ]
        }"#;
        let CheckOutcome::Available(rel) = parse_release(json, "0.1.0", TargetPlatform::LinuxX64).unwrap() else {
            panic!("ожидалось обновление");
        };
        assert_eq!(rel.html_url, RELEASES_URL);
        assert!(rel.asset.is_none());
    }

    #[test]
    fn parses_sha256sums_lines() {
        let text = "\
# comment
0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  kamerton-v0.2.0-linux-x86_64.AppImage
ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789 *dist/kamerton-v0.2.0-windows-x86_64.zip
badhash  kamerton-v0.2.0-android-arm64.apk
";
        assert_eq!(
            parse_checksum(text, "kamerton-v0.2.0-linux-x86_64.AppImage").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            parse_checksum(text, "kamerton-v0.2.0-windows-x86_64.zip").as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );
        assert_eq!(parse_checksum(text, "kamerton-v0.2.0-android-arm64.apk"), None);
    }

    #[test]
    fn auto_check_interval_throttling() {
        assert!(!should_auto_check(false, 0, 100_000));
        assert!(should_auto_check(true, 0, 100_000));
        assert!(!should_auto_check(true, 100_000, 100_000 + AUTO_CHECK_INTERVAL_SECS - 1));
        assert!(should_auto_check(true, 100_000, 100_000 + AUTO_CHECK_INTERVAL_SECS));
    }

    fn make_zip(entries: &[(&str, u16, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, method, raw) in entries {
            let payload = match method {
                0 => raw.to_vec(),
                8 => miniz_oxide::deflate::compress_to_vec(raw, 6),
                _ => unreachable!(),
            };
            let local_off = out.len() as u32;
            out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            out.extend_from_slice(&20u16.to_le_bytes()); // version
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // time/date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&payload);

            cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_off = out.len() as u32;
        let cd_len = cd.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn extracts_stored_and_deflated_exe_from_zip() {
        let exe_data = b"MZ-fake-kamerton-binary-content-repeated-repeated-repeated";
        let zip_stored = make_zip(&[("LICENSE", 0, b"GPL"), ("kamerton.exe", 0, exe_data)]);
        assert_eq!(extract_exe_from_zip(&zip_stored, "kamerton.exe").unwrap(), exe_data);

        let zip_deflate = make_zip(&[("LICENSE", 8, b"GPL"), ("dir/Kamerton.EXE", 8, exe_data)]);
        assert_eq!(extract_exe_from_zip(&zip_deflate, "kamerton.exe").unwrap(), exe_data);

        let zip_missing = make_zip(&[("LICENSE", 0, b"GPL")]);
        assert!(extract_exe_from_zip(&zip_missing, "kamerton.exe").is_err());
    }
}
