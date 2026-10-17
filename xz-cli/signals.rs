//! Handling signals that abort the operation.
//!
//! Mirrors `signals.c` from upstream xz. Once [`install_signal_handlers`] has been called,
//! `SIGINT`, `SIGTERM`, `SIGHUP`, `SIGPIPE`, `SIGXCPU` and `SIGXFSZ` no longer terminate the
//! process right away. The signal handler only records the signal, and reading and writing
//! through [`AbortOnSignal`] fail from then on, so that the operation stops and the incomplete
//! output is removed. [`exit_if_signaled`] then terminates the process with the caught signal,
//! so that the parent sees the same exit status as without the handler.
//!
//! A signal that is caught after [`AbortOnSignal`] has checked for one but before the read or
//! write has started doesn't interrupt it. If the read or write then blocks, e.g. on an idle
//! pipe, the operation is aborted only once it returns. Upstream avoids this by polling a
//! self-pipe, which its signal handler writes to, together with non-blocking file
//! descriptors.
//!
//! The Rust runtime ignores `SIGPIPE` before `main()` is called. Whether the parent process
//! had left it ignored is therefore recorded before the runtime is initialized, so that it
//! can be kept ignored like the other signals, in which case writing to a closed pipe fails
//! with a broken pipe error instead. Programs that don't handle signals, like upstream `xzdec`
//! and `xz --list`, restore its default action with [`restore_default_sigpipe`].
//!
//! On non-Unix platforms no handlers are installed and nothing is ever caught.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// The signal that was caught, or zero if none was.
static CAUGHT_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// Whether reading, writing or opening a file, or compressing or decompressing, has been given
/// up because a signal was caught.
static IO_ABORTED: AtomicBool = AtomicBool::new(false);

/// Whether the signal handlers have been installed.
#[cfg(unix)]
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Whether `SIGPIPE` was ignored when the process was started, before the Rust runtime
/// ignored it. On platforms where this isn't recorded, it is assumed not to have been.
#[cfg(unix)]
static SIGPIPE_IGNORED_AT_START: AtomicBool = AtomicBool::new(false);

/// Records in [`SIGPIPE_IGNORED_AT_START`] whether `SIGPIPE` is ignored, before `main()` is
/// called, as a constructor of the executable.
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
mod sigpipe_at_start {
    use std::sync::atomic::Ordering;

    use super::SIGPIPE_IGNORED_AT_START;

    /// Makes [`record`] run when the executable is loaded.
    #[used]
    #[cfg_attr(
        target_vendor = "apple",
        link_section = "__DATA,__mod_init_func,mod_init_funcs"
    )]
    #[cfg_attr(not(target_vendor = "apple"), link_section = ".init_array")]
    static RECORD: extern "C" fn() = record;

    /// Records whether `SIGPIPE` is ignored.
    ///
    /// This is run by the dynamic loader or the C runtime before the Rust runtime is
    /// initialized, so it uses only `sigaction()` and an atomic store, which don't depend on
    /// the runtime.
    extern "C" fn record() {
        // SAFETY: an all-zero sigaction is a valid value to be overwritten.
        let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: `old` is a valid sigaction to store the current action in.
        if unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut old) } == 0 {
            SIGPIPE_IGNORED_AT_START.store(old.sa_sigaction == libc::SIG_IGN, Ordering::Relaxed);
        }
    }
}

/// The signals for which a handler is installed, like upstream xz.
#[cfg(unix)]
const HOOKED_SIGNALS: [libc::c_int; 6] = [
    libc::SIGINT,
    libc::SIGTERM,
    libc::SIGHUP,
    libc::SIGPIPE,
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

/// Installs handlers that make `SIGINT`, `SIGTERM`, `SIGHUP`, `SIGPIPE`, `SIGXCPU` and `SIGXFSZ`
/// abort the operation instead of terminating the process.
///
/// Mirrors `signals_init()` from upstream xz: signals that the parent process has left
/// ignored stay ignored, and `SA_RESTART` is not used, so that blocking reads and writes are
/// interrupted. Child processes get the default action for these signals.
///
/// Writing to a closed pipe then still fails with a broken pipe error, which is not reported
/// like in upstream xz, and `SIGPIPE` has been caught unless it is ignored.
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
            if is_ignored(sig) {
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

/// Returns `true` if the parent process has left `sig` ignored.
///
/// The current action of `SIGPIPE` has been set by the Rust runtime, so the action it had
/// when the process was started is used for it.
#[cfg(unix)]
fn is_ignored(sig: libc::c_int) -> bool {
    if sig == libc::SIGPIPE {
        return SIGPIPE_IGNORED_AT_START.load(Ordering::Relaxed);
    }

    // SAFETY: an all-zero sigaction is a valid value to be overwritten.
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: `old` is a valid sigaction to store the current action in.
    let queried = unsafe { libc::sigaction(sig, std::ptr::null(), &mut old) } == 0;
    queried && old.sa_sigaction == libc::SIG_IGN
}

/// Restores the default action of `SIGPIPE`, which terminates the process, unless the parent
/// process has left it ignored.
///
/// This is for programs that don't call [`install_signal_handlers`]. The Rust runtime ignores
/// `SIGPIPE`, but like upstream `xzdec` and `xz --list`, they are then terminated by it
/// without an error message when standard output is a pipe that has been closed.
///
/// Does nothing on non-Unix platforms.
pub fn restore_default_sigpipe() {
    #[cfg(unix)]
    if !is_ignored(libc::SIGPIPE) {
        // SAFETY: SIG_DFL is a valid action for SIGPIPE. signal() fails only for an invalid
        // signal number.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
}

/// Makes `command` start its program with `SIGPIPE` ignored if the parent process of this
/// one has left it ignored.
///
/// The Rust standard library restores the default action of `SIGPIPE` in child processes,
/// while the commands that the upstream scripts run inherit it being ignored. Then, e.g.,
/// `grep` reports writing to a closed pipe instead of being terminated by `SIGPIPE`.
///
/// Does nothing on non-Unix platforms.
pub fn inherit_ignored_sigpipe(command: &mut std::process::Command) {
    #[cfg(unix)]
    if is_ignored(libc::SIGPIPE) {
        use std::os::unix::process::CommandExt;

        // SAFETY: the closure only calls signal(), which is async-signal-safe, so it can be
        // run in the child process between fork() and exec().
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGPIPE, libc::SIG_IGN);
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// Returns `true` if writing to standard output that failed with a broken pipe must be
/// reported as an error.
///
/// Like in upstream xz, it is not reported once [`install_signal_handlers`] has been called:
/// `SIGPIPE` has then been caught and aborts the operation like the other signals, unless it
/// was ignored, in which case the operation of the current file fails silently and the next
/// files are processed. Programs that don't handle signals, like upstream `xzdec`, are
/// terminated by `SIGPIPE` (see [`restore_default_sigpipe`]) or report the error if it is
/// ignored.
#[cfg(unix)]
pub(crate) fn reports_broken_pipe() -> bool {
    !INSTALLED.load(Ordering::Relaxed)
}

/// Returns the exit status of a child process like a POSIX shell's `$?`: its exit code, or
/// 128 plus the number of the signal that terminated it.
///
/// Like the upstream scripts, the wrappers use this to pass on that `grep`, `diff` or `cmp`
/// was terminated by a signal, e.g. by `SIGPIPE` when standard output is a closed pipe.
/// Returns `None` if neither is known.
pub fn shell_exit_status(status: std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;

        status
            .code()
            .or_else(|| status.signal().map(|sig| 128 + sig))
    }
    #[cfg(not(unix))]
    status.code()
}

/// Returns the exit status that a shell reports for a command of a script that wrote to a
/// closed pipe: 128 plus `SIGPIPE`, since the command is terminated by it.
///
/// The wrappers use this when they write to standard output themselves, where the upstream
/// scripts run `printf`, because the Rust runtime ignores `SIGPIPE`. Returns `None` if the
/// parent process has left `SIGPIPE` ignored, in which case writing just fails, and on
/// non-Unix platforms.
pub fn sigpipe_exit_status() -> Option<i32> {
    #[cfg(unix)]
    {
        (!is_ignored(libc::SIGPIPE)).then_some(128 + libc::SIGPIPE)
    }
    #[cfg(not(unix))]
    None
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

/// Returns `true` if a signal has been caught, recording that compression or decompression is
/// given up because of it like [`aborted_io_error`] does for reading and writing.
///
/// This is the abort check of compression and decompression (see
/// [`xz_core::options::CompressionOptions::with_abort_check`] and
/// [`xz_core::options::DecompressionOptions::with_abort_check`]), which notices a signal
/// without reading or writing: while the multi-threaded encoder or decoder waits for its
/// worker threads, or while decompressing without writing any output, like `--test` does.
pub(crate) fn coding_aborted() -> bool {
    let abort = user_abort();
    if abort {
        IO_ABORTED.store(true, Ordering::Relaxed);
    }
    abort
}

/// Records that reading, writing or opening a file is given up because a signal has been
/// caught, and returns the error to fail it with.
pub(crate) fn aborted_io_error() -> io::Error {
    IO_ABORTED.store(true, Ordering::Relaxed);
    io::Error::other("Interrupted by a signal")
}

/// Returns `true` if reading, writing or opening a file, or compressing or decompressing, has
/// been given up because a signal was caught.
///
/// Like upstream, the error that this makes the operation fail with is not reported, unlike
/// an error that happens to occur after a signal has been caught.
pub fn io_aborted() -> bool {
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
        raise_with_default_action(sig);

        // The default action of all the hooked signals terminates the process, so this is
        // reached only if raising the signal failed. Don't exit successfully anyway.
        std::process::exit(1);
    }
}

/// Terminates the process with the signal that terminated a child process, if it was
/// terminated by one.
///
/// This is for wrappers that run a program like upstream does with `exec`, so that the parent
/// sees the same exit status as if this process had been replaced by the child. Returns if
/// the child exited normally, or if the default action of its signal doesn't terminate this
/// process.
pub fn exit_if_terminated_by_signal(status: std::process::ExitStatus) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;

        if let Some(sig) = status.signal() {
            raise_with_default_action(sig);
        }
    }
    #[cfg(not(unix))]
    let _ = status;
}

/// Restores the default action of `sig` and raises it.
#[cfg(unix)]
fn raise_with_default_action(sig: libc::c_int) {
    // SAFETY: an all-zero sigaction is a valid value, whose fields are set below.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = libc::SIG_DFL;
    // SAFETY: `action.sa_mask` is a valid sigset_t to fill.
    unsafe { libc::sigfillset(&mut action.sa_mask) };
    action.sa_flags = 0;

    // SAFETY: `action` is a valid sigaction. sigaction() and raise() fail without side
    // effects for a signal whose action cannot be changed or that doesn't exist.
    unsafe {
        libc::sigaction(sig, &action, std::ptr::null_mut());
        libc::raise(sig);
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
pub struct AbortOnSignal<T> {
    inner: T,
}

impl<T> AbortOnSignal<T> {
    /// Wraps `inner`.
    pub fn new(inner: T) -> Self {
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
