//! Unix backend (TRANSPORT.md 2c): one stream socket inside a per-launch 0700 directory.
//!
//! Only the directory's mode keeps other users out; the socket file's own mode depends on the umask.
//! The peer's uid is checked as a second lock, and the listener, socket and directory are removed as
//! soon as one client has been accepted.
#![allow(unsafe_code)]

use crate::{Peer, random_name, remaining, timed_out};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// `sizeof(sockaddr_un.sun_path)`: 108 on Linux, 104 on macOS and the BSDs. The path needs a trailing NUL.
const SUN_PATH_SIZE: usize = if cfg!(any(target_os = "linux", target_os = "android")) { 108 } else { 104 };
const SOCKET_NAME: &str = "s";

/// The host's half of a launch: a bound, listening socket nobody else can reach.
#[derive(Debug)]
pub struct Listener {
    listener: UnixListener,
    dir: PathBuf,
}

/// Bytes arriving from the peer.
#[derive(Debug)]
pub struct Reader(UnixStream);

/// Bytes going to the peer. Dropping it ends the peer's input (end of stream) even while the [`Reader`] lives.
#[derive(Debug)]
pub struct Writer(UnixStream);

impl Listener {
    /// Creates the per-launch directory and socket. Returns the listener and the endpoint string (the socket path)
    /// to hand to the add-in.
    pub fn create() -> io::Result<(Listener, String)> {
        let bases: Vec<PathBuf> = ["XDG_RUNTIME_DIR", "TMPDIR"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
        create_with(&bases, SUN_PATH_SIZE - 1, base_is_safe)
    }

    /// Waits until one client connects or `deadline` passes (`ErrorKind::TimedOut`). The listener, socket file and
    /// directory are removed before this returns, whatever the outcome. A client whose uid is not ours is refused
    /// with `ErrorKind::PermissionDenied`.
    pub fn accept(self, deadline: Instant) -> io::Result<(Reader, Writer, Peer)> {
        self.listener.set_nonblocking(true)?;
        let stream = loop {
            match self.listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let left = remaining(deadline).ok_or_else(timed_out)?;
                    wait_readable(self.listener.as_raw_fd(), left)?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        };
        drop(self);
        // BSD and macOS accepted sockets inherit the listener's non-blocking flag; Linux's do not.
        stream.set_nonblocking(false)?;
        let peer = peer_of(&stream)?;
        let reader = stream.try_clone()?;
        Ok((Reader(reader), Writer(stream), peer))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.join(SOCKET_NAME));
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// Connects to the endpoint a host's [`Listener::create`] returned.
pub fn connect(endpoint: &str) -> io::Result<(Reader, Writer)> {
    let stream = UnixStream::connect(endpoint)?;
    let reader = stream.try_clone()?;
    Ok((Reader(reader), Writer(stream)))
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Write);
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// A base directory other users cannot tamper with: ours and not writable by group or others, or sticky (`+t`, like
/// `/tmp`), where nobody can rename or remove an entry they do not own. In an ordinary world-writable directory
/// another user could swap our per-launch directory for theirs between its creation and the `bind`.
fn mode_is_safe(owner: u32, mode: u32, euid: u32) -> bool {
    (owner == euid && mode & 0o022 == 0) || mode & 0o1000 != 0
}

fn base_is_safe(base: &Path) -> bool {
    // Follows a symlink on purpose: $XDG_RUNTIME_DIR is often one, and what matters is the directory it leads to.
    std::fs::metadata(base).is_ok_and(|m| m.is_dir() && mode_is_safe(m.uid(), m.mode(), euid()))
}

/// Directories to try, in order: each safe base that keeps `<base>/craft-<hex>/s` within `max_path`, then
/// `/tmp/craft-<uid>-<hex>`, which is short enough on every system.
fn candidate_dirs(bases: &[PathBuf], hex: &str, uid: u32, max_path: usize, safe: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = bases
        .iter()
        .filter(|b| b.is_absolute() && safe(b))
        .map(|b| b.join(format!("craft-{hex}")))
        .filter(|d| d.join(SOCKET_NAME).as_os_str().len() <= max_path)
        .collect();
    dirs.push(PathBuf::from("/tmp").join(format!("craft-{uid}-{hex}")));
    dirs
}

fn create_with(bases: &[PathBuf], max_path: usize, safe: impl Fn(&Path) -> bool) -> io::Result<(Listener, String)> {
    let hex = random_name()?;
    let mut last = io::Error::other("no directory for the socket");
    for dir in candidate_dirs(bases, &hex, euid(), max_path, safe) {
        match create_in(&dir) {
            Ok(listener) => {
                let endpoint = dir.join(SOCKET_NAME).to_string_lossy().into_owned();
                return Ok((listener, endpoint));
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn create_in(dir: &Path) -> io::Result<Listener> {
    std::fs::DirBuilder::new().mode(0o700).create(dir)?;
    // From here the directory exists; the Listener's Drop (or this cleanup) must remove it.
    let made = (|| {
        // mkdir applies the umask; make the mode exact, then verify what is really on disk.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        let meta = std::fs::symlink_metadata(dir)?;
        if !meta.is_dir() || meta.uid() != euid() || meta.mode() & 0o077 != 0 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the per-launch socket directory is not private to this user"));
        }
        let listener = UnixListener::bind(dir.join(SOCKET_NAME))?;
        // std listens with a backlog of 128; one client is all there is to accept.
        // SAFETY: listen on a socket this function owns; a repeated listen only changes the backlog.
        if unsafe { libc::listen(listener.as_raw_fd(), 1) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(listener)
    })();
    match made {
        Ok(listener) => Ok(Listener { listener, dir: dir.to_path_buf() }),
        Err(e) => {
            let _ = std::fs::remove_dir(dir);
            Err(e)
        }
    }
}

fn wait_readable(fd: RawFd, timeout: std::time::Duration) -> io::Result<()> {
    let millis = timeout.as_micros().div_ceil(1000).min(i32::MAX as u128) as libc::c_int;
    let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: `pfd` is one valid pollfd and nfds is 1; `fd` stays open for the call because the caller borrows the listener.
    let rc = unsafe { libc::poll(&mut pfd, 1, millis) };
    if rc < 0 {
        let e = io::Error::last_os_error();
        // EINTR: the caller loops and recomputes the time left.
        return if e.kind() == io::ErrorKind::Interrupted { Ok(()) } else { Err(e) };
    }
    Ok(())
}

fn peer_of(stream: &UnixStream) -> io::Result<Peer> {
    let (uid, pid) = peer_credentials(stream.as_raw_fd())?;
    if uid != euid() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("the connecting process runs as uid {uid}, not as this user")));
    }
    Ok(Peer { pid: pid.filter(|p| *p > 0).map(|p| p as u32), uid: Some(uid) })
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_credentials(fd: RawFd) -> io::Result<(u32, Option<i32>)> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is a writable ucred and `len` holds its size; the fd is a connected socket owned by the caller.
    let rc = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((cred.uid, Some(cred.pid)))
}

#[cfg(target_os = "freebsd")]
fn peer_credentials(fd: RawFd) -> io::Result<(u32, Option<i32>)> {
    // SAFETY: an all-zero xucred is a valid value of the plain-data struct; the kernel fills it in below.
    let mut cred: libc::xucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::xucred>() as libc::socklen_t;
    // SAFETY: `cred` is writable and `len` holds its size; the fd is a connected socket owned by the caller.
    let rc = unsafe { libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEERCRED, (&raw mut cred).cast(), &mut len) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: cr_pid shares its storage with a pointer-sized field the kernel leaves unused (FreeBSD 13+ fills the pid
    // in; older kernels leave it zero, which reads as "unknown").
    let pid = unsafe { cred.cr_pid__c_anonymous_union.cr_pid };
    Ok((cred.cr_uid, Some(pid)))
}

#[cfg(target_vendor = "apple")]
fn peer_credentials(fd: RawFd) -> io::Result<(u32, Option<i32>)> {
    let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0);
    // SAFETY: `uid` and `gid` are writable and the fd is a connected socket owned by the caller.
    if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((uid, local_peer_pid(fd)))
}

#[cfg(target_vendor = "apple")]
fn local_peer_pid(fd: RawFd) -> Option<i32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `pid` is a writable pid_t and `len` holds its size; the fd is a connected socket owned by the caller.
    let rc = unsafe { libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&raw mut pid).cast(), &mut len) };
    (rc == 0).then_some(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple", target_os = "freebsd")))]
compile_error!("craft-transport has no peer-credential support for this Unix");

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileTypeExt;
    use std::time::Duration;

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    #[test]
    fn directory_is_private_and_owned() {
        let (listener, endpoint) = Listener::create().unwrap();
        let dir = Path::new(&endpoint).parent().unwrap();
        let meta = std::fs::symlink_metadata(dir).unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
        assert_eq!(meta.mode() & 0o777, 0o700);
        assert_eq!(meta.uid(), euid());
        assert!(std::fs::symlink_metadata(&endpoint).unwrap().file_type().is_socket());
        assert!(dir.file_name().unwrap().to_str().unwrap().starts_with("craft-"));
        drop(listener);
        assert!(!dir.exists(), "dropping an unused listener removes its directory");
    }

    #[test]
    fn socket_and_directory_are_gone_after_accept_and_data_flows() {
        let (listener, endpoint) = Listener::create().unwrap();
        let dir = PathBuf::from(&endpoint).parent().unwrap().to_path_buf();
        let client = std::thread::spawn(move || {
            let (mut r, mut w) = connect(&endpoint).unwrap();
            w.write_all(b"ping").unwrap();
            let mut buf = [0u8; 4];
            r.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"pong");
            // Dropping the writer is end of stream for the host.
        });
        let (mut r, mut w, _peer) = listener.accept(soon()).unwrap();
        assert!(!dir.exists(), "no way left to connect once accept returned");
        let mut buf = [0u8; 4];
        r.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        w.write_all(b"pong").unwrap();
        client.join().unwrap();
        assert_eq!(r.read(&mut buf).unwrap(), 0, "peer exit reads as end of stream");
    }

    #[test]
    fn accept_times_out_and_cleans_up() {
        let (listener, endpoint) = Listener::create().unwrap();
        let dir = PathBuf::from(&endpoint).parent().unwrap().to_path_buf();
        let start = Instant::now();
        let err = listener.accept(start + Duration::from_millis(150)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(150) && took < Duration::from_secs(5), "{took:?}");
        assert!(!dir.exists());
    }

    #[test]
    fn peer_uid_and_pid_are_reported() {
        let (listener, endpoint) = Listener::create().unwrap();
        let client = std::thread::spawn(move || connect(&endpoint).unwrap());
        let (_r, _w, peer) = listener.accept(soon()).unwrap();
        let _keep = client.join().unwrap();
        assert_eq!(peer.uid, Some(euid()));
        assert_eq!(peer.pid, Some(std::process::id()));
    }

    #[test]
    fn long_base_falls_back_to_tmp() {
        let long = PathBuf::from(format!("/{}", "a".repeat(200)));
        let short = PathBuf::from("/tmp");
        let dirs = candidate_dirs(&[long.clone(), short.clone()], "0123456789abcdef0123456789abcdef", 1000, SUN_PATH_SIZE - 1, |_| true);
        assert_eq!(dirs[0], short.join("craft-0123456789abcdef0123456789abcdef"), "a base that fits is used, one that does not is skipped");
        assert_eq!(dirs.last().unwrap(), &PathBuf::from("/tmp/craft-1000-0123456789abcdef0123456789abcdef"));

        let only_long = candidate_dirs(&[long], "0123456789abcdef0123456789abcdef", 1000, SUN_PATH_SIZE - 1, |_| true);
        assert_eq!(only_long, vec![PathBuf::from("/tmp/craft-1000-0123456789abcdef0123456789abcdef")]);

        let relative = candidate_dirs(&[PathBuf::from("relative")], "ab", 7, SUN_PATH_SIZE - 1, |_| true);
        assert_eq!(relative, vec![PathBuf::from("/tmp/craft-7-ab")], "a relative base is never trusted");
    }

    #[test]
    fn long_base_end_to_end_still_binds() {
        let long = PathBuf::from(format!("/{}", "a".repeat(200)));
        let (listener, endpoint) = create_with(&[long], SUN_PATH_SIZE - 1, |_| true).unwrap();
        assert!(endpoint.starts_with(&format!("/tmp/craft-{}-", euid())), "{endpoint}");
        assert!(endpoint.len() < SUN_PATH_SIZE);
        let client = std::thread::spawn(move || connect(&endpoint).unwrap());
        let (_r, _w, _peer) = listener.accept(soon()).unwrap();
        let _keep = client.join().unwrap();
    }

    #[test]
    fn mode_rules_for_a_base_directory() {
        // (owner, mode, expected) with us as uid 1000.
        for (owner, mode, ok) in [
            (1000, 0o700, true),
            (1000, 0o755, true),
            (1000, 0o775, false),
            (1000, 0o777, false),
            (2000, 0o755, false),
            (2000, 0o777, false),
            (2000, 0o1777, true),
            (0, 0o1777, true),
            (1000, 0o1777, true),
        ] {
            assert_eq!(mode_is_safe(owner, mode, 1000), ok, "owner {owner} mode {mode:o}");
        }
    }

    #[test]
    fn an_unsafe_base_is_skipped_for_the_tmp_fallback() {
        let base = tempfile::tempdir().unwrap();
        let set_mode = |mode: u32| std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        set_mode(0o777);
        assert!(!base_is_safe(base.path()), "world-writable and not sticky");
        let (listener, endpoint) = create_with(&[base.path().to_path_buf()], SUN_PATH_SIZE - 1, base_is_safe).unwrap();
        assert!(endpoint.starts_with(&format!("/tmp/craft-{}-", euid())), "{endpoint}");
        drop(listener);
        set_mode(0o700);
        assert!(base_is_safe(base.path()));
        let (_listener, endpoint) = create_with(&[base.path().to_path_buf()], SUN_PATH_SIZE - 1, base_is_safe).unwrap();
        assert!(Path::new(&endpoint).starts_with(base.path()), "{endpoint}");
        set_mode(0o1777);
        assert!(base_is_safe(base.path()), "sticky");
    }
}
