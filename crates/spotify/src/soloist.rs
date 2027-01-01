//! Программа Soloist: проверка файла, ключ, запуски и её папки.
//! Пользователь скачивает Soloist сам, мы его не распространяем и не качаем.

use crate::{
    platform::{self, Process},
    store::{self, Store},
};
use kamerton_core::{Error, Result};
use std::{
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

pub const DEVICE_NAME: &str = "Kamerton";
/// Код выхода, которым Soloist сообщает, что сборка истекла.
const EXIT_EXPIRED: i32 = 10;
/// Наименьший разрешённый кэш — 100 МБ.
const CACHE_MB: &str = "500";
const LIFETIME_DAYS: i64 = 90;
const ONESHOT_LIMIT: Duration = Duration::from_secs(10);

pub struct Soloist {
    pub store: Store,
    /// Наша отдельная папка. Всё удаляемое лежит внутри неё.
    dir: PathBuf,
}

fn io_error(e: std::io::Error) -> Error {
    Error::Other(format!("Soloist: {e}"))
}

pub fn outdated() -> Error {
    Error::PlayerOutdated("сборке Soloist больше 90 дней, скачай новую".into())
}

/// Ошибка по коду выхода, `None` при успехе.
pub fn exit_error(status: ExitStatus) -> Option<Error> {
    match status.code() {
        Some(0) => None,
        Some(EXIT_EXPIRED) => Some(outdated()),
        Some(code) => Some(Error::Other(format!("Soloist завершился с кодом {code}"))),
        None => Some(Error::Other("Soloist завершился аварийно".into())),
    }
}

/// Вывод Soloist не читаем и не пишем в журнал: там могут быть личные данные.
fn command(path: &str) -> Command {
    let mut command = Command::new(path);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

async fn version(path: &str) -> Result<String> {
    let mut run = command(path);
    run.arg("--version").stdout(Stdio::piped());
    let mut process = platform::spawn(run).await.map_err(io_error)?;
    let stdout = process.child.stdout.take();
    let work = async {
        let mut text = Vec::new();
        if let Some(out) = stdout {
            let _ = out.take(4096).read_to_end(&mut text).await;
        }
        let status = process.wait().await.map_err(io_error)?;
        match exit_error(status) {
            None => Ok(String::from_utf8_lossy(&text).into_owned()),
            Some(e) => Err(e),
        }
    };
    timeout(ONESHOT_LIMIT, work).await.unwrap_or_else(|_| Err(Error::Other("Soloist не отвечает".into())))
}

/// Проверить файл, который выбрал пользователь.
pub async fn check_build(path: &str) -> Result<()> {
    let invalid = |text: &str| Err(Error::InvalidInput(text.into()));
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return invalid("Такого файла нет");
    };
    if !meta.is_file() {
        return invalid("Нужен файл, а не папка");
    }
    if name.ends_with(".gz") || name.ends_with(".zip") || name.ends_with(".tar") {
        return invalid("Это архив. Распакуй его и выбери файл soloist");
    }
    // Чужую программу не запускаем и тем более не отдаём ей ключ.
    if !name.contains("soloist") {
        return invalid("Это не похоже на Soloist: выбери файл soloist из распакованного архива");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return invalid("У файла нет права на запуск. Распакуй архив заново");
        }
    }
    match version(path).await {
        Ok(_) => Ok(()),
        Err(e @ Error::PlayerOutdated(_)) => Err(e),
        Err(_) => invalid("Этот файл не запускается. Проверь, что скачал сборку для своей системы"),
    }
}

/// Дни от начала эпохи для даты по григорианскому календарю.
fn epoch_days(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Первая дата вида `2026-01-31` в тексте.
fn build_day(text: &str) -> Option<i64> {
    text.as_bytes().windows(10).find_map(|w| {
        let s = std::str::from_utf8(w).ok()?;
        let digits = |r: std::ops::Range<usize>| s.get(r).filter(|p| p.bytes().all(|b| b.is_ascii_digit()))?.parse::<i64>().ok();
        if &w[4..5] != b"-" || &w[7..8] != b"-" {
            return None;
        }
        let (y, m, d) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
        ((2020..2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)).then(|| epoch_days(y, m, d))
    })
}

impl Soloist {
    pub fn new(store: Store, dir: PathBuf) -> Self {
        Self { store, dir }
    }

    fn data(&self) -> PathBuf {
        self.dir.join("data")
    }
    fn cache(&self) -> PathBuf {
        self.dir.join("cache")
    }

    /// Папки с ключом и сессией доступны только пользователю.
    async fn prepare(&self) -> Result<()> {
        for dir in [self.data(), self.cache()] {
            tokio::fs::create_dir_all(&dir).await.map_err(io_error)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                tokio::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).await.map_err(io_error)?;
            }
        }
        Ok(())
    }

    /// Ключ передаём только через stdin: аргументы видны всем в списке процессов.
    pub async fn save_key(&self, path: &str, key: &str) -> Result<()> {
        self.prepare().await?;
        let mut run = command(path);
        run.arg("setup-api-key").arg("--data-dir").arg(self.data()).stdin(Stdio::piped());
        let mut process = platform::spawn(run).await.map_err(io_error)?;
        let stdin = process.child.stdin.take();
        let line = format!("{key}\n");
        let work = async {
            if let Some(mut stdin) = stdin {
                // Если Soloist уже вышел, причину скажет код выхода.
                let _ = stdin.write_all(line.as_bytes()).await;
            }
            let status = process.wait().await.map_err(io_error)?;
            exit_error(status).map_or(Ok(()), Err)
        };
        timeout(ONESHOT_LIMIT, work).await.unwrap_or_else(|_| Err(Error::Other("Soloist не сохранил ключ".into())))
    }

    async fn spawn(&self, path: &str, extra: &[&str]) -> Result<Process> {
        self.prepare().await?;
        let mut run = command(path);
        run.args(["-n", DEVICE_NAME, "--data-dir"]).arg(self.data()).arg("--cache-dir").arg(self.cache()).args(extra);
        platform::spawn(run).await.map_err(io_error)
    }

    /// Ждать, пока пользователь выберет Kamerton в приложении Spotify. Выходит сам.
    pub async fn pair(&self, path: &str) -> Result<Process> {
        self.spawn(path, &["--pair"]).await
    }

    /// Запустить плеер с локальным WebSocket на свободном порту.
    pub async fn serve(&self, path: &str) -> Result<Process> {
        // Старый файл с портом мог остаться после падения.
        for name in ["ws.addr", "ws.port"] {
            let _ = tokio::fs::remove_file(self.data().join(name)).await;
        }
        self.prepare().await?;
        let mut run = command(path);
        run.args(["-n", DEVICE_NAME, "--data-dir"])
            .arg(self.data())
            .arg("--cache-dir")
            .arg(self.cache())
            .args(["--cache-size", CACHE_MB, "--ws", "127.0.0.1:0"]);
        // Чтобы таскбар и системный микшер видели поток Soloist как поток Kamerton.
        #[cfg(target_os = "linux")]
        run.env("PULSE_PROP_OVERRIDE_application.name", "Kamerton")
            .env("PULSE_PROP_OVERRIDE_application.id", "kamerton")
            .env("PULSE_PROP_OVERRIDE_application.icon_name", "kamerton")
            .env("PULSE_PROP_OVERRIDE_media.role", "music")
            .env(
                "PIPEWIRE_PROPS",
                "{ application.name=Kamerton application.id=kamerton application.icon_name=kamerton media.role=music }",
            );
        platform::spawn(run).await.map_err(io_error)
    }

    pub async fn ws_port(&self) -> Option<u16> {
        tokio::fs::read_to_string(self.data().join("ws.port")).await.ok()?.trim().parse().ok().filter(|p| *p != 0)
    }

    /// Запомнить, что сборка истекла, чтобы вход снова спросил файл.
    pub async fn note(&self, error: &Error) {
        if matches!(error, Error::PlayerOutdated(_))
            && let Err(e) = self.store.set(store::EXPIRED, "1").await
        {
            tracing::warn!(error = %e, "не удалось запомнить, что Soloist устарел");
        }
    }

    pub async fn days_left(&self) -> Option<i64> {
        let path = self.store.get(store::SOLOIST_PATH).await.ok()??;
        match version(&path).await {
            Ok(text) => {
                let today = (crate::api::unix_now() / 86_400) as i64;
                Some(build_day(&text)? + LIFETIME_DAYS - today)
            }
            Err(Error::PlayerOutdated(_)) => Some(0),
            Err(_) => None,
        }
    }

    /// Удалить данные и кэш Soloist. Ничего за пределами своей папки не трогаем.
    pub async fn wipe(&self) -> Result<()> {
        let mut result = Ok(());
        for dir in [self.data(), self.cache()] {
            if let Err(e) = tokio::fs::remove_dir_all(&dir).await
                && e.kind() != std::io::ErrorKind::NotFound
            {
                result = Err(Error::Other(format!("не удалось удалить данные Soloist: {e}")));
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(epoch_days(1970, 1, 1), 0);
        assert_eq!(epoch_days(2000, 3, 1), 11_017);
        assert_eq!(build_day("soloist 1.2 built 2026-10-01T10:00:00Z linux"), Some(epoch_days(2026, 10, 1)));
        assert_eq!(build_day("soloist 1.2.3 — без даты"), None);
    }
}
