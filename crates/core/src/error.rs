/// Ошибки, общие для всех сервисов. Интерфейс различает только их.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("нужно войти в аккаунт")]
    AuthRequired,
    #[error("нужен Premium")]
    PremiumRequired,
    #[error("недоступно: {0}")]
    Unavailable(String),
    #[error("слишком много запросов")]
    RateLimited { retry_after_secs: Option<u64> },
    #[error("нет сети")]
    Offline,
    /// Внешний плеер нужно установить или обновить.
    #[error("нужно обновить плеер: {0}")]
    PlayerOutdated(String),
    /// Ответ сервиса не удалось разобрать: скорее всего, он изменился.
    #[error("сервис изменился: {0}")]
    ServiceChanged(String),
    #[error("сервис этого не умеет")]
    Unsupported,
    /// Неверные данные от пользователя, например ключ.
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
