//! Всё платформенное про дочерний процесс: он не должен пережить Kamerton.

use std::{io, process::ExitStatus, time::Duration};
use tokio::process::{Child, Command};

pub struct Process {
    // Порядок полей важен: сначала убиваем ребёнка, потом отпускаем то, что его сторожит.
    pub child: Child,
    #[cfg(unix)]
    _keeper: std::sync::mpsc::Sender<()>,
    #[cfg(windows)]
    _job: job::Job,
}

impl Process {
    /// Дождаться выхода. Отменять безопасно.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }

    /// Попросить выйти, потом убить. Возвращается, когда процесс точно завершён.
    pub async fn stop(mut self, grace: Duration) {
        #[cfg(unix)]
        {
            // `id` пуст, когда процесс уже дождались, так что чужой pid мы не заденем.
            if let Some(pid) = self.child.id() {
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
            }
            if tokio::time::timeout(grace, self.child.wait()).await.is_ok() {
                return;
            }
        }
        // На Windows мягкого сигнала нет: паузу уже попросили по WebSocket.
        #[cfg(not(unix))]
        let _ = grace;
        if let Err(e) = self.child.kill().await {
            tracing::warn!(error = %e, "не удалось остановить Soloist");
        }
    }
}

/// `PR_SET_PDEATHSIG` привязан к потоку, который породил процесс, а потоки tokio не вечны.
/// Поэтому на каждый процесс свой поток: он живёт, пока жив `Process`.
#[cfg(unix)]
pub async fn spawn(mut command: Command) -> io::Result<Process> {
    command.kill_on_drop(true);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let parent = std::process::id();
        // Между fork и exec можно только системные вызовы.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // Родитель мог умереть до prctl.
                if libc::getppid() as u32 != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
    let runtime = tokio::runtime::Handle::current();
    let (keeper, alive) = std::sync::mpsc::channel::<()>();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new().name("soloist-parent".into()).spawn(move || {
        let spawned = {
            let _runtime = runtime.enter();
            command.spawn()
        };
        let _ = tx.send(spawned);
        let _ = alive.recv();
    })?;
    let child = rx.await.map_err(|_| io::Error::other("поток запуска пропал"))??;
    Ok(Process { child, _keeper: keeper })
}

#[cfg(windows)]
pub async fn spawn(mut command: Command) -> io::Result<Process> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.kill_on_drop(true).creation_flags(CREATE_NO_WINDOW);
    let child = command.spawn()?;
    // Задание закрывается вместе с Kamerton и забирает процесс с собой.
    let job = job::Job::holding(&child)?;
    Ok(Process { child, _job: job })
}

#[cfg(windows)]
mod job {
    use std::{ffi::c_void, io, mem, ptr};
    use tokio::process::Child;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        },
    };

    pub struct Job(HANDLE);

    // Дескриптор задания можно закрывать из любого потока.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        pub fn holding(child: &Child) -> io::Result<Self> {
            let process = child.raw_handle().ok_or_else(|| io::Error::other("процесс уже завершён"))?;
            unsafe {
                let handle = CreateJobObjectW(ptr::null(), ptr::null());
                if handle.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let job = Job(handle);
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let set = SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast::<c_void>(),
                    mem::size_of_val(&info) as u32,
                );
                if set == 0 || AssignProcessToJobObject(job.0, process as HANDLE) == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(job)
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
}
