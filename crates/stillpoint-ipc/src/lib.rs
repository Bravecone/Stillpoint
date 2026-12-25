//! Robust Named-Pipe IPC and Windows Job-Object lifecycle management between
//! the lightweight resident tray host (~4 MB) and the on-demand, idle-unloadable
//! GPU capture worker.
//!
//! Guarantees:
//! - Process ownership via `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (no orphan workers)
//! - First-instance private pipe + `GetNamedPipeClientProcessId` verification
//! - Active-capture / pending-output busy guard (idle timeout NEVER interrupts work)
//! - Automatic crash detection & single transparent respawn/retry

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use stillpoint_core::{WorkerRequest, WorkerResponse};
use stillpoint_windows::{KillOnCloseJob, is_process_alive};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::core::PCWSTR;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);
/// How long a freshly spawned worker may take to open its pipe.
const WORKER_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Client-side connection used inside the `--worker` process.
pub struct WorkerPipeClient {
    reader: BufReader<File>,
    writer: File,
}

impl WorkerPipeClient {
    pub fn connect(pipe_name: &str, timeout: Duration) -> Result<Self, String> {
        let deadline = Instant::now() + timeout;
        loop {
            match OpenOptions::new().read(true).write(true).open(pipe_name) {
                Ok(file) => {
                    let writer = file
                        .try_clone()
                        .map_err(|e| format!("Failed cloning pipe handle: {e}"))?;
                    return Ok(Self {
                        reader: BufReader::new(file),
                        writer,
                    });
                }
                Err(e) => {
                    if Instant::now() >= deadline {
                        return Err(format!("Failed connecting to worker pipe '{pipe_name}': {e}"));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    pub fn recv_request(&mut self) -> Result<Option<WorkerRequest>, String> {
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .map_err(|e| format!("Pipe read_line failed: {e}"))?;
        if n == 0 {
            return Ok(None);
        }
        let req = serde_json::from_str::<WorkerRequest>(line.trim())
            .map_err(|e| format!("Invalid WorkerRequest JSON: {e}"))?;
        Ok(Some(req))
    }

    pub fn send_response(&mut self, resp: &WorkerResponse) -> Result<(), String> {
        let mut json = serde_json::to_string(resp)
            .map_err(|e| format!("Serialize WorkerResponse failed: {e}"))?;
        json.push('\n');
        self.writer
            .write_all(json.as_bytes())
            .map_err(|e| format!("Pipe write failed: {e}"))?;
        self.writer
            .flush()
            .map_err(|e| format!("Pipe flush failed: {e}"))?;
        Ok(())
    }
}

struct RunningWorker {
    child: Child,
    pid: u32,
    reader: BufReader<File>,
    writer: File,
    started_at: Instant,
    last_activity: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    Unloaded,
    Warm { pid: u32, idle_secs: u64 },
    Busy { pid: u32 },
}

/// Manages an on-demand, Job-Object-owned capture worker process.
pub struct WorkerManager {
    exe_path: PathBuf,
    job: KillOnCloseJob,
    worker: Option<RunningWorker>,
    busy: bool,
    /// PID of the live worker (0 = none), readable without the manager lock.
    live_pid: Arc<AtomicU32>,
    pub total_spawns: u64,
    pub crash_recoveries: u64,
    pub idle_unloads: u64,
}

impl WorkerManager {
    pub fn new(exe_path: PathBuf) -> Result<Self, String> {
        let job = KillOnCloseJob::create()?;
        Ok(Self {
            exe_path,
            job,
            worker: None,
            busy: false,
            live_pid: Arc::new(AtomicU32::new(0)),
            total_spawns: 0,
            crash_recoveries: 0,
            idle_unloads: 0,
        })
    }

    pub fn state(&self) -> WorkerState {
        match &self.worker {
            None => WorkerState::Unloaded,
            Some(w) if self.busy => WorkerState::Busy { pid: w.pid },
            Some(w) => WorkerState::Warm {
                pid: w.pid,
                idle_secs: w.last_activity.elapsed().as_secs(),
            },
        }
    }

    /// Shared worker PID (0 = none). A capture holds the manager lock until the user is
    /// done, so the UI thread watches the worker through this instead.
    pub fn live_pid(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.live_pid)
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// Returns the running worker PID if warm (useful for diagnostics/tests).
    pub fn worker_pid(&self) -> Option<u32> {
        self.worker.as_ref().map(|w| w.pid)
    }

    /// Checks whether the worker has unexpectedly exited while idle.
    fn reap_if_dead(&mut self) -> bool {
        let dead = if let Some(w) = self.worker.as_mut() {
            matches!(w.child.try_wait(), Ok(Some(_)))
        } else {
            false
        };
        if dead {
            self.live_pid.store(0, Ordering::SeqCst);
            self.worker = None;
            return true;
        }
        false
    }

    /// Spawns a fresh Job-Object-owned worker and verifies its PID over a private first-instance pipe.
    pub fn ensure_warm(&mut self) -> Result<Duration, String> {
        self.reap_if_dead();
        if self.worker.is_some() {
            return Ok(Duration::ZERO);
        }

        let t0 = Instant::now();
        let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let host_pid = std::process::id();
        let pipe_name = format!(r"\\.\pipe\Stillpoint.Worker.{host_pid}.{seq}");
        let wide_pipe = to_wide_null(&pipe_name);

        let pipe_handle: HANDLE = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide_pipe.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                65536,
                65536,
                0,
                None,
            )
        };
        if pipe_handle.is_invalid() {
            return Err(format!("CreateNamedPipeW('{pipe_name}') failed"));
        }

        let mut child = match Command::new(&self.exe_path)
            .arg("--worker")
            .arg("--pipe")
            .arg(&pipe_name)
            .arg("--parent-pid")
            .arg(host_pid.to_string())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(pipe_handle);
                }
                return Err(format!(
                    "Failed spawning capture worker '{}': {e}",
                    self.exe_path.display()
                ));
            }
        };

        let child_pid = child.id();
        if let Err(e) = self.job.assign_process_raw(child.as_raw_handle() as isize) {
            let _ = child.kill();
            let _ = child.wait();
            unsafe {
                let _ = CloseHandle(pipe_handle);
            }
            return Err(e);
        }

        // Wait for our spawned worker to connect to the named pipe. The wait itself cannot
        // time out, so a watchdog connects in the worker's place if it never does; the PID
        // check below then rejects that connection.
        let connected = Arc::new(AtomicBool::new(false));
        let watchdog = {
            let connected = Arc::clone(&connected);
            let pipe_name = pipe_name.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + WORKER_CONNECT_TIMEOUT;
                while Instant::now() < deadline && is_process_alive(child_pid) {
                    if connected.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::park_timeout(Duration::from_millis(100));
                }
                if !connected.load(Ordering::SeqCst) {
                    let _ = OpenOptions::new().read(true).write(true).open(&pipe_name);
                }
            })
        };
        let connect_res = unsafe { ConnectNamedPipe(pipe_handle, None) };
        connected.store(true, Ordering::SeqCst);
        watchdog.thread().unpark();
        if let Err(e) = connect_res {
            let code = (e.code().0 as u32) & 0xFFFF;
            if code != ERROR_PIPE_CONNECTED.0 {
                let _ = child.kill();
                let _ = child.wait();
                unsafe {
                    let _ = CloseHandle(pipe_handle);
                }
                return Err(format!("ConnectNamedPipe failed: {e}"));
            }
        }

        // Security check: confirm the connected client PID is literally our spawned child!
        let mut client_pid = 0u32;
        if unsafe { GetNamedPipeClientProcessId(pipe_handle, &mut client_pid).is_err() }
            || client_pid != child_pid
        {
            let _ = child.kill();
            let _ = child.wait();
            unsafe {
                let _ = CloseHandle(pipe_handle);
            }
            return Err(format!(
                "Pipe client PID mismatch (expected {child_pid}, got {client_pid})"
            ));
        }

        let file = unsafe { File::from_raw_handle(pipe_handle.0 as _) };
        let writer = file
            .try_clone()
            .map_err(|e| format!("Failed cloning server pipe handle: {e}"))?;

        let now = Instant::now();
        self.worker = Some(RunningWorker {
            child,
            pid: child_pid,
            reader: BufReader::new(file),
            writer,
            started_at: now,
            last_activity: now,
        });
        self.live_pid.store(child_pid, Ordering::SeqCst);
        self.total_spawns += 1;
        Ok(t0.elapsed())
    }

    fn send_once(&mut self, req: &WorkerRequest) -> Result<WorkerResponse, String> {
        let w = self.worker.as_mut().ok_or("No running worker")?;
        let mut payload =
            serde_json::to_string(req).map_err(|e| format!("Serialize request failed: {e}"))?;
        payload.push('\n');
        w.writer
            .write_all(payload.as_bytes())
            .map_err(|e| format!("Write to worker pipe failed: {e}"))?;
        w.writer
            .flush()
            .map_err(|e| format!("Flush worker pipe failed: {e}"))?;

        let mut line = String::new();
        let n = w
            .reader
            .read_line(&mut line)
            .map_err(|e| format!("Read from worker pipe failed: {e}"))?;
        if n == 0 {
            return Err("Worker closed IPC pipe unexpectedly".into());
        }
        w.last_activity = Instant::now();
        serde_json::from_str::<WorkerResponse>(line.trim())
            .map_err(|e| format!("Invalid WorkerResponse JSON: {e}"))
    }

    /// Executes a request with busy protection and automatic single-retry crash recovery.
    pub fn request(&mut self, req: &WorkerRequest) -> Result<(WorkerResponse, Duration, bool), String> {
        if self.busy {
            return Err("Capture worker is already handling an active request".into());
        }
        self.busy = true;
        let res = self.request_inner(req);
        self.busy = false;
        if let Some(w) = self.worker.as_mut() {
            w.last_activity = Instant::now();
        }
        res
    }

    fn request_inner(
        &mut self,
        req: &WorkerRequest,
    ) -> Result<(WorkerResponse, Duration, bool), String> {
        let was_dead_before = self.reap_if_dead();
        if was_dead_before {
            self.crash_recoveries += 1;
        }
        let spawn_dur = self.ensure_warm()?;

        match self.send_once(req) {
            Ok(resp) => Ok((resp, spawn_dur, was_dead_before)),
            Err(_first_err) => {
                // Worker crashed mid-call or pipe broke: tear down, count recovery, respawn once!
                self.force_cleanup_dead_worker();
                self.crash_recoveries += 1;
                let respawn_dur = self.ensure_warm()?;
                let resp = self.send_once(req)?;
                Ok((resp, spawn_dur + respawn_dur, true))
            }
        }
    }

    fn force_cleanup_dead_worker(&mut self) {
        self.live_pid.store(0, Ordering::SeqCst);
        if let Some(mut w) = self.worker.take() {
            let _ = w.child.kill();
            let _ = w.child.wait();
        }
    }

    /// Gracefully shuts down the worker (giving pending output time to flush cleanly).
    pub fn unload_graceful(&mut self) -> bool {
        if self.busy {
            return false;
        }
        if self.worker.is_none() {
            return false;
        }
        self.live_pid.store(0, Ordering::SeqCst);
        if let Some(mut w) = self.worker.take() {
            // Don't read the reply: a stuck worker would block the tray's UI thread. Its exit
            // is the answer, and it has 2 s for that.
            if let Ok(mut line) = serde_json::to_string(&WorkerRequest::Shutdown) {
                line.push('\n');
                let _ = w.writer.write_all(line.as_bytes());
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match w.child.try_wait() {
                    Ok(Some(_)) => break,
                    _ if Instant::now() >= deadline => {
                        let _ = w.child.kill();
                        let _ = w.child.wait();
                        break;
                    }
                    _ => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        }
        true
    }

    /// Unloads the worker if idle for at least `idle_timeout` AND not busy.
    /// Returns `true` if an idle unload occurred.
    pub fn check_idle_unload(&mut self, idle_timeout: Duration) -> bool {
        if self.busy {
            return false;
        }
        let should_unload = match &self.worker {
            Some(w) => w.last_activity.elapsed() >= idle_timeout,
            None => false,
        };
        if should_unload && self.unload_graceful() {
            self.idle_unloads += 1;
            return true;
        }
        false
    }

    pub fn worker_uptime(&self) -> Option<Duration> {
        self.worker.as_ref().map(|w| w.started_at.elapsed())
    }
}

impl Drop for WorkerManager {
    fn drop(&mut self) {
        self.busy = false;
        let _ = self.unload_graceful();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_guard_prevents_idle_unload_during_active_capture() {
        let exe = std::env::current_exe().unwrap();
        let mut mgr = WorkerManager::new(exe).unwrap();
        mgr.busy = true;
        assert!(
            !mgr.check_idle_unload(Duration::ZERO),
            "Idle unload must never fire while busy=true"
        );
        assert!(
            !mgr.unload_graceful(),
            "Graceful unload must respect active capture busy guard"
        );
        mgr.busy = false;
    }

    /// Regression: the pipe wait had no timeout, so a worker that died before connecting
    /// left the capture lock held forever.
    #[test]
    fn worker_that_never_connects_is_an_error_not_a_hang() {
        // Ends at once, whatever its arguments are. (where.exe first searched the whole PATH.)
        let exe = PathBuf::from(std::env::var("SystemRoot").unwrap()).join(r"System32\hostname.exe");
        let mut mgr = WorkerManager::new(exe).unwrap();
        let t0 = Instant::now();
        assert!(mgr.ensure_warm().is_err());
        assert!(t0.elapsed() < Duration::from_secs(5), "took {:?}", t0.elapsed());
        assert_eq!(mgr.live_pid().load(Ordering::SeqCst), 0);
    }

    #[test]
    fn job_object_terminates_assigned_child_on_drop() {
        let job = KillOnCloseJob::create().unwrap();
        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn benign child");
        job.assign_process_raw(child.as_raw_handle() as isize)
            .expect("assign child to KillOnCloseJob");

        // Drop job -> Windows kernel must terminate the child immediately
        drop(job);

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut exited = false;
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if !exited {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(
            exited,
            "Child process assigned to KillOnCloseJob must terminate when Job handle drops"
        );
    }
}
