//! Unix child lifetime, the add-in's half: ask the kernel to kill this process when its parent dies.
#![allow(unsafe_code)]

use std::io;

/// Makes this process die when its parent does, for the add-in's SDK to call first thing at start.
///
/// Linux: `prctl(PR_SET_PDEATHSIG, SIGKILL)`, then a check that the parent is still `expected_parent` (the host pid from
/// the bootstrap line). The check closes the race where the host died between spawning this process and this call, in
/// which case the signal would never come: it returns `ErrorKind::NotConnected` and the caller must exit.
///
/// Caveats the host must respect:
/// - The kernel tracks the parent *thread*: if the host spawns the add-in from a thread that later ends, the add-in is
///   killed then. Spawn from a thread that lives as long as the host (the main or a long-lived supervisor thread).
/// - Inside a PID namespace where the host is outside it, `expected_parent` as the host sees it may differ from what
///   this process sees; pass `None` there to skip the check.
///
/// Other Unix (macOS, BSDs) has no such facility: a watcher thread polls the parent pid (`expected_parent`, or the
/// parent at the time of the call) every 250 ms and exits the process when it changes, which is how an orphan is
/// seen there. End of stream on the channel normally ends the add-in first, but a descriptor leaked into another
/// process can hold a pipe open after the host died (seen on macOS runners with parallel spawns), and then only this
/// ends it.
pub fn die_with_parent(expected_parent: Option<u32>) -> io::Result<()> {
    imp(expected_parent)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn imp(expected_parent: Option<u32>) -> io::Result<()> {
    // SAFETY: PR_SET_PDEATHSIG takes the signal number as its only argument; the remaining arguments are ignored (zero).
    let rc = unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if let Some(expected) = expected_parent
        && std::os::unix::process::parent_id() != expected
    {
        return Err(io::Error::new(io::ErrorKind::NotConnected, "the parent process is already gone"));
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn imp(expected_parent: Option<u32>) -> io::Result<()> {
    let parent = std::os::unix::process::parent_id();
    if let Some(expected) = expected_parent
        && parent != expected
    {
        return Err(io::Error::new(io::ErrorKind::NotConnected, "the parent process is already gone"));
    }
    // Already adopted by init (or launched by it): there is no parent to watch.
    if parent <= 1 {
        return Ok(());
    }
    std::thread::Builder::new().name("craft-parent-watch".into()).spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            if std::os::unix::process::parent_id() != parent {
                std::process::exit(0);
            }
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    mod linux {
        use super::*;
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        const ROLE: &str = "CRAFT_TRANSPORT_PDEATH_ROLE";
        const HELPER: &str = "pdeath::tests::linux::helper_process";

        /// Not a test: the processes of the tests below. Ignored so a normal run skips it; every role ends by itself
        /// after a minute.
        #[test]
        #[ignore = "helper process for the die_with_parent tests"]
        #[allow(clippy::zombie_processes)] // the leaf is deliberately left to be orphaned
        fn helper_process() {
            match std::env::var(ROLE).as_deref() {
                Ok("mid") => {
                    let mut leaf =
                        helper("leaf").env("CRAFT_TRANSPORT_PDEATH_PARENT", std::process::id().to_string()).stdout(Stdio::piped()).spawn().unwrap();
                    let ready = BufReader::new(leaf.stdout.take().unwrap()).lines().map_while(Result::ok).any(|l| l.contains("LEAF_READY"));
                    assert!(ready);
                    println!("LEAF {}", leaf.id());
                    // Returning ends this process, which is the leaf's parent.
                }
                Ok("leaf") => {
                    let parent: u32 = std::env::var("CRAFT_TRANSPORT_PDEATH_PARENT").unwrap().parse().unwrap();
                    die_with_parent(Some(parent)).unwrap();
                    println!("LEAF_READY");
                    std::thread::sleep(Duration::from_secs(60));
                }
                Ok("mismatch") => {
                    let err = die_with_parent(Some(u32::MAX)).unwrap_err();
                    assert_eq!(err.kind(), io::ErrorKind::NotConnected);
                }
                _ => {}
            }
        }

        fn helper(role: &str) -> Command {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args([HELPER, "--exact", "--ignored", "--test-threads=1", "--nocapture"]).env(ROLE, role).stderr(Stdio::null());
            cmd
        }

        /// A process that is gone or only a zombie (waiting for a reaper) has stopped running.
        fn stopped(pid: u32) -> bool {
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(stat) => stat.rsplit(')').next().is_some_and(|rest| rest.trim_start().starts_with('Z')),
                Err(_) => true,
            }
        }

        #[test]
        fn child_dies_when_its_parent_exits() {
            let mut mid = helper("mid").stdout(Stdio::piped()).spawn().unwrap();
            let leaf: Option<u32> = BufReader::new(mid.stdout.take().unwrap())
                .lines()
                .map_while(Result::ok)
                .find_map(|l| l.split_once("LEAF ").and_then(|(_, n)| n.trim().parse().ok()));
            let _ = mid.wait();
            let leaf = leaf.expect("the helper reported the leaf pid");
            let start = Instant::now();
            while !stopped(leaf) && start.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let died = stopped(leaf);
            if !died {
                let _ = Command::new("kill").args(["-9", &leaf.to_string()]).status();
            }
            assert!(died, "the leaf was killed when its parent exited");
        }

        #[test]
        fn a_different_parent_than_expected_is_reported() {
            let status = helper("mismatch").stdout(Stdio::null()).status().unwrap();
            assert!(status.success(), "die_with_parent returned NotConnected for a parent that is not the expected one");
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    #[test]
    fn other_unix_watches_the_parent_and_reports_a_different_one() {
        // The parent is alive for the whole test, so the watcher thread it starts never fires.
        assert!(die_with_parent(Some(std::os::unix::process::parent_id())).is_ok());
        assert!(die_with_parent(None).is_ok());
        let err = die_with_parent(Some(u32::MAX)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotConnected);
    }
}
