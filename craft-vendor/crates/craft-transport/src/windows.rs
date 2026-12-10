//! Windows backend (TRANSPORT.md 2b): two one-way byte-mode named pipes per launch.
//!
//! `<endpoint>-h2a` carries host to add-in, `<endpoint>-a2h` the other way. Two one-way pipes avoid the
//! deadlock a synchronous duplex handle has with one reader thread and one writer thread, and let the
//! add-in side be two plain files. The host side is overlapped so waiting for the client has a deadline.
#![allow(unsafe_code)]

use crate::{Peer, random_name, remaining, timed_out};
use std::ffi::{OsStr, c_void};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{GetTokenInformation, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND, ReadFile, SECURITY_IDENTIFICATION, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken, WaitForSingleObject};

const BUFFER_SIZE: u32 = 64 * 1024;

/// The server end of one pipe plus the event its overlapped operations signal.
#[derive(Debug)]
struct Pipe {
    handle: HANDLE,
    event: HANDLE,
}

// SAFETY: a kernel handle may be used from any thread. A Pipe is only used through `&self`/`&mut self` by one
// operation at a time (the host gives each pipe to exactly one thread), and each operation owns its OVERLAPPED.
unsafe impl Send for Pipe {}

impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: both handles are valid and owned by this value; no I/O is pending because every operation
        // waits for its completion (or cancels and drains it) before returning.
        unsafe {
            CloseHandle(self.handle);
            CloseHandle(self.event);
        }
    }
}

impl Pipe {
    fn create(name: &str, direction: u32, attrs: &SECURITY_ATTRIBUTES) -> io::Result<Pipe> {
        let wide = wide(name);
        // SAFETY: null attributes, name and initial state are valid arguments; a manual-reset event is required
        // because `wait` may look at it twice.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `wide` is NUL-terminated and outlives the call; `attrs` points to a live SECURITY_ATTRIBUTES whose
        // descriptor outlives the call. nMaxInstances = 1 and FIRST_PIPE_INSTANCE make creation fail if the name exists.
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                direction | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                BUFFER_SIZE,
                BUFFER_SIZE,
                0,
                attrs,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let err = io::Error::last_os_error();
            // SAFETY: `event` was created above and is not used again.
            unsafe { CloseHandle(event) };
            // A squatter that allows several instances gives ACCESS_DENIED (we asked for the first); one with a single
            // instance gives PIPE_BUSY.
            if matches!(err.raw_os_error(), Some(c) if c == ERROR_ACCESS_DENIED as i32 || c == ERROR_PIPE_BUSY as i32) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("cannot create pipe {name}: the name is already taken (another process may be squatting on it)"),
                ));
            }
            return Err(err);
        }
        Ok(Pipe { handle, event })
    }

    fn overlapped(&self) -> OVERLAPPED {
        OVERLAPPED { hEvent: self.event, ..OVERLAPPED::default() }
    }

    /// Waits for the operation started with `ov`, optionally only until `deadline`. On every path that returns while the
    /// operation may still be pending (timeout or a failed wait) it is cancelled and drained, so the kernel no longer
    /// touches `ov` or the caller's buffer when this returns.
    fn wait(&self, ov: &mut OVERLAPPED, deadline: Option<Instant>) -> io::Result<u32> {
        self.wait_on(self.event, ov, deadline)
    }

    /// `wait` on a chosen event handle (a test passes a bad one to make the wait itself fail).
    fn wait_on(&self, event: HANDLE, ov: &mut OVERLAPPED, deadline: Option<Instant>) -> io::Result<u32> {
        if let Some(deadline) = deadline {
            let millis = remaining(deadline).map_or(0, |d| d.as_micros().div_ceil(1000).min(u128::from(u32::MAX - 1)) as u32);
            // SAFETY: `event` is a handle value; an invalid one makes the call fail, which is handled below.
            let waited = unsafe { WaitForSingleObject(event, millis) };
            if waited != WAIT_OBJECT_0 {
                let err = if waited == WAIT_TIMEOUT { timed_out() } else { io::Error::last_os_error() };
                self.cancel_and_drain(ov);
                return Err(err);
            }
        }
        let mut transferred = 0u32;
        // SAFETY: `ov` was used for an operation on `handle`; bWait = TRUE blocks until it completes.
        if unsafe { GetOverlappedResult(self.handle, ov, &mut transferred, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(transferred)
    }

    fn cancel_and_drain(&self, ov: &mut OVERLAPPED) {
        let mut ignored = 0u32;
        // SAFETY: `ov` identifies the one operation this thread started on `handle`; cancelling it is always allowed.
        // The GetOverlappedResult that follows waits until the kernel is done with `ov`.
        unsafe {
            CancelIoEx(self.handle, ov);
            GetOverlappedResult(self.handle, ov, &mut ignored, 1);
        }
    }

    /// Waits for a client. `Ok(true)` when the client had already connected (`ERROR_PIPE_CONNECTED`, which is success).
    fn connect(&self, deadline: Instant) -> io::Result<bool> {
        let mut ov = self.overlapped();
        // SAFETY: `handle` is a pipe server handle opened with FILE_FLAG_OVERLAPPED and `ov` lives until `wait` returns.
        if unsafe { ConnectNamedPipe(self.handle, &mut ov) } == 0 {
            // SAFETY: reads the calling thread's last error, right after the failing call.
            match unsafe { GetLastError() } {
                ERROR_PIPE_CONNECTED => return Ok(true),
                ERROR_IO_PENDING => {}
                other => return Err(io::Error::from_raw_os_error(other as i32)),
            }
        }
        self.wait(&mut ov, Some(deadline))?;
        Ok(false)
    }

    fn client_pid(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: `handle` is a connected pipe server handle and `pid` is writable.
        if unsafe { GetNamedPipeClientProcessId(self.handle, &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid)
    }

    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize) as u32;
        let mut ov = self.overlapped();
        // SAFETY: `buf` is valid for `len` bytes and `ov` is live; both stay untouched until `wait` returns, which is
        // only after the read completed.
        let started = unsafe { ReadFile(self.handle, buf.as_mut_ptr().cast(), len, null_mut(), &mut ov) };
        let result = if started == 0 {
            // SAFETY: reads the calling thread's last error, right after the failing call.
            match unsafe { GetLastError() } {
                ERROR_IO_PENDING => self.wait(&mut ov, None),
                other => Err(io::Error::from_raw_os_error(other as i32)),
            }
        } else {
            self.wait(&mut ov, None)
        };
        match result {
            Ok(n) => Ok(n as usize),
            // The client closing its end is end of stream, not a failure.
            Err(e) if matches!(e.raw_os_error(), Some(c) if c == ERROR_BROKEN_PIPE as i32 || c == ERROR_HANDLE_EOF as i32) => Ok(0),
            Err(e) => Err(e),
        }
    }

    fn write(&self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize) as u32;
        let mut ov = self.overlapped();
        // SAFETY: `buf` is valid for `len` bytes and `ov` is live; both stay untouched until `wait` returns, which is
        // only after the write completed.
        let started = unsafe { WriteFile(self.handle, buf.as_ptr(), len, null_mut(), &mut ov) };
        if started == 0 {
            // SAFETY: reads the calling thread's last error, right after the failing call.
            match unsafe { GetLastError() } {
                ERROR_IO_PENDING => {}
                other => return Err(io::Error::from_raw_os_error(other as i32)),
            }
        }
        self.wait(&mut ov, None).map(|n| n as usize)
    }
}

#[derive(Debug)]
enum End {
    Server(Pipe),
    Client(File),
}

/// Bytes arriving from the peer. A peer that closed its end reads as end of stream.
#[derive(Debug)]
pub struct Reader(End);

/// Bytes going to the peer. Dropping it ends the peer's input.
#[derive(Debug)]
pub struct Writer(End);

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.0 {
            End::Server(pipe) => pipe.read(buf),
            End::Client(file) => file.read(buf),
        }
    }
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.0 {
            End::Server(pipe) => pipe.write(buf),
            End::Client(file) => file.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The host's half of a launch: both pipes created, nobody connected yet.
#[derive(Debug)]
pub struct Listener {
    host_to_addin: Pipe,
    addin_to_host: Pipe,
}

impl Listener {
    /// Creates both pipes. Returns the listener and the endpoint string to hand to the add-in. Fails with
    /// `ErrorKind::PermissionDenied` if either name already exists.
    pub fn create() -> io::Result<(Listener, String)> {
        Self::create_named(&format!(r"\\.\pipe\craft-{}", random_name()?))
    }

    fn create_named(endpoint: &str) -> io::Result<(Listener, String)> {
        let descriptor = SecurityDescriptor::user_only()?;
        let attrs =
            SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor.0, bInheritHandle: 0 };
        let host_to_addin = Pipe::create(&format!("{endpoint}-h2a"), PIPE_ACCESS_OUTBOUND, &attrs)?;
        let addin_to_host = Pipe::create(&format!("{endpoint}-a2h"), PIPE_ACCESS_INBOUND, &attrs)?;
        Ok((Listener { host_to_addin, addin_to_host }, endpoint.to_owned()))
    }

    /// Waits until the add-in has opened both pipes or `deadline` passes (`ErrorKind::TimedOut`). Both pipes must
    /// have been opened by the same process, else `ErrorKind::PermissionDenied`. The pipes allow one instance, so
    /// after this nobody else can connect.
    pub fn accept(self, deadline: Instant) -> io::Result<(Reader, Writer, Peer)> {
        self.host_to_addin.connect(deadline)?;
        self.addin_to_host.connect(deadline)?;
        let pid = self.host_to_addin.client_pid()?;
        if pid != self.addin_to_host.client_pid()? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the two pipes were opened by different processes"));
        }
        let Listener { host_to_addin, addin_to_host } = self;
        Ok((Reader(End::Server(addin_to_host)), Writer(End::Server(host_to_addin)), Peer { pid: Some(pid), uid: None }))
    }
}

/// Opens the pipes of a host's [`Listener::create`] endpoint.
pub fn connect(endpoint: &str) -> io::Result<(Reader, Writer)> {
    // Identification level stops a pipe server from impersonating this process.
    let open = |suffix: &str, read: bool| {
        OpenOptions::new().read(read).write(!read).security_qos_flags(SECURITY_IDENTIFICATION).open(format!("{endpoint}{suffix}"))
    };
    let reader = open("-h2a", true)?;
    let writer = open("-a2h", false)?;
    Ok((Reader(End::Client(reader)), Writer(End::Client(writer))))
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// `TOKEN_USER` of the current process, in 8-byte aligned storage (the SID it points to lives in the same buffer).
fn token_user() -> io::Result<Vec<u64>> {
    let mut token: HANDLE = null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing; `token` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut needed = 0u32;
    // SAFETY: a null buffer of length 0 asks for the required size, which is the documented way to size the call.
    unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed) };
    let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: `buf` is writable for the length passed.
    let ok = unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed) };
    let err = io::Error::last_os_error();
    // SAFETY: `token` was opened above and is not used again.
    unsafe { CloseHandle(token) };
    if ok == 0 { Err(err) } else { Ok(buf) }
}

fn sid_of(token_user: &[u64]) -> PSID {
    // SAFETY: `token_user` was filled in by GetTokenInformation(TokenUser), is 8-byte aligned and at least TOKEN_USER
    // sized; the SID pointer inside it points into the same buffer.
    unsafe { (*token_user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: `sid` is a valid SID and `text` is writable; the result is freed with LocalFree below.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    // SAFETY: `text` is a NUL-terminated UTF-16 string returned by ConvertSidToStringSidW.
    let string = unsafe {
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    };
    // SAFETY: the buffer came from ConvertSidToStringSidW, which documents LocalFree, and `text` is not used again.
    unsafe { LocalFree(text.cast::<c_void>()) };
    Ok(string)
}

/// A self-relative security descriptor allowing the current user and nobody else.
struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl SecurityDescriptor {
    fn user_only() -> io::Result<Self> {
        let user = token_user()?;
        // `P` stops inherited entries; the default pipe DACL would also grant read to Everyone and the anonymous account.
        // The Medium mandatory label with no-write/read/execute-up refuses Low-integrity (sandboxed) processes of the
        // same user, which the default label policy lets open the pipe for reading.
        let sddl = wide(&format!("D:P(A;;GA;;;{})S:(ML;;NWNRNX;;;ME)", sid_string(sid_of(&user))?));
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sddl` is NUL-terminated; `descriptor` is writable and is freed in Drop.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(SecurityDescriptor(descriptor))
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: the descriptor was allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW, which documents LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
        GetSecurityDescriptorControl, SE_DACL_PROTECTED,
    };

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    fn assert_only_user_ace(handle: HANDLE) {
        let user = token_user().unwrap();
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `handle` is a live pipe handle and the out-pointers are writable; the descriptor is freed below.
        let rc = unsafe {
            GetSecurityInfo(handle, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut dacl, null_mut(), &mut descriptor)
        };
        assert_eq!(rc, 0, "GetSecurityInfo failed");
        assert!(!dacl.is_null(), "the pipe has no DACL, which would mean everyone");

        let mut info = ACL_SIZE_INFORMATION::default();
        // SAFETY: `dacl` is valid until `descriptor` is freed; `info` is writable and its size is passed.
        let ok = unsafe { GetAclInformation(dacl, (&raw mut info).cast(), std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32, AclSizeInformation) };
        assert_ne!(ok, 0);
        assert_eq!(info.AceCount, 1, "exactly one ACE");

        let mut ace: *mut c_void = null_mut();
        // SAFETY: index 0 exists (AceCount is 1); `ace` is writable.
        assert_ne!(unsafe { GetAce(dacl, 0, &mut ace) }, 0);
        let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: GetAce returned a pointer to an ACE inside the live DACL; an allowed ACE is followed by its SID at SidStart.
        let (kind, same_sid) = unsafe { ((*ace).Header.AceType, EqualSid((&raw mut (*ace).SidStart).cast(), sid_of(&user))) };
        assert_eq!(kind, 0, "ACCESS_ALLOWED_ACE_TYPE");
        assert_ne!(same_sid, 0, "the one ACE is for the current user's SID");

        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: `descriptor` is valid and the out-pointers are writable.
        assert_ne!(unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) }, 0);
        assert_ne!(control & SE_DACL_PROTECTED, 0, "inheritance is blocked");
        // SAFETY: GetSecurityInfo documents LocalFree for the returned descriptor; nothing uses it afterwards.
        unsafe { LocalFree(descriptor) };
    }

    #[test]
    fn dacl_is_the_user_sid_only_on_both_pipes() {
        let (listener, _) = Listener::create().unwrap();
        assert_only_user_ace(listener.host_to_addin.handle);
        assert_only_user_ace(listener.addin_to_host.handle);
    }

    #[test]
    fn a_failed_wait_cancels_the_pending_operation() {
        let (listener, _) = Listener::create().unwrap();
        let pipe = &listener.host_to_addin;
        let mut ov = pipe.overlapped();
        // SAFETY: a pipe server handle opened for overlapped I/O and an OVERLAPPED that lives past the wait below.
        let started = unsafe { ConnectNamedPipe(pipe.handle, &mut ov) };
        assert_eq!(started, 0);
        // A null handle can never name another object (unlike a closed handle's value, which another thread may be
        // given at once): WaitForSingleObject fails immediately with ERROR_INVALID_HANDLE while the connect is pending.
        let invalid: HANDLE = null_mut();
        let err = pipe.wait_on(invalid, &mut ov, Some(Instant::now() + Duration::from_secs(5))).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(6), "ERROR_INVALID_HANDLE, not a timeout: {err}");
        const STATUS_PENDING: usize = 0x103;
        assert_ne!(ov.Internal, STATUS_PENDING, "the operation is no longer pending, so `ov` may be freed");
    }

    #[test]
    fn pipes_carry_a_medium_mandatory_label() {
        use windows_sys::Win32::Security::{ACL_SIZE_INFORMATION, AclSizeInformation, GetAce, GetAclInformation, SYSTEM_MANDATORY_LABEL_ACE};
        let (listener, _) = Listener::create().unwrap();
        for handle in [listener.host_to_addin.handle, listener.addin_to_host.handle] {
            let mut sacl: *mut ACL = null_mut();
            let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
            const LABEL_SECURITY_INFORMATION: u32 = 0x10;
            // SAFETY: `handle` is a live pipe handle and the out-pointers are writable; the descriptor is freed below.
            let rc = unsafe {
                GetSecurityInfo(handle, SE_KERNEL_OBJECT, LABEL_SECURITY_INFORMATION, null_mut(), null_mut(), null_mut(), &mut sacl, &mut descriptor)
            };
            assert_eq!(rc, 0);
            assert!(!sacl.is_null(), "a label exists");
            let mut info = ACL_SIZE_INFORMATION::default();
            // SAFETY: `sacl` is valid until the descriptor is freed; `info` is writable with its size passed.
            let ok =
                unsafe { GetAclInformation(sacl, (&raw mut info).cast(), std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32, AclSizeInformation) };
            assert_ne!(ok, 0);
            assert_eq!(info.AceCount, 1);
            let mut ace: *mut c_void = null_mut();
            // SAFETY: index 0 exists; `ace` is writable.
            assert_ne!(unsafe { GetAce(sacl, 0, &mut ace) }, 0);
            let ace = ace.cast::<SYSTEM_MANDATORY_LABEL_ACE>();
            // SAFETY: GetAce returned an ACE inside the live SACL; a label ACE has Header, Mask and the SID at SidStart.
            let (kind, mask, sid) = unsafe { ((*ace).Header.AceType, (*ace).Mask, sid_string((&raw mut (*ace).SidStart).cast()).unwrap()) };
            assert_eq!(kind, 0x11, "SYSTEM_MANDATORY_LABEL_ACE_TYPE");
            assert_eq!(mask, 0x7, "NO_WRITE_UP | NO_READ_UP | NO_EXECUTE_UP");
            assert_eq!(sid, "S-1-16-8192", "Medium integrity");
            // SAFETY: GetSecurityInfo documents LocalFree for the returned descriptor; nothing uses it afterwards.
            unsafe { LocalFree(descriptor) };
        }
    }

    #[test]
    fn squatting_on_the_name_makes_create_fail_and_says_so() {
        let (_first, endpoint) = Listener::create().unwrap();
        let err = Listener::create_named(&endpoint).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("squatting"), "{err}");
    }

    #[test]
    fn squatter_allowing_many_instances_is_refused_too() {
        let base = format!(r"\\.\pipe\craft-test-{}", random_name().unwrap());
        // A hostile process creating the -h2a name first, with the usual 255 instances and a default DACL.
        let wide_name = wide(&format!("{base}-h2a"));
        // SAFETY: `wide_name` is NUL-terminated and outlives the call; null security attributes are allowed.
        let squatter = unsafe { CreateNamedPipeW(wide_name.as_ptr(), PIPE_ACCESS_OUTBOUND, PIPE_TYPE_BYTE | PIPE_WAIT, 255, 4096, 4096, 0, null()) };
        assert_ne!(squatter, INVALID_HANDLE_VALUE);
        let err = Listener::create_named(&base).unwrap_err();
        // SAFETY: `squatter` was created above and is not used again.
        unsafe { CloseHandle(squatter) };
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err:?}");
        assert!(err.to_string().contains("squatting"), "{err}");
    }

    #[test]
    fn client_that_connected_first_is_a_success_not_an_error() {
        let (listener, endpoint) = Listener::create().unwrap();
        let (_cr, _cw) = connect(&endpoint).unwrap();
        // The client is already attached, so ConnectNamedPipe answers ERROR_PIPE_CONNECTED.
        assert!(listener.host_to_addin.connect(soon()).unwrap());
        assert!(listener.addin_to_host.connect(soon()).unwrap());
        let (_r, _w, peer) = listener.accept(soon()).unwrap();
        assert_eq!(peer.pid, Some(std::process::id()));
    }

    #[test]
    fn accept_waits_for_a_late_client() {
        let (listener, endpoint) = Listener::create().unwrap();
        let client = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let (mut r, mut w) = connect(&endpoint).unwrap();
            w.write_all(b"ping").unwrap();
            let mut buf = [0u8; 4];
            r.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"pong");
        });
        let (mut r, mut w, _) = listener.accept(soon()).unwrap();
        let mut buf = [0u8; 4];
        r.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
        w.write_all(b"pong").unwrap();
        client.join().unwrap();
        assert_eq!(r.read(&mut buf).unwrap(), 0, "client exit reads as end of stream");
    }

    #[test]
    fn accept_times_out() {
        let (listener, _endpoint) = Listener::create().unwrap();
        let start = Instant::now();
        let err = listener.accept(start + Duration::from_millis(150)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(100) && took < Duration::from_secs(5), "{took:?}");
    }

    #[test]
    fn accept_times_out_when_only_one_pipe_is_opened() {
        let (listener, endpoint) = Listener::create().unwrap();
        let _only_h2a = OpenOptions::new().read(true).security_qos_flags(SECURITY_IDENTIFICATION).open(format!("{endpoint}-h2a")).unwrap();
        let err = listener.accept(Instant::now() + Duration::from_millis(150)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn remote_open_through_smb_is_refused() {
        let (listener, endpoint) = Listener::create().unwrap();
        let remote = endpoint.replacen(r"\\.\pipe\", r"\\localhost\pipe\", 1);
        assert_ne!(remote, endpoint);
        let err = OpenOptions::new().read(true).open(format!("{remote}-h2a")).expect_err("a remote open must not reach the pipe");
        eprintln!("remote open refused with: {err}");
        // Nothing connected, whatever the refusal looked like.
        assert_eq!(listener.accept(Instant::now() + Duration::from_millis(100)).unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn dropping_the_client_reads_as_eof_and_writes_fail() {
        let (listener, endpoint) = Listener::create().unwrap();
        let (cr, cw) = connect(&endpoint).unwrap();
        let (mut r, mut w, _) = listener.accept(soon()).unwrap();
        drop(cw);
        let mut buf = [0u8; 8];
        assert_eq!(r.read(&mut buf).unwrap(), 0);
        drop(cr);
        let err = w.write_all(b"x").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn dropping_the_host_reads_as_eof_for_the_client() {
        let (listener, endpoint) = Listener::create().unwrap();
        let (mut cr, _cw) = connect(&endpoint).unwrap();
        let (r, w, _) = listener.accept(soon()).unwrap();
        drop(w);
        drop(r);
        let mut buf = [0u8; 8];
        assert_eq!(cr.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn reader_and_writer_work_from_two_threads_at_once() {
        let (listener, endpoint) = Listener::create().unwrap();
        let (mut cr, mut cw) = connect(&endpoint).unwrap();
        let (mut r, mut w, _) = listener.accept(soon()).unwrap();
        // The reader blocks waiting for data while the writer writes on the other pipe: the duplex-handle deadlock must not exist.
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 5];
            r.read_exact(&mut buf).unwrap();
            buf
        });
        std::thread::sleep(Duration::from_millis(100));
        w.write_all(b"hello").unwrap();
        let mut got = [0u8; 5];
        cr.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"hello");
        cw.write_all(b"world").unwrap();
        assert_eq!(&reader.join().unwrap(), b"world");
    }

    /// Not a test: the child process of `client_pid_is_the_connecting_process`. Ignored so a normal run skips it.
    #[test]
    #[ignore = "helper process for client_pid_is_the_connecting_process"]
    fn child_connect_and_wait() {
        let Ok(endpoint) = std::env::var("CRAFT_TRANSPORT_TEST_ENDPOINT") else { return };
        let (mut r, _w) = connect(&endpoint).unwrap();
        // Stays alive until the host drops its ends, then exits.
        let mut buf = [0u8; 1];
        assert_eq!(r.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn client_pid_is_the_connecting_process() {
        let (listener, endpoint) = Listener::create().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["windows::tests::child_connect_and_wait", "--exact", "--ignored", "--test-threads=1"])
            .env("CRAFT_TRANSPORT_TEST_ENDPOINT", &endpoint)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let accepted = listener.accept(soon());
        let expected = child.id();
        let result = accepted.map(|(r, w, peer)| {
            drop((r, w));
            peer
        });
        // Never leave the helper behind, pass or fail.
        let status = match child.try_wait() {
            Ok(Some(status)) => Some(status),
            _ => {
                std::thread::sleep(Duration::from_millis(500));
                let st = child.try_wait().ok().flatten();
                if st.is_none() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                st
            }
        };
        let peer = result.unwrap();
        assert_ne!(expected, std::process::id());
        assert_eq!(peer.pid, Some(expected));
        assert!(status.is_some_and(|s| s.success()), "the helper saw end of stream and exited cleanly: {status:?}");
    }
}
