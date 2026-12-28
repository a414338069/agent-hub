//! Per-port single-instance guard plus a wake channel.
//!
//! Uses a named mutex/event on Windows and a Unix domain socket in the temp
//! directory on macOS/Linux.

pub enum AcquireResult {
    Primary(InstanceGuard),
    AlreadyRunning { woke: bool },
}

pub fn mutex_name(port: u16) -> String {
    format!(r"Local\AgentHubDesktop_{port}")
}

pub fn wake_event_name(port: u16) -> String {
    format!(r"Local\AgentHubDesktop_{port}_Wake")
}

#[cfg(windows)]
mod platform {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
        WaitForSingleObject,
    };

    use super::{AcquireResult, mutex_name, wake_event_name};

    pub struct InstanceGuard {
        mutex: HANDLE,
        wake_event: HANDLE,
    }

    impl InstanceGuard {
        /// Wait on the auto-reset event and invoke `callback` for every wake-up.
        /// The primary instance lives until process exit, so the wait stays valid.
        pub fn spawn_wake_listener<F>(&self, callback: F) -> io::Result<()>
        where
            F: Fn() + Send + 'static,
        {
            let handle = self.wake_event as usize;
            thread::Builder::new()
                .name("agent-hub-desktop-wake".to_owned())
                .spawn(move || {
                    loop {
                        let result = unsafe { WaitForSingleObject(handle as HANDLE, INFINITE) };
                        if result == 0 {
                            callback();
                        } else {
                            break;
                        }
                    }
                })?;
            Ok(())
        }
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.wake_event);
                CloseHandle(self.mutex);
            }
        }
    }

    pub fn acquire(port: u16) -> io::Result<AcquireResult> {
        let mutex_name = wide(&mutex_name(port));
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
        if mutex.is_null() {
            return Err(io::Error::last_os_error());
        }
        let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already_running {
            unsafe {
                CloseHandle(mutex);
            }
            return Ok(AcquireResult::AlreadyRunning {
                woke: wake_primary(port),
            });
        }

        let event_name = wide(&wake_event_name(port));
        let wake_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr()) };
        if wake_event.is_null() {
            let error = io::Error::last_os_error();
            unsafe {
                CloseHandle(mutex);
            }
            return Err(error);
        }
        Ok(AcquireResult::Primary(InstanceGuard { mutex, wake_event }))
    }

    /// Signal the first instance so it restores and focuses its main window.
    pub fn wake_primary(port: u16) -> bool {
        let event_name = wide(&wake_event_name(port));
        for attempt in 0..40 {
            let wake_event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, event_name.as_ptr()) };
            if !wake_event.is_null() {
                let woke = unsafe { SetEvent(wake_event) } != 0;
                unsafe {
                    CloseHandle(wake_event);
                }
                return woke;
            }
            if attempt < 39 {
                thread::sleep(Duration::from_millis(25));
            }
        }
        false
    }

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }
}

#[cfg(not(windows))]
mod platform {
    use std::fs;
    use std::io::{self, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::thread;
    use std::time::Duration;

    use super::AcquireResult;

    pub struct InstanceGuard {
        listener: UnixListener,
        path: PathBuf,
    }

    impl InstanceGuard {
        pub fn spawn_wake_listener<F>(&self, callback: F) -> io::Result<()>
        where
            F: Fn() + Send + 'static,
        {
            let listener = self.listener.try_clone()?;
            thread::Builder::new()
                .name("agent-hub-desktop-wake".to_owned())
                .spawn(move || {
                    for stream in listener.incoming() {
                        if stream.is_ok() {
                            callback();
                        } else {
                            break;
                        }
                    }
                })?;
            Ok(())
        }
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    pub fn socket_path(port: u16) -> PathBuf {
        std::env::temp_dir().join(format!("agent-hub-desktop-{port}.sock"))
    }

    pub fn acquire(port: u16) -> io::Result<AcquireResult> {
        let path = socket_path(port);
        if let Ok(mut stream) = UnixStream::connect(&path) {
            let _ = stream.write_all(b"wake\n");
            return Ok(AcquireResult::AlreadyRunning { woke: true });
        }
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        match UnixListener::bind(&path) {
            Ok(listener) => Ok(AcquireResult::Primary(InstanceGuard { listener, path })),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                Ok(AcquireResult::AlreadyRunning {
                    woke: wake_primary(port),
                })
            }
            Err(error) => Err(error),
        }
    }

    pub fn wake_primary(port: u16) -> bool {
        let path = socket_path(port);
        for attempt in 0..40 {
            if let Ok(mut stream) = UnixStream::connect(&path) {
                return stream.write_all(b"wake\n").is_ok();
            }
            if attempt < 39 {
                thread::sleep(Duration::from_millis(25));
            }
        }
        false
    }
}

pub use platform::{InstanceGuard, acquire, wake_primary};

#[cfg(test)]
mod tests {
    use super::{mutex_name, wake_event_name};

    #[test]
    fn object_names_are_local_and_distinct_per_port() {
        assert_eq!(mutex_name(7788), r"Local\AgentHubDesktop_7788");
        assert_eq!(wake_event_name(7788), r"Local\AgentHubDesktop_7788_Wake");
        assert_ne!(mutex_name(7788), mutex_name(7789));
        assert_ne!(mutex_name(7788), wake_event_name(7788));
    }
}
