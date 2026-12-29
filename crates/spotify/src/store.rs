//! Обёртка над `SecretStore`: его вызовы блокируют, поэтому идут через `spawn_blocking`.

use kamerton_core::{Error, Result, SecretStore};
use std::sync::Arc;

pub const CLIENT_ID: &str = "spotify.client_id";
pub const TOKENS: &str = "spotify.tokens";
pub const ACCOUNT: &str = "spotify.account";
pub const SOLOIST_PATH: &str = "spotify.soloist_path";
pub const SOLOIST_KEY: &str = "spotify.soloist_key";
/// Устройство выбрано в приложении Spotify, сессия лежит у Soloist.
pub const PAIRED: &str = "spotify.paired";
/// Сборка истекла: вход должен снова спросить файл.
pub const EXPIRED: &str = "spotify.soloist_expired";
/// Сессия Soloist не восстановилась: вход должен снова предложить подключение.
pub const REPAIR: &str = "spotify.soloist_repair";
/// До какой секунды Unix Spotify просил не приходить.
pub const BLOCKED: &str = "spotify.blocked_until";

/// Всё, что удаляет выход.
pub const ALL: [&str; 9] = [CLIENT_ID, TOKENS, ACCOUNT, SOLOIST_PATH, SOLOIST_KEY, PAIRED, EXPIRED, REPAIR, BLOCKED];

#[derive(Clone)]
pub struct Store(Arc<dyn SecretStore>);

impl Store {
    pub fn new(secrets: Arc<dyn SecretStore>) -> Self {
        Self(secrets)
    }

    async fn run<T: Send + 'static>(&self, work: impl FnOnce(&dyn SecretStore) -> Result<T> + Send + 'static) -> Result<T> {
        let secrets = self.0.clone();
        tokio::task::spawn_blocking(move || work(&*secrets)).await.map_err(|_| Error::Other("хранилище секретов не отвечает".into()))?
    }

    pub async fn get(&self, key: &'static str) -> Result<Option<String>> {
        self.run(move |s| s.get(key)).await
    }
    pub async fn has(&self, key: &'static str) -> Result<bool> {
        Ok(self.get(key).await?.is_some())
    }
    pub async fn set(&self, key: &'static str, value: impl Into<String>) -> Result<()> {
        let value = value.into();
        self.run(move |s| s.set(key, &value)).await
    }
    pub async fn delete(&self, key: &'static str) -> Result<()> {
        self.run(move |s| s.delete(key)).await
    }
}
