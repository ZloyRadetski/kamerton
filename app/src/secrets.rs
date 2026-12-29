//! Системное хранилище паролей: Secret Service в Linux, диспетчер учётных данных в Windows.

use kamerton_core::{Error, Result, SecretStore};
use keyring::{Entry, Error as KeyError};

const SERVICE: &str = "kamerton";

pub struct SystemSecrets;

fn failed(e: KeyError) -> Error {
    // Текст ошибки может содержать сам секрет, поэтому показываем только вид.
    Error::Other(match e {
        KeyError::NoDefaultStore => "нет системного хранилища паролей. Запусти KWallet или GNOME Keyring".into(),
        KeyError::NoStorageAccess(_) => "хранилище паролей закрыто. Разблокируй его и повтори".into(),
        _ => "хранилище паролей не ответило".into(),
    })
}

fn entry(key: &str) -> Result<Entry> {
    #[cfg(target_os = "linux")]
    wake();
    Entry::new(SERVICE, key).map_err(failed)
}

/// KWallet обслуживает Secret Service, но шина не умеет запускать его по этому имени.
#[cfg(target_os = "linux")]
fn wake() {
    use std::{sync::Once, thread, time::Duration};
    use zbus::blocking::{Connection, fdo::DBusProxy};
    static ONCE: Once = Once::new();
    const NAME: &str = "org.freedesktop.secrets";

    fn run() -> zbus::Result<()> {
        let bus = DBusProxy::new(&Connection::session()?)?;
        let has = || bus.name_has_owner(NAME.try_into()?).map_err(zbus::Error::from);
        if has()? || bus.list_activatable_names()?.iter().any(|n| n.as_str() == NAME) {
            return Ok(());
        }
        bus.start_service_by_name("org.kde.secretservicecompat".try_into()?, 0)?;
        for _ in 0..30 {
            if has()? {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
    // Не вышло — об этом скажет сама попытка открыть хранилище.
    ONCE.call_once(|| drop(run()));
}

impl SecretStore for SystemSecrets {
    fn get(&self, key: &str) -> Result<Option<String>> {
        match entry(key)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(KeyError::NoEntry) => Ok(None),
            Err(e) => Err(failed(e)),
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        entry(key)?.set_password(value).map_err(failed)
    }

    fn delete(&self, key: &str) -> Result<()> {
        match entry(key)?.delete_credential() {
            Ok(()) | Err(KeyError::NoEntry) => Ok(()),
            Err(e) => Err(failed(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Нужна сессионная шина с хранилищем, поэтому запускается вручную.
    #[test]
    #[ignore]
    fn round_trip() {
        let (store, key) = (SystemSecrets, "test.round-trip");
        store.set(key, "значение").unwrap();
        assert_eq!(store.get(key).unwrap().as_deref(), Some("значение"));
        store.delete(key).unwrap();
        assert_eq!(store.get(key).unwrap(), None);
        store.delete(key).unwrap();
    }
}
