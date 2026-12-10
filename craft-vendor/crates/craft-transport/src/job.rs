//! Windows child lifetime: a Job Object that kills its processes when the last handle to it closes.
#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::ptr::null;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

/// `GetExitCodeProcess` result for a process that has not exited.
const STILL_ACTIVE: u32 = 259;
const CREATE_SUSPENDED: u32 = 0x4;

/// A Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Every process [assigned](KillOnClose::assign) to it, and
/// every process those start afterwards, is killed when this value is dropped. If the host dies, Windows closes
/// the handle and the same happens, so an orphaned add-in (and anything it started) cannot outlive its host.
///
/// With plain `Command::spawn` + [`assign`](KillOnClose::assign) the child runs for a moment outside the job, and a
/// grandchild it starts in that moment is never in it. Use [`spawn_in_job`], which starts the child suspended,
/// assigns it and only then lets it run. The job is not inheritable and the child cannot leave it (no breakaway flag).
#[derive(Debug)]
pub struct KillOnClose(HANDLE);

// SAFETY: a job handle is a kernel handle usable from any thread; the only operations are assign (thread-safe in the
// kernel) and close on drop.
unsafe impl Send for KillOnClose {}
// SAFETY: as above, `assign` takes `&self` and the kernel serialises concurrent assignments.
unsafe impl Sync for KillOnClose {}

impl KillOnClose {
    pub fn new() -> io::Result<Self> {
        // SAFETY: null attributes (not inheritable, default security) and a null name (anonymous job) are valid.
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // Owned from here, so an error below still closes the handle.
        let this = KillOnClose(job);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job` is a live job handle and `info` is a fully initialised extended-limit structure of the size passed.
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(this)
    }

    /// Puts `child` in the job. A child that has already exited is not an error (there is nothing left to kill).
    pub fn assign(&self, child: &Child) -> io::Result<()> {
        let process = child.as_raw_handle();
        // SAFETY: `self.0` is a live job handle and `process` is the handle `child` owns, valid for this call.
        if unsafe { AssignProcessToJobObject(self.0, process) } != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        let mut code = 0u32;
        // SAFETY: `process` is a valid process handle owned by `child`; `code` is writable.
        if unsafe { GetExitCodeProcess(process, &mut code) } != 0 && code != STILL_ACTIVE {
            return Ok(());
        }
        Err(err)
    }
}

/// Spawns `command` inside `job` with nothing running outside it: the process is created suspended, assigned to the
/// job, and resumed only then, so even a grandchild started by the child's first instruction is in the job. Returns
/// the ordinary `std::process::Child` (with whatever pipes `command` asked for). `creation_flags` replaces what
/// `CommandExt::creation_flags` would have set (e.g. `CREATE_NO_WINDOW`); `CREATE_SUSPENDED` is added here. If
/// assigning or resuming fails the child is killed and the error returned.
pub fn spawn_in_job(command: &mut Command, job: &KillOnClose, creation_flags: u32) -> io::Result<Child> {
    spawn_suspended_in_job(command, job, creation_flags)?.resume()
}

/// The first half of [`spawn_in_job`]: the child exists, is in the job, and has not run a single instruction. Call
/// [`SuspendedChild::resume`] to let it run. Dropping it unresumed kills the child. Useful to put things in place
/// (a handshake, a log reader) before the child starts, and for tests.
pub fn spawn_suspended_in_job(command: &mut Command, job: &KillOnClose, creation_flags: u32) -> io::Result<SuspendedChild> {
    command.creation_flags(creation_flags | CREATE_SUSPENDED);
    let mut child = command.spawn()?;
    if let Err(e) = job.assign(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    Ok(SuspendedChild { child: Some(child) })
}

/// A child that is in its job but still suspended.
#[derive(Debug)]
pub struct SuspendedChild {
    child: Option<Child>,
}

impl SuspendedChild {
    pub fn id(&self) -> u32 {
        self.child.as_ref().map_or(0, Child::id)
    }

    /// The child, to take its pipes before it runs. It must not be waited on until resumed.
    pub fn child_mut(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
    }

    /// Lets the child run. Fails (and kills it) if its thread was not suspended, which would mean it had already been
    /// running outside the job's control.
    pub fn resume(mut self) -> io::Result<Child> {
        let mut child = self.child.take().ok_or_else(|| io::Error::other("already resumed"))?;
        match resume_threads(child.id()) {
            Ok(()) => Ok(child),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e)
            }
        }
    }
}

impl Drop for SuspendedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Resumes the threads of a process that was created suspended. Such a process has exactly one thread.
fn resume_threads(pid: u32) -> io::Result<()> {
    // SAFETY: a plain snapshot of all threads; the handle is closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut resumed = 0;
    let mut result = Ok(());
    let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..THREADENTRY32::default() };
    // SAFETY: `snapshot` is a live snapshot handle and `entry.dwSize` is set, as Thread32First requires.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: opens a thread by id with the one right ResumeThread needs; the handle is closed right after.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                result = Err(io::Error::last_os_error());
            } else {
                // SAFETY: `thread` is a live thread handle with THREAD_SUSPEND_RESUME access.
                match unsafe { ResumeThread(thread) } {
                    u32::MAX => result = Err(io::Error::last_os_error()),
                    // The previous suspend count: 1 means this call made it runnable. 0 means it was already running
                    // (so it may have run outside the job), and more than 1 means it is still suspended.
                    1 => resumed += 1,
                    other => result = Err(io::Error::other(format!("the thread's suspend count was {other}, not 1"))),
                }
                // SAFETY: `thread` was opened above and is not used again.
                unsafe { CloseHandle(thread) };
            }
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: `snapshot` was created above and is not used again.
    unsafe { CloseHandle(snapshot) };
    result?;
    if resumed == 0 {
        return Err(io::Error::other("the suspended process has no thread to resume"));
    }
    Ok(())
}

impl Drop for KillOnClose {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value and closed once; closing the last handle kills the job's processes.
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject};

    const ROLE: &str = "CRAFT_TRANSPORT_JOB_ROLE";
    const HELPER: &str = "job::tests::helper_process";

    /// Not a test: the child (and grandchild) of the tests below. Ignored so a normal run skips it. Every role ends by
    /// itself after a minute, so a failed test cannot leave a process behind for long.
    #[test]
    #[ignore = "helper process for the KillOnClose tests"]
    #[allow(clippy::zombie_processes)] // the grandchild is deliberately left for the job to kill
    fn helper_process() {
        let nap = || std::thread::sleep(Duration::from_secs(60));
        match std::env::var(ROLE).as_deref() {
            Ok(role @ ("parent" | "eager")) => {
                // "parent" waits for the go line so the grandchild starts only after the host assigned this process to
                // the job; "eager" starts it at once, which only `spawn_in_job` can put in the job reliably.
                if role == "parent" {
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line).unwrap();
                }
                let grandchild = Command::new(std::env::current_exe().unwrap())
                    .args([HELPER, "--exact", "--ignored", "--test-threads=1", "--nocapture"])
                    .env(ROLE, "sleeper")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                println!("GRANDCHILD {}", grandchild.id());
                std::io::stdout().flush().unwrap();
                nap();
            }
            Ok("sleeper") => nap(),
            Ok("exit") => {}
            _ => {}
        }
    }

    fn helper(role: &str) -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([HELPER, "--exact", "--ignored", "--test-threads=1", "--nocapture"]).env(ROLE, role).stderr(Stdio::null());
        cmd
    }

    /// Waits up to `limit` for the process to end; true if it did.
    fn gone(pid: u32, limit: Duration) -> bool {
        // SAFETY: plain OpenProcess; a failure (the process is already gone, or was never ours to open) returns null.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return true;
        }
        // SAFETY: `handle` is a live process handle with SYNCHRONIZE access.
        let waited = unsafe { WaitForSingleObject(handle, limit.as_millis() as u32) };
        // SAFETY: `handle` was opened above and is not used again.
        unsafe { CloseHandle(handle) };
        waited == WAIT_OBJECT_0
    }

    fn terminate(pid: u32) {
        // SAFETY: plain OpenProcess/TerminateProcess/CloseHandle on a handle opened here; failures are ignored (cleanup only).
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !handle.is_null() {
                TerminateProcess(handle, 1);
                CloseHandle(handle);
            }
        }
    }

    #[test]
    fn dropping_the_guard_kills_the_child_and_its_grandchild() {
        let job = KillOnClose::new().unwrap();
        let mut child = helper("parent").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        job.assign(&child).unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "go").unwrap();
        // libtest prints its own lines first; the helper line is the one with the marker, which libtest may print after its own text.
        let found = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .find_map(|l| l.split_once("GRANDCHILD ").map(|(_, n)| n.to_owned()));
        let Some(grandchild) = found.and_then(|n| n.trim().parse::<u32>().ok()) else {
            terminate(child.id());
            panic!("the helper did not report a grandchild pid");
        };

        assert!(child.try_wait().unwrap().is_none(), "the child is running before the guard drops");
        assert!(!gone(grandchild, Duration::from_millis(200)), "the grandchild is running before the guard drops");

        drop(job);
        let start = Instant::now();
        let child_ended = loop {
            if child.try_wait().unwrap().is_some() {
                break true;
            }
            if start.elapsed() > Duration::from_secs(10) {
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let grandchild_ended = gone(grandchild, Duration::from_secs(10));
        if !child_ended {
            let _ = child.kill();
        }
        if !grandchild_ended {
            terminate(grandchild);
        }
        let _ = child.wait();
        assert!(child_ended, "dropping the guard kills the child");
        assert!(grandchild_ended, "dropping the guard kills the grandchild too");
    }

    #[test]
    fn child_that_already_exited_is_fine() {
        let job = KillOnClose::new().unwrap();
        let mut child = helper("exit").stdout(Stdio::null()).spawn().unwrap();
        child.wait().unwrap();
        job.assign(&child).unwrap();
    }

    #[test]
    fn dropping_an_empty_guard_is_fine() {
        drop(KillOnClose::new().unwrap());
    }

    #[test]
    fn a_grandchild_started_at_once_by_a_child_from_spawn_in_job_is_in_the_job() {
        use std::sync::mpsc;
        use windows_sys::Win32::System::JobObjects::IsProcessInJob;
        let job = KillOnClose::new().unwrap();
        let mut cmd = helper("eager");
        cmd.stdout(Stdio::piped());
        let mut suspended = spawn_suspended_in_job(&mut cmd, &job, 0x0800_0000 /* CREATE_NO_WINDOW */).unwrap();

        // Before resume: the child is in the job and has produced nothing. Output would appear within tens of milliseconds
        // of a running helper, so 300 ms of silence shows it is suspended (and a missing CREATE_SUSPENDED fails here).
        let child = suspended.child_mut().unwrap();
        let mut in_job = 0;
        // SAFETY: `child` owns a live process handle and `job.0` is a live job handle; `in_job` is writable.
        assert_ne!(unsafe { IsProcessInJob(child.as_raw_handle(), job.0, &mut in_job) }, 0);
        assert_ne!(in_job, 0, "the suspended child is already in the job");
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "a suspended child prints nothing");

        let mut child = suspended.resume().unwrap();
        let grandchild = loop {
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok(line) => {
                    if let Some(n) = line.split_once("GRANDCHILD ").and_then(|(_, n)| n.trim().parse::<u32>().ok()) {
                        break n;
                    }
                }
                Err(_) => {
                    terminate(child.id());
                    panic!("the helper did not report a grandchild pid after resume");
                }
            }
        };
        assert!(!gone(grandchild, Duration::from_millis(200)));
        drop(job);
        let start = Instant::now();
        while child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let child_ended = child.try_wait().unwrap().is_some();
        let grandchild_ended = gone(grandchild, Duration::from_secs(10));
        if !child_ended {
            let _ = child.kill();
        }
        if !grandchild_ended {
            terminate(grandchild);
        }
        let _ = child.wait();
        assert!(child_ended && grandchild_ended, "child ended: {child_ended}, grandchild ended: {grandchild_ended}");
    }

    #[test]
    fn resuming_a_thread_that_was_never_suspended_is_an_error() {
        let mut running = helper("sleeper").stdout(Stdio::null()).spawn().unwrap();
        let err = resume_threads(running.id()).unwrap_err();
        let _ = running.kill();
        let _ = running.wait();
        assert!(err.to_string().contains("suspend count was 0"), "{err}");
    }

    #[test]
    fn dropping_a_suspended_child_kills_it() {
        let job = KillOnClose::new().unwrap();
        let suspended = spawn_suspended_in_job(&mut helper("sleeper"), &job, 0).unwrap();
        let pid = suspended.id();
        drop(suspended);
        assert!(gone(pid, Duration::from_secs(10)));
    }

    #[test]
    fn spawn_in_job_reports_a_missing_program_and_cleans_up() {
        let job = KillOnClose::new().unwrap();
        let err = spawn_in_job(&mut Command::new("Z:\\definitely\\not\\here.exe"), &job, 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
