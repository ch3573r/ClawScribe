//! Bounded, cancellable supervision for one-shot summary CLIs.
use std::{
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

const DRAIN_GRACE: Duration = Duration::from_secs(2);
const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const STDERR_LIMIT: usize = 256 * 1024;

#[derive(Clone, Copy)]
pub(super) struct ProcessMessages {
    pub(super) name: &'static str,
    pub(super) not_installed: &'static str,
    pub(super) generic_error: &'static str,
}

#[cfg_attr(test, derive(Debug))]
pub(super) struct ProcessOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

/// The detached supervisor retains the temp directory, job and child until wait() completes,
/// even if its caller disappears. No reader task or unbounded output buffer survives it.
pub(super) async fn run(
    messages: ProcessMessages,
    mut command: Command,
    prepare_command: fn(&mut Command, &Path) -> Result<(), String>,
    scratch: tempfile::TempDir,
    input: String,
    token: CancellationToken,
    deadline: Instant,
) -> Result<ProcessOutput, String> {
    let owned = token.child_token();
    let guard = owned.clone().drop_guard();
    let task = tokio::spawn(async move {
        if owned.is_cancelled() {
            return Err(format!("{} request cancelled", messages.name));
        }
        if Instant::now() >= deadline {
            return Err(format!("{} timed out. Try again", messages.name));
        }
        command
            .current_dir(scratch.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        prepare_command(&mut command, scratch.path())?;
        #[cfg(windows)]
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let supervision_error = || format!("Could not supervise {}", messages.name);
        let job = job::Job::new().map_err(|_| supervision_error())?;
        let mut child = command.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                messages.not_installed.to_string()
            } else {
                format!("Could not start {}. Check Program path", messages.name)
            }
        })?;
        let pid = match child.id() {
            Some(pid) => pid,
            None => {
                let _ = child.start_kill();
                drop(job);
                let _ = child.wait().await;
                return Err(messages.generic_error.into());
            }
        };
        let assigned = job.assign(pid);
        let result = async {
            assigned.map_err(|_| supervision_error())?;
            let mut stdin = child.stdin.take().ok_or(messages.generic_error)?;
            let stdout = child.stdout.take().ok_or(messages.generic_error)?;
            let stderr = child.stderr.take().ok_or(messages.generic_error)?;
            let exchange = async {
                let mut stdout_bytes = Vec::new();
                let mut stderr_bytes = Vec::new();
                let write = async {
                    if let Err(error) = stdin.write_all(input.as_bytes()).await {
                        // An auth/option failure may close stdin early. Preserve its sanitized
                        // status instead of replacing it with a generic broken-pipe error.
                        if error.kind() != std::io::ErrorKind::BrokenPipe { return Err(messages.generic_error.to_string()); }
                    }
                    drop(stdin);
                    Ok::<_, String>(())
                };
                let status = {
                    let io = async {
                        tokio::try_join!(
                            write,
                            read_bounded(messages.generic_error, stdout, OUTPUT_LIMIT, &mut stdout_bytes),
                            read_bounded(messages.generic_error, stderr, STDERR_LIMIT, &mut stderr_bytes)
                        )?;
                        Ok::<_, String>(())
                    };
                    tokio::pin!(io);
                    tokio::select! { biased;
                        result = &mut io => {
                            result?;
                            child.wait().await.map_err(|_| messages.generic_error.to_string())?
                        }
                        status = child.wait() => {
                            let status = status.map_err(|_| messages.generic_error.to_string())?;
                            // A descendant can retain either pipe after the direct child exits.
                            // Drop pending I/O after a short drain, retaining its bounded buffers.
                            if let Ok(result) = tokio::time::timeout(DRAIN_GRACE, &mut io).await {
                                result?;
                            }
                            status
                        }
                    }
                };
                Ok(ProcessOutput { status, stdout: stdout_bytes, stderr: stderr_bytes })
            };
            tokio::select! { biased;
                _ = owned.cancelled() => Err(format!("{} request cancelled", messages.name)),
                _ = tokio::time::sleep_until(deadline) => Err(format!("{} timed out. Try again", messages.name)),
                result = exchange => result,
            }
        }.await;
        if result.is_err() {
            let _ = child.start_kill();
        }
        drop(job); // Kills descendants before temp directory removal, on success too.
        let _ = child.wait().await;
        #[cfg(test)]
        REAPED_PIDS.lock().unwrap().push(pid);
        // A process that was just ended can keep the folder busy for a moment on
        // Windows, and a single failed removal would leave it behind.
        let scratch_dir = scratch.path().to_path_buf();
        for _ in 0..60 {
            if tokio::fs::remove_dir_all(&scratch_dir).await.is_ok() || !scratch_dir.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        drop(scratch);
        result
    });
    let result = task.await.map_err(|_| messages.generic_error.to_string())?;
    guard.disarm();
    result
}
pub(super) async fn read_bounded(
    generic_error: &'static str,
    mut reader: impl tokio::io::AsyncRead + Unpin,
    limit: usize,
    bytes: &mut Vec<u8>,
) -> Result<(), String> {
    let mut buffer = [0; 8192];
    loop {
        // read() is cancellation-safe. Completed reads live outside this future,
        // so a drain timeout keeps every byte already read without detached tasks.
        let capacity = buffer.len().min(limit.saturating_sub(bytes.len()) + 1);
        let count = reader
            .read(&mut buffer[..capacity])
            .await
            .map_err(|_| generic_error)?;
        if count == 0 {
            return Ok(());
        }
        if count > limit - bytes.len() {
            return Err(format!("{generic_error}: Response exceeded the size limit"));
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
}

#[cfg(windows)]
mod job {
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{CloseHandle, HANDLE},
            System::{
                JobObjects::{
                    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
                    SetInformationJobObject, JOBOBJECT_BASIC_LIMIT_INFORMATION,
                    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                },
                Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE},
            },
        },
    };
    pub struct Job(HANDLE);
    // Exclusively owned job handle; Windows handles may be used by the supervisor thread.
    unsafe impl Send for Job {}
    impl Job {
        pub fn new() -> Result<Self, ()> {
            let job = Self(unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|_| ())?);
            let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &limits as *const _ as _,
                    std::mem::size_of_val(&limits) as u32,
                )
            }
            .map_err(|_| ())?;
            Ok(job)
        }
        pub fn assign(&self, pid: u32) -> Result<(), ()> {
            let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) }
                .map_err(|_| ())?;
            let result = unsafe { AssignProcessToJobObject(self.0, process) };
            let _ = unsafe { CloseHandle(process) };
            result.map_err(|_| ())
        }
    }
    impl Drop for Job {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}
#[cfg(not(windows))]
mod job {
    pub struct Job;
    impl Job {
        pub fn new() -> Result<Self, ()> {
            Ok(Self)
        }
        pub fn assign(&self, _: u32) -> Result<(), ()> {
            Ok(())
        }
    }
}

#[cfg(test)]
pub(super) static REAPED_PIDS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
