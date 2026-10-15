//! Handling signals that abort the operation.
//!
//! Mirrors `signals.c` from upstream xz. Once [`install_signal_handlers`] has been called,
//! `SIGINT`, `SIGTERM`, `SIGHUP`, `SIGXCPU` and `SIGXFSZ` no longer terminate the process right
//! away. The signal handler only records the signal, and reading and writing through
//! [`AbortOnSignal`] fail from then on, so that the operation stops and the incomplete output
//! is removed. [`exit_if_signaled`] then terminates the process with the caught signal, so
//! that the parent sees the same exit status as without the handler.
//!
//! A signal that is caught after [`AbortOnSignal`] has checked for one but before the read or
//! write has started doesn't interrupt it. If the read or write then blocks, e.g. on an idle
//! pipe, the operation is aborted only once it returns. Upstream avoids this by polling a
//! self-pipe, which its signal handler writes to, together with non-blocking file
//! descriptors.
//!
//! `SIGPIPE` is left ignored, as the Rust runtime sets it up, and a broken pipe is handled
//! as an error when writing.
//!
//! On non-Unix platforms no handlers are installed and nothing is ever caught.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// The signal that was caught, or zero if none was.
static CAUGHT_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// Whether reading, writing or opening a file has been given up because a signal was caught.
static IO_ABORTED: AtomicBool = AtomicBool::new(false);

/// Whether the signal handlers have been installed.
#[cfg(unix)]
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// The signals for which a handler is installed, like upstream xz except for `SIGPIPE`.
#[cfg(unix)]
const HOOKED_SIGNALS: [libc::c_int; 5] = [
    libc::SIGINT,
    libc::SIGTERM,
    libc::SIGHUP,
    libc::SIGXCPU,
    libc::SIGXFSZ,
];

/// Records the caught signal.
///
/// Storing to a lock-free atomic is async-signal-safe.
#[cfg(unix)]
extern "C" fn handle_signal(sig: libc::c_int) {
    CAUGHT_SIGNAL.store(sig, Ordering::Relaxed);
}

/// Returns the set of [`HOOKED_SIGNALS`].
#[cfg(unix)]
fn hooked_signal_set() -> libc::sigset_t {
    let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset() initializes the set, and sigaddset() is given valid signals.
    unsafe {
        libc::sigemptyset(set.as_mut_ptr());
        for sig in HOOKED_SIGNALS {
            libc::sigaddset(set.as_mut_ptr(), sig);
        }
        set.assume_init()
    }
}

/// Installs handlers that make `SIGINT`, `SIGTERM`, `SIGHUP`, `SIGXCPU` and `SIGXFSZ` abort the
/// operation instead of terminating the process.
///
/// Mirrors `signals_init()` from upstream xz: signals that the parent process has left
/// ignored stay ignored, and `SA_RESTART` is not used, so that blocking reads and writes are
/// interrupted. Child processes get the default action for these signals.
///
/// Does nothing on non-Unix platforms.
///
/// # Errors
///
/// Returns an error if a signal handler cannot be established.
pub fn install_signal_handlers() -> io::Result<()> {
    #[cfg(unix)]
    {
        // SAFETY: an all-zero sigaction is a valid value, whose fields are set below.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handle_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // All the hooked signals are blocked while the handler runs.
        action.sa_mask = hooked_signal_set();
        action.sa_flags = 0;

        for sig in HOOKED_SIGNALS {
            // SAFETY: an all-zero sigaction is a valid value to be overwritten.
            let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: `old` is a valid sigaction to store the current action in.
            let ignored = unsafe { libc::sigaction(sig, std::ptr::null(), &mut old) } == 0
                && old.sa_sigaction == libc::SIG_IGN;
            if ignored {
                continue;
            }

            // SAFETY: `action` is a valid sigaction whose handler is async-signal-safe.
            if unsafe { libc::sigaction(sig, &action, std::ptr::null_mut()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }

        INSTALLED.store(true, Ordering::Relaxed);
    }

    Ok(())
}

/// Returns the signal that has been caught by a handler of [`install_signal_handlers`], if
/// any.
pub fn caught_signal() -> Option<i32> {
    match CAUGHT_SIGNAL.load(Ordering::Relaxed) {
        0 => None,
        sig => Some(sig),
    }
}

/// Returns `true` if a signal has been caught and the operation must be aborted.
pub(crate) fn user_abort() -> bool {
    caught_signal().is_some()
}

/// Records that reading, writing or opening a file is given up because a signal has been
/// caught, and returns the error to fail it with.
pub(crate) fn aborted_io_error() -> io::Error {
    IO_ABORTED.store(true, Ordering::Relaxed);
    io::Error::other("Interrupted by a signal")
}

/// Returns `true` if reading, writing or opening a file has been given up because a signal
/// was caught.
///
/// Like upstream, the error that this makes the operation fail with is not reported, unlike
/// an error that happens to occur after a signal has been caught.
pub(crate) fn io_aborted() -> bool {
    IO_ABORTED.load(Ordering::Relaxed)
}

/// Terminates the process with the caught signal, if any, once all cleanup has been done.
///
/// Mirrors `signals_exit()` from upstream xz: the default action of the signal is restored
/// and the signal is raised again, so that the parent sees that the process was terminated
/// by it. Returns if no signal has been caught.
pub fn exit_if_signaled() {
    #[cfg(unix)]
    if let Some(sig) = caught_signal() {
        // SAFETY: an all-zero sigaction is a valid value, whose fields are set below.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = libc::SIG_DFL;
        // SAFETY: `action.sa_mask` is a valid sigset_t to fill.
        unsafe { libc::sigfillset(&mut action.sa_mask) };
        action.sa_flags = 0;

        // SAFETY: `action` is a valid sigaction, and `sig` is one of the hooked signals.
        unsafe {
            libc::sigaction(sig, &action, std::ptr::null_mut());
            libc::raise(sig);
        }

        // The default action of all the hooked signals terminates the process, so this is
        // reached only if raising the signal failed. Don't exit successfully anyway.
        std::process::exit(1);
    }
}

/// Blocks the hooked signals until it is dropped.
///
/// Like `signals_block()` in upstream xz, this is used while completing an output file, so
/// that the steps are not interrupted. A signal caught meanwhile is handled once the signals
/// are unblocked. Nothing is blocked if the handlers have not been installed.
pub(crate) struct BlockedSignals {
    /// The signal mask to restore, if the signals were blocked
    #[cfg(unix)]
    old_mask: Option<libc::sigset_t>,
}

impl BlockedSignals {
    /// Blocks the hooked signals.
    pub(crate) fn new() -> Self {
        #[cfg(unix)]
        {
            if !INSTALLED.load(Ordering::Relaxed) {
                return Self { old_mask: None };
            }

            let set = hooked_signal_set();
            let mut old_mask = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            // SAFETY: `set` is a valid signal set, and `old_mask` receives the current mask.
            let blocked =
                unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, old_mask.as_mut_ptr()) == 0 };
            Self {
                // SAFETY: pthread_sigmask() initialized the old mask if it succeeded.
                old_mask: blocked.then(|| unsafe { old_mask.assume_init() }),
            }
        }
        #[cfg(not(unix))]
        Self {}
    }
}

impl Drop for BlockedSignals {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(old_mask) = &self.old_mask {
            // SAFETY: `old_mask` is the valid signal mask returned by pthread_sigmask().
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, old_mask, std::ptr::null_mut()) };
        }
    }
}

/// A reader or writer that fails once a signal has been caught.
///
/// Mirrors how `io_read()` and `io_write()` in upstream xz check `user_abort`: reading and
/// writing that was interrupted by a signal is retried, unless the signal is one that aborts
/// the operation. Since the handlers don't use `SA_RESTART`, a read or write that blocks (e.g.
/// on a pipe or a terminal) is interrupted when such a signal is caught.
pub(crate) struct AbortOnSignal<T> {
    inner: T,
}

impl<T> AbortOnSignal<T> {
    /// Wraps `inner`.
    pub(crate) fn new(inner: T) -> Self {
        Self { inner }
    }

    /// Fails if a signal has been caught.
    fn check() -> io::Result<()> {
        if user_abort() {
            Err(aborted_io_error())
        } else {
            Ok(())
        }
    }

    /// Runs `op` on the inner reader or writer, retrying it when it is interrupted, unless a
    /// signal has been caught.
    fn retry<R>(&mut self, mut op: impl FnMut(&mut T) -> io::Result<R>) -> io::Result<R> {
        loop {
            Self::check()?;
            match op(&mut self.inner) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

impl<T: io::Read> io::Read for AbortOnSignal<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.retry(|inner| inner.read(buf))
    }
}

impl<T: io::Write> io::Write for AbortOnSignal<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.retry(|inner| inner.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.retry(io::Write::flush)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read, Write};

    use super::AbortOnSignal;

    /// Reads and writes that are interrupted without a caught signal are retried.
    #[test]
    fn interrupted_io_is_retried() {
        /// Fails with `Interrupted` on every other call.
        struct Flaky {
            interrupt: bool,
            written: Vec<u8>,
        }

        impl Flaky {
            fn interrupt(&mut self) -> io::Result<()> {
                self.interrupt = !self.interrupt;
                if self.interrupt {
                    Err(io::ErrorKind::Interrupted.into())
                } else {
                    Ok(())
                }
            }
        }

        impl Read for Flaky {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.interrupt()?;
                buf[0] = b'x';
                Ok(1)
            }
        }

        impl Write for Flaky {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.interrupt()?;
                self.written.extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                self.interrupt()
            }
        }

        let mut io = AbortOnSignal::new(Flaky {
            interrupt: false,
            written: Vec::new(),
        });
        let mut buf = [0; 4];
        assert_eq!(io.read(&mut buf).unwrap(), 1);
        assert_eq!(buf[0], b'x');
        assert_eq!(io.write(b"abc").unwrap(), 3);
        io.flush().unwrap();
        assert_eq!(io.inner.written, b"abc");
    }
}
