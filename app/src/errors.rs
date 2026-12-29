//! Ошибка ядра → вид (по нему интерфейс берёт текст) и подходящее действие.

use crate::ui::{ErrorFix, ErrorKind};
use kamerton_core::Error;

pub fn kind(error: &Error) -> ErrorKind {
    match error {
        Error::AuthRequired => ErrorKind::Auth,
        Error::PremiumRequired => ErrorKind::Premium,
        Error::Unavailable(_) => ErrorKind::Unavailable,
        Error::RateLimited { .. } => ErrorKind::RateLimited,
        Error::Offline => ErrorKind::Offline,
        Error::PlayerOutdated(_) => ErrorKind::Outdated,
        Error::ServiceChanged(_) => ErrorKind::ServiceChanged,
        Error::Unsupported => ErrorKind::Unsupported,
        Error::InvalidInput(_) => ErrorKind::Invalid,
        Error::Other(_) => ErrorKind::Other,
    }
}

pub fn fix(error: &Error) -> ErrorFix {
    match error {
        Error::AuthRequired => ErrorFix::Login,
        Error::PremiumRequired => ErrorFix::Settings,
        Error::Unavailable(_) => ErrorFix::Back,
        Error::PlayerOutdated(_) => ErrorFix::Update,
        Error::RateLimited { .. } | Error::Offline | Error::ServiceChanged(_) | Error::Other(_) => ErrorFix::Retry,
        Error::Unsupported | Error::InvalidInput(_) => ErrorFix::None,
    }
}

/// Та часть ошибки, которую есть смысл показать человеку.
pub fn detail(error: &Error) -> String {
    match error {
        Error::RateLimited { retry_after_secs: Some(s) } => s.to_string(),
        Error::InvalidInput(message) => message.clone(),
        _ => String::new(),
    }
}
