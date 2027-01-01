//! Ядро Kamerton: общие типы, API сервиса, очередь и сессия.
//! Здесь нет ни интерфейса, ни кода конкретных сервисов или платформ.

pub mod arrange;
pub mod blocklist;
pub mod downloads;
pub mod effects;
pub mod error;
pub mod gate;
pub mod model;
pub mod queue;
pub mod secrets;
pub mod service;
pub mod session;

pub use blocklist::{BlockedEntry, Blocklist};
pub use error::{Error, Result};
pub use model::*;
pub use queue::{Queue, QueueItem, Repeat};
pub use secrets::{MemorySecrets, SecretStore};
pub use service::*;
pub use session::{Backend, Command, Notice, PlayerState, Session, SessionHandle};
