//! Одиночный экземпляр: второй запуск Kamerton поднимает уже открытое окно и выходит.

use crate::bind;
use std::{
    io::Write,
    os::unix::net::UnixStream,
    path::PathBuf,
};
use tokio::{net::UnixListener, task::AbortHandle};

fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join("kamerton.sock")
}

/// Если уже запущен другой экземпляр — просим его показать окно и возвращаем `true`.
pub fn activate_existing() -> bool {
    let path = socket_path();
    if let Ok(mut stream) = UnixStream::connect(&path) {
        let _ = stream.write_all(b"raise\n");
        let _ = stream.flush();
        return true;
    }
    false
}

/// Слушать входящие запросы на поднятие окна.
pub fn listen(runtime: &tokio::runtime::Handle) -> AbortHandle {
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    runtime
        .spawn(async move {
            let Ok(listener) = UnixListener::bind(&path) else {
                return;
            };
            while let Ok((_stream, _)) = listener.accept().await {
                bind::show_window();
            }
        })
        .abort_handle()
}

/// Удалить файл сокета при завершении.
pub fn cleanup() {
    let _ = std::fs::remove_file(socket_path());
}
