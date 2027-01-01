//! Одиночный экземпляр: второй запуск Kamerton поднимает уже открытое окно (Linux)
//! или не запускает вторую копию (Windows) и выходит.

#[cfg(target_os = "linux")]
mod imp {
    use crate::bind;
    use std::{io::Write, os::unix::net::UnixStream, path::PathBuf};
    use tokio::{net::UnixListener, task::AbortHandle};

    fn socket_path() -> PathBuf {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        dir.join("kamerton.sock")
    }

    pub fn activate_existing() -> bool {
        let path = socket_path();
        if let Ok(mut stream) = UnixStream::connect(&path) {
            let _ = stream.write_all(b"raise\n");
            let _ = stream.flush();
            return true;
        }
        false
    }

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

    pub fn cleanup() {
        let _ = std::fs::remove_file(socket_path());
    }
}

#[cfg(windows)]
mod imp {
    use std::{ptr, sync::Mutex};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE},
        System::Threading::CreateMutexW,
    };

    static MUTEX: Mutex<Option<usize>> = Mutex::new(None);

    pub fn activate_existing() -> bool {
        let name: Vec<u16> = "Local\\KamertonSingleInstance\0".encode_utf16().collect();
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return false;
        }
        let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already {
            unsafe { CloseHandle(handle) };
            return true;
        }
        if let Ok(mut slot) = MUTEX.lock() {
            *slot = Some(handle as usize);
        }
        false
    }

    pub fn cleanup() {
        if let Ok(mut slot) = MUTEX.lock()
            && let Some(raw) = slot.take()
        {
            unsafe { CloseHandle(raw as HANDLE) };
        }
    }
}

pub fn activate_existing() -> bool {
    imp::activate_existing()
}

#[cfg(target_os = "linux")]
pub fn listen(runtime: &tokio::runtime::Handle) -> tokio::task::AbortHandle {
    imp::listen(runtime)
}

pub fn cleanup() {
    imp::cleanup();
}
