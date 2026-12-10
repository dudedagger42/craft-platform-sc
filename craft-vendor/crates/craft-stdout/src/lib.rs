//! Protects the channel on stdio: [`take`] returns the process's original stdout as a file and
//! points descriptor 1 (Windows: the standard output handle) at stderr, so a `println!`, a C
//! `printf` or a library's output becomes a log line instead of bytes inside a frame stream.
//!
//! Only crate besides the transport that uses `unsafe`; one FFI call per block.

use std::fs::File;
use std::io;

/// The original stdout, as a file for the channel to write frames to. Call once, before any other
/// thread writes to stdout. Afterwards anything written to stdout goes to stderr.
pub fn take() -> io::Result<File> {
    imp::take()
}

/// Reads stdin up to and including the first newline, or `max` bytes, one `read` call per byte
/// straight from descriptor 0 (the Windows standard input handle): nothing is buffered in the
/// process afterwards, unlike `std::io::Stdin`, whose 8 KiB buffer keeps what it read for the life
/// of the process. For the bootstrap line, which holds the launch token. The vector is sized up
/// front so it never reallocates and leaves a copy behind; wipe it when done.
pub fn read_stdin_line(max: usize) -> std::io::Result<Vec<u8>> {
    let mut line = Vec::with_capacity(max);
    while line.len() < max {
        let mut byte = [0u8; 1];
        if imp::read_stdin(&mut byte)? == 0 {
            break;
        }
        line.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    Ok(line)
}

/// Removes an environment variable from this process. Call it from `main` before any other thread
/// exists: `remove_var` is unsafe because another thread reading the environment (C `getenv`) at
/// the same time is a data race. The SDK's `serve()` calls it, so `serve()` must be called before
/// the add-in starts any thread of its own.
pub fn remove_env_var(name: &str) {
    // SAFETY: documented above; callers are required to run before they start other threads.
    unsafe { std::env::remove_var(name) };
}

/// For tests: writes straight to the C runtime's descriptor 1, as a linked native library's
/// `printf` does, bypassing Rust's `std::io::stdout`.
#[doc(hidden)]
pub fn write_fd1_like_native_code(bytes: &[u8]) {
    imp::crt_write(bytes);
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io;
    use std::os::fd::{FromRawFd, OwnedFd};

    /// A raw write to descriptor 1.
    pub fn crt_write(bytes: &[u8]) {
        // SAFETY: `bytes` is valid for its length for the call; the result is ignored.
        let _ = unsafe { libc::write(1, bytes.as_ptr().cast(), bytes.len()) };
    }

    pub fn read_stdin(buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: `buf` is valid for its length for the call.
        let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
        usize::try_from(n).map_err(|_| io::Error::last_os_error())
    }

    pub fn take() -> io::Result<File> {
        // SAFETY: dup on a descriptor number has no memory effects; the result is checked.
        let saved = unsafe { libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3) };
        if saved < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `saved` is a fresh descriptor this function owns.
        let owned = unsafe { OwnedFd::from_raw_fd(saved) };
        // SAFETY: dup2 of two descriptor numbers; fails (and changes nothing) if 2 is not open.
        if unsafe { libc::dup2(2, 1) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from(owned))
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    unsafe extern "C" {
        fn _dup2(fd: i32, to: i32) -> i32;
        fn _write(fd: i32, buf: *const u8, count: u32) -> i32;
        fn _errno() -> *mut i32;
        fn _open_osfhandle(handle: isize, flags: i32) -> i32;
        fn _close(fd: i32) -> i32;
    }

    /// A raw C-runtime write to descriptor 1.
    pub fn crt_write(bytes: &[u8]) {
        let n = u32::try_from(bytes.len()).unwrap_or(0);
        // SAFETY: `bytes` is valid for `n` bytes for the call; the result is ignored.
        let _ = unsafe { _write(1, bytes.as_ptr(), n) };
    }

    pub fn read_stdin(buf: &mut [u8]) -> io::Result<usize> {
        use std::io::Read;
        // SAFETY: GetStdHandle has no memory effects.
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::other("no standard input"));
        }
        // SAFETY: the handle is the process's own standard input; ManuallyDrop keeps it open.
        let file = std::mem::ManuallyDrop::new(unsafe { File::from_raw_handle(handle) });
        match (&*file).read(buf) {
            // A closed pipe is the end of the stream.
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(0),
            other => other,
        }
    }

    /// The C runtime reports through `errno`, not `GetLastError`.
    fn crt_error(what: &str) -> io::Error {
        // SAFETY: _errno returns a pointer to this thread's errno, valid to read right away.
        let code = unsafe { *_errno() };
        io::Error::other(format!("{what} failed (C runtime errno {code})"))
    }

    pub fn take() -> io::Result<File> {
        take_with(_dup2)
    }

    /// `dup2` is a parameter so a test can make it fail. Nothing process-wide is changed until it has succeeded, and
    /// a later failure puts descriptor 1 back, so a failed `take` never leaves stdout pointing at stderr.
    pub(crate) fn take_with(dup2: unsafe extern "C" fn(i32, i32) -> i32) -> io::Result<File> {
        // SAFETY: GetStdHandle reads process state only; the result is checked below.
        let (out, err) = unsafe { (GetStdHandle(STD_OUTPUT_HANDLE), GetStdHandle(STD_ERROR_HANDLE)) };
        if out.is_null() || out == INVALID_HANDLE_VALUE || err.is_null() || err == INVALID_HANDLE_VALUE {
            return Err(io::Error::other("stdout or stderr is not open"));
        }
        let mut dup: HANDLE = std::ptr::null_mut();
        // SAFETY: `out` is a valid handle in this process; `dup` is a valid out pointer; the
        // duplicate is not inheritable (bInheritHandle = 0), so a grandchild cannot hold it.
        let ok = unsafe { DuplicateHandle(GetCurrentProcess(), out, GetCurrentProcess(), &mut dup, 0, 0, DUPLICATE_SAME_ACCESS) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `dup` is a fresh handle this function owns.
        let owned = unsafe { OwnedHandle::from_raw_handle(dup.cast()) };
        // Native code (printf, Fortran WRITE) goes through the C runtime's descriptor 1, which SetStdHandle does not
        // move. The CRT's own dup2 repoints it (and the OS handle) at fd 2. Done first: if it fails nothing has changed.
        // SAFETY: dup2 on two descriptor numbers; fails without effect if fd 2 is not open.
        if unsafe { dup2(2, 1) } != 0 {
            return Err(crt_error("_dup2(2, 1)"));
        }
        // SAFETY: SetStdHandle stores a handle value; `err` stays valid for the process lifetime.
        if unsafe { SetStdHandle(STD_OUTPUT_HANDLE, err) } == 0 {
            let failure = io::Error::last_os_error();
            restore_stdout(&owned);
            return Err(failure);
        }
        Ok(File::from(owned))
    }

    /// Best effort: point descriptor 1 and the standard output handle back at the original stdout.
    fn restore_stdout(original: &OwnedHandle) {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: a second duplicate is wrapped in a CRT descriptor, which then owns it; descriptor 1 is repointed at it
        // and the temporary descriptor closed. Failures are ignored: this runs only on an error path already reported.
        unsafe {
            let mut copy: HANDLE = std::ptr::null_mut();
            if DuplicateHandle(GetCurrentProcess(), original.as_raw_handle().cast(), GetCurrentProcess(), &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) == 0
            {
                return;
            }
            let fd = _open_osfhandle(copy as isize, 0);
            if fd < 0 {
                windows_sys::Win32::Foundation::CloseHandle(copy);
                return;
            }
            _dup2(fd, 1);
            _close(fd);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        unsafe extern "C" fn failing_dup2(_: i32, _: i32) -> i32 {
            // SAFETY: sets this thread's errno, as a failing CRT call would.
            unsafe { *_errno() = 9 };
            -1
        }

        #[test]
        fn a_failing_dup2_changes_nothing_and_reports_errno() {
            // SAFETY: reads the standard handle, as take_with does.
            let before = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
            let err = take_with(failing_dup2).unwrap_err();
            // SAFETY: as above.
            let after = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
            assert_eq!(before, after, "standard output is untouched");
            assert!(err.to_string().contains("errno 9"), "{err}");
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    pub fn crt_write(_: &[u8]) {}

    pub fn read_stdin(_: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("unsupported platform"))
    }

    pub fn take() -> std::io::Result<std::fs::File> {
        Err(std::io::Error::other("unsupported platform"))
    }
}
