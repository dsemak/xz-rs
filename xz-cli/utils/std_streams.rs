//! Handling of standard streams that are closed at startup.
//!
//! The Rust runtime would reopen a closed fd 0, 1 or 2 as read-write `/dev/null`, silently
//! hiding the problem. Instead, an executable constructor opens `/dev/null` in the *wrong*
//! direction (stdin write-only, stdout/stderr read-only) before the runtime starts. Using
//! them then fails with `EBADF` and gets reported, and no file the program opens can take
//! one of these numbers and be mistaken for a standard stream.
//!
//! This applies to every program, including `xzdec` and `lzmainfo`; the only visible effect
//! for them is at exit, where [`exit_success`] reports the closed stream.
//!
//! The standard library ignores `EBADF` on [`std::io::stdin`], [`std::io::stdout`] and
//! [`std::io::stderr`], so code that must report failures uses the descriptors directly.
//!
//! Nothing is done on non-Unix platforms.

use std::io;
use std::process;
#[cfg(unix)]
use std::sync::atomic::{AtomicU8, Ordering};

use crate::error::{Error, IoErrorNoCode};

/// Bitmask of standard fds closed at startup; zero where this isn't recorded.
#[cfg(unix)]
static CLOSED_AT_START: AtomicU8 = AtomicU8::new(0);

/// Executable constructor that reopens closed standard streams before `main()`.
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

    /// Opens `/dev/null` on each closed fd 0-2 (stdin write-only, stdout/stderr read-only)
    /// and records them in [`CLOSED_AT_START`].
    ///
    /// Runs before the Rust runtime is initialized, so it uses only `fcntl()`, `open()`,
    /// `close()`, `errno` and an atomic store.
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
            // SAFETY: the path is NUL-terminated. A descriptor other than `fd` is ours to
            // close; `fd` itself becomes the standard stream.
            unsafe {
                let opened = libc::open(c"/dev/null".as_ptr(), libc::O_NOCTTY | direction);
                if opened != fd {
                    if opened != -1 {
                        libc::close(opened);
                    }
                    // Exit silently: stderr may be the closed stream.
                    libc::_exit(1);
                }
            }
            closed |= 1 << fd;
        }
        CLOSED_AT_START.store(closed, Ordering::Relaxed);
    }
}

/// Returns `true` if standard stream `fd` was closed at startup.
#[cfg(unix)]
pub(crate) fn closed_at_start(fd: libc::c_int) -> bool {
    CLOSED_AT_START.load(Ordering::Relaxed) & (1 << fd) != 0
}

/// Exits a program that otherwise succeeded, checking the standard streams first.
///
/// If writing stdout failed (`stdout_error`) or stdout was closed at startup, the error is
/// reported (if `show_error`) and the status is 1. Otherwise the status is 1 if stderr was
/// closed at startup, else 0.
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
