//! One supervised OS process tree: anonymous stdin lifeline, independent
//! process group (Unix) / Job Object (Windows), and bounded output capture.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::mpsc;

use super::logbuf::LogBuffer;
use super::supervisor::RunnerEvent;
use crate::harness::HarnessId;

/// How long the waiter lets output readers drain after the leader exits.
const READER_JOIN_GRACE: Duration = Duration::from_millis(750);
/// Individual captured lines are truncated to keep the ring buffer bounded.
const MAX_LOG_LINE_CHARS: usize = 4000;
/// Windows `CREATE_NO_WINDOW`: start console programs without a black box.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildExit {
    pub code: Option<i32>,
    pub success: bool,
    /// Unix signal number when the process was terminated by a signal.
    pub signal: Option<i32>,
    /// Human-readable summary such as `exit code 3` or `signal 15`.
    pub detail: String,
}

impl ChildExit {
    fn from_status(status: std::io::Result<std::process::ExitStatus>) -> Self {
        match status {
            Ok(status) => {
                let code = status.code();
                #[cfg(unix)]
                let signal = {
                    use std::os::unix::process::ExitStatusExt;
                    status.signal()
                };
                #[cfg(not(unix))]
                let signal: Option<i32> = None;
                let detail = match (code, signal) {
                    (Some(code), _) => format!("exit code {code}"),
                    (None, Some(signal)) => format!("signal {signal}"),
                    (None, None) => "unknown status".to_owned(),
                };
                Self {
                    code,
                    success: status.success(),
                    signal,
                    detail,
                }
            }
            Err(error) => Self {
                code: None,
                success: false,
                signal: None,
                detail: format!("wait failed: {error}"),
            },
        }
    }
}

/// Everything needed to launch one managed worker and report its exit.
pub(crate) struct SpawnRequest<'a> {
    pub(crate) id: HarnessId,
    pub(crate) generation: u64,
    pub(crate) program: &'a Path,
    pub(crate) args: &'a [OsString],
    pub(crate) envs: &'a [(String, String)],
    pub(crate) cwd: Option<&'a Path>,
    pub(crate) logs: Arc<Mutex<LogBuffer>>,
    pub(crate) events: mpsc::UnboundedSender<RunnerEvent>,
}

/// Handle to a running supervised process tree. Dropping it hard-kills the
/// whole tree (Unix process group / Windows Job Object) as a final safety net.
pub struct ManagedChild {
    pid: u32,
    /// Write end of the anonymous stdin pipe. Keeping it open is the parent
    /// lifeline: when the Hub process dies the kernel closes it, which sends
    /// EOF to bridge workers listening on stdin.
    stdin: Option<ChildStdin>,
    #[cfg(unix)]
    pgid: i32,
    #[cfg(windows)]
    job: windows_job::JobHandle,
}

impl ManagedChild {
    /// Spawn the worker with the cross-platform safety nets installed and a
    /// background waiter that reports its exit through `events`.
    pub(crate) async fn spawn(request: SpawnRequest<'_>) -> Result<Self, String> {
        let SpawnRequest {
            id,
            generation,
            program,
            args,
            envs,
            cwd,
            logs,
            events,
        } = request;
        let mut command = Command::new(program);
        command.args(args);
        for (key, value) in envs {
            command.env(key, value);
        }
        // A worker launched from inside a managed delivery session must not
        // inherit that session's single-package binding.
        for key in [
            "AGENT_HUB_WORK_PACKAGE_ID",
            "AGENT_HUB_SESSION_ID",
            "AGENT_HUB_INITIATIVE_ID",
        ] {
            command.env_remove(key);
        }
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        #[cfg(unix)]
        command.process_group(0);

        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", program.display()))?;
        let pid = child
            .id()
            .ok_or_else(|| "started worker has no pid".to_owned())?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        #[cfg(windows)]
        let job = {
            match windows_job::JobHandle::attach(pid) {
                Ok(job) => job,
                Err(error) => {
                    let _ = child.kill().await;
                    return Err(error);
                }
            }
        };
        #[cfg(unix)]
        let pgid = i32::try_from(pid).map_err(|_| "worker pid exceeds i32".to_owned())?;

        let stdout_task =
            stdout.map(|pipe| tokio::spawn(read_lines(pipe, logs.clone(), "stdout")));
        let stderr_task =
            stderr.map(|pipe| tokio::spawn(read_lines(pipe, logs.clone(), "stderr")));
        tokio::spawn(async move {
            let status = child.wait().await;
            let exit = ChildExit::from_status(status);
            let drain = async {
                if let Some(task) = stdout_task {
                    let _ = task.await;
                }
                if let Some(task) = stderr_task {
                    let _ = task.await;
                }
            };
            let _ = tokio::time::timeout(READER_JOIN_GRACE, drain).await;
            let _ = events.send(RunnerEvent::Exited {
                id,
                generation,
                exit,
            });
        });

        Ok(Self {
            pid,
            stdin,
            #[cfg(unix)]
            pgid,
            #[cfg(windows)]
            job,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Ask the worker tree to stop politely: SIGTERM to the Unix process
    /// group, or EOF on stdin on Windows (which workers treat as lifeline).
    pub fn graceful_stop(&mut self) {
        #[cfg(unix)]
        signal_group(self.pgid, SIGTERM);
        #[cfg(windows)]
        {
            self.stdin.take();
        }
    }

    /// Close the parent side of the stdin lifeline without signalling the
    /// process. Also used by tests to model a crashed Hub.
    pub fn close_lifeline(&mut self) {
        self.stdin.take();
    }

    /// Kill every process in the tree immediately.
    pub fn force_kill(&mut self) {
        #[cfg(unix)]
        signal_group(self.pgid, SIGKILL);
        #[cfg(windows)]
        windows_job::terminate(&self.job);
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        // On the normal path the leader has already exited; this sweep only
        // reaches descendants that tried to outlive it.
        self.force_kill();
        self.stdin.take();
    }
}

async fn read_lines<R>(reader: R, logs: Arc<Mutex<LogBuffer>>, stream: &'static str)
where
    R: AsyncRead + Unpin,
{
    let mut reader = BufReader::new(reader);
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer).await {
            Ok(0) => break,
            Ok(_) => {
                while matches!(buffer.last(), Some(b'\n') | Some(b'\r')) {
                    buffer.pop();
                }
                let mut line = String::from_utf8_lossy(&buffer).into_owned();
                if line.chars().count() > MAX_LOG_LINE_CHARS {
                    line = line.chars().take(MAX_LOG_LINE_CHARS).collect();
                }
                if let Ok(mut guard) = logs.lock() {
                    guard.push(stream, line);
                }
            }
            Err(_) => break,
        }
    }
}

#[cfg(unix)]
const SIGTERM: i32 = 15;
#[cfg(unix)]
const SIGKILL: i32 = 9;

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Signal the whole process group created by `Command::process_group(0)`:
/// a negative pid targets every member of the group, including grandchildren.
#[cfg(unix)]
fn signal_group(pgid: i32, signal: i32) {
    if pgid <= 0 {
        return;
    }
    unsafe {
        let _ = kill(-pgid, signal);
    }
}

#[cfg(windows)]
mod windows_job {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// Owned Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`:
    /// when the last handle closes (normal exit or hard crash of the Hub),
    /// the kernel terminates every process in the job.
    pub struct JobHandle(HANDLE);

    // SAFETY: a kernel handle value is not tied to the creating thread.
    unsafe impl Send for JobHandle {}
    unsafe impl Sync for JobHandle {}

    impl JobHandle {
        pub fn attach(pid: u32) -> Result<Self, String> {
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(format!(
                        "CreateJobObjectW failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                let job = JobHandle(job);
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) == 0
                {
                    return Err(format!(
                        "SetInformationJobObject failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if process.is_null() {
                    return Err(format!(
                        "OpenProcess({pid}) failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                let assigned = AssignProcessToJobObject(job.0, process);
                CloseHandle(process);
                if assigned == 0 {
                    return Err(format!(
                        "AssignProcessToJobObject({pid}) failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                Ok(job)
            }
        }
    }

    impl Drop for JobHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    pub fn terminate(job: &JobHandle) {
        unsafe {
            let _ = TerminateJobObject(job.0, 1);
        }
    }
}
