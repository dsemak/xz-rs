//! Standard streams that are closed when a program is started, like upstream's
//! `tuklib_open_stdxxx` and `tuklib_exit`.
//!
//! Before `main()` is called, the Rust runtime opens `/dev/null` for reading and writing as
//! each of the file descriptors 0, 1 and 2 that is closed, so that reading standard input
//! would find no data and writing standard output or error would discard it without an
//! error. Like upstream `xz`, which calls `tuklib_open_stdxxx()` first thing, they are
//! instead opened before the runtime is initialized, as a constructor of the executable, in
//! the opposite direction: standard input for writing only and standard output and error for
//! reading only. Reading and writing them then fail with `EBADF` like with a closed file
//! descriptor, which is reported, and a file that the program opens can't get one of these
//! numbers and be mistaken for a standard stream.
//!
//! This is done for every program, also those like `xzdec` and `lzmainfo` for which upstream
//! leaves them closed, since they behave the same except when exiting: closing a standard
//! stream that was closed fails, which [`exit_success`] reports like `tuklib_exit()`.
//!
//! The standard library ignores `EBADF` when reading or writing through [`std::io::stdin`],
//! [`std::io::stdout`] and [`std::io::stderr`], so the programs read and write the file
//! descriptors directly where a failure is reported.
//!
//! On non-Unix platforms, like upstream, nothing is done.

use std::io;
use std::process;
#[cfg(unix)]
use std::sync::atomic::{AtomicU8, Ordering};

use crate::error::{Error, IoErrorNoCode};

/// The standard streams that were closed when the process was started, as a bit for each
/// file descriptor, or zero on platforms where this isn't recorded.
#[cfg(unix)]
static CLOSED_AT_START: AtomicU8 = AtomicU8::new(0);

/// Opens the standard streams that are closed like upstream `tuklib_open_stdxxx()`, before
/// `main()` is called, as a constructor of the executable.
#[cfg(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "illumos",
    target_os = "solaris",
))]
mod open_at_start {
    use std::io;
    use std::sync::atomic::Ordering;

    use super::CLOSED_AT_START;

    /// Makes [`open_closed_streams`] run when the executable is loaded.
    #[used]
    #[cfg_attr(
        target_vendor = "apple",
        link_section = "__DATA,__mod_init_func,mod_init_funcs"
    )]
    #[cfg_attr(not(target_vendor = "apple"), link_section = ".init_array")]
    static OPEN: extern "C" fn() = open_closed_streams;

    /// Opens `/dev/null` as each of the file descriptors 0, 1 and 2 that is closed, for
    /// writing only as standard input and for reading only as standard output and error, and
    /// records which were closed in [`CLOSED_AT_START`].
    ///
    /// This is run by the dynamic loader or the C runtime before the Rust runtime is
    /// initialized, so it uses only `fcntl()`, `open()`, `close()`, `errno` and an atomic
    /// store, which don't depend on the runtime.
    extern "C" fn open_closed_streams() {
        let mut closed = 0;
        for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: fcntl() with F_GETFD has no memory safety requirements.
            if unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1
                || io::Error::last_os_error().raw_os_error() != Some(libc::EBADF)
            {
                continue;
            }
            let direction = if fd == libc::STDIN_FILENO {
                libc::O_WRONLY
            } else {
                libc::O_RDONLY
            };
            // SAFETY: the path is a NUL-terminated string. The file descriptor is closed only
            // if it isn't the expected one, and is otherwise owned by the standard stream.
            unsafe {
                let opened = libc::open(c"/dev/null".as_ptr(), libc::O_NOCTTY | direction);
                if opened != fd {
                    if opened != -1 {
                        libc::close(opened);
                    }
                    // Like upstream, the program exits with the status of an error without a
                    // message, as stderr may be closed.
                    libc::_exit(1);
                }
            }
            closed |= 1 << fd;
        }
        CLOSED_AT_START.store(closed, Ordering::Relaxed);
    }
}

/// Returns `true` if the file descriptor `fd` of a standard stream was closed when the process
/// was started.
#[cfg(unix)]
pub(crate) fn closed_at_start(fd: libc::c_int) -> bool {
    CLOSED_AT_START.load(Ordering::Relaxed) & (1 << fd) != 0
}

/// Exits `program`, which has succeeded, like upstream `tuklib_exit()` closes stdout and
/// stderr before it exits with a successful status.
///
/// `stdout_error` is the error that writing to stdout failed with, if it has. If it has, or
/// if stdout was closed when the process was started, so that closing it fails with
/// `EBADF`, the failure is reported unless `show_error` is `false` and the exit status is 1.
/// Otherwise, it is 1 if stderr was closed when the process was started, and 0 if it
/// wasn't.
pub fn exit_success(program: &str, stdout_error: Option<io::Error>, show_error: bool) -> ! {
    #[cfg(unix)]
    let stdout_error = stdout_error.or_else(|| {
        closed_at_start(libc::STDOUT_FILENO).then(|| io::Error::from_raw_os_error(libc::EBADF))
    });
    if let Some(source) = stdout_error {
        if show_error {
            let error = Error::WriteOutput {
                source: IoErrorNoCode::new(source),
            };
            eprintln!("{program}: {error}");
        }
        process::exit(1);
    }
    #[cfg(unix)]
    if closed_at_start(libc::STDERR_FILENO) {
        process::exit(1);
    }
    process::exit(0);
}
