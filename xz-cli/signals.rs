//! Handling signals that abort the operation or request the progress of the operation.
//!
//! Mirrors `signals.c` from upstream xz. Once [`install_signal_handlers`] has been called,
//! `SIGINT`, `SIGTERM`, `SIGHUP`, `SIGPIPE`, `SIGXCPU` and `SIGXFSZ` no longer terminate the
//! process right away. The signal handler only records the signal, and reading and writing
//! through [`AbortOnSignal`] fail from then on, so that the operation stops and the incomplete
//! output is removed. [`exit_if_signaled`] then terminates the process with the caught signal,
//! so that the parent sees the same exit status as without the handler.
//!
//! Like upstream, xz uses the self-pipe trick so that a signal that is caught after
//! [`AbortOnSignal`] has checked for one but before the read or write has started doesn't
//! leave it blocked, e.g. on an idle pipe: the signal handler writes to the pipe created by
//! [`create_abort_pipe`], and a reader or writer created with [`AbortOnSignal::nonblocking`]
//! of a file descriptor in non-blocking mode waits for it and that pipe to be ready (see
//! [`wait_until_ready`]). Otherwise, such a read or write is aborted only once it returns.
//!
//! Like upstream `message.c` and `mytime.c`, xz also handles `SIGALRM`, `SIGINFO` and
//! `SIGUSR1`, which request showing the progress of the file being processed (see
//! [`install_progress_signal_handlers`]), and `SIGTSTP`, so that the time during which the
//! process is stopped isn't counted as elapsed time (see [`install_stop_handler`]).
//!
//! The Rust runtime ignores `SIGPIPE` before `main()` is called. Whether the parent process
//! had left it ignored is therefore recorded before the runtime is initialized, so that it
//! can be kept ignored like the other signals, in which case writing to a closed pipe fails
//! with a broken pipe error instead. Programs that don't handle signals, like upstream `xzdec`
//! and `xz --list`, restore its default action with [`restore_default_sigpipe`].
//!
//! The wrappers of the upstream scripts get the actions that the shell running the script
//! would have: [`trap_signals`] mirrors `trap`, and [`terminate_on_sigpipe`] keeps a wrapper
//! that writes like the subshells and child processes of its script (see
//! [`write_as_subshell`]) from being terminated by the `SIGPIPE` that this raises.
//!
//! On non-Unix platforms no handlers are installed and nothing is ever caught.

use std::io;
#[cfg(unix)]
use std::os::fd::RawFd;
#[cfg(unix)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

/// The signal that was caught, or zero if none was.
static CAUGHT_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// Whether a signal has requested showing the progress of the file being processed since the
/// request was last taken.
static PROGRESS_REQUESTED: AtomicBool = AtomicBool::new(false);

/// The reading end of the pipe created by [`create_abort_pipe`], or -1 if it hasn't been
/// created.
#[cfg(unix)]
static ABORT_PIPE_READ: AtomicI32 = AtomicI32::new(-1);

/// The writing end of the pipe created by [`create_abort_pipe`], or -1 if it hasn't been
/// created.
#[cfg(unix)]
static ABORT_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

/// The total time in milliseconds during which the process has been stopped by `SIGTSTP`.
#[cfg(unix)]
static STOPPED_MILLIS: AtomicU64 = AtomicU64::new(0);

/// Whether reading, writing or opening a file, or compressing or decompressing, has been given
/// up because a signal was caught.
static IO_ABORTED: AtomicBool = AtomicBool::new(false);

/// Whether [`write_as_subshell`] is writing.
#[cfg(unix)]
static WRITING_AS_SUBSHELL: AtomicBool = AtomicBool::new(false);

/// Whether the handler of [`terminate_on_sigpipe`] has received `SIGPIPE` while
/// [`write_as_subshell`] was writing.
#[cfg(unix)]
static SIGPIPE_WHILE_WRITING: AtomicBool = AtomicBool::new(false);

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

/// The signals that abort the operation, like upstream xz.
#[cfg(unix)]
const ABORT_SIGNALS: [libc::c_int; 6] = [
    libc::SIGINT,
    libc::SIGTERM,
    libc::SIGHUP,
    libc::SIGPIPE,
    libc::SIGXCPU,
    libc::SIGXFSZ,
];

/// The signals that request showing the progress, like `message_progress_sigs` in upstream
/// xz.
#[cfg(unix)]
const PROGRESS_SIGNALS: &[libc::c_int] = &[
    libc::SIGALRM,
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd",
    ))]
    libc::SIGINFO,
    libc::SIGUSR1,
];

/// Records the caught signal and, the first time, writes to the pipe of
/// [`create_abort_pipe`].
///
/// Storing to a lock-free atomic and `write()` are async-signal-safe. Writing only once keeps
/// the pipe from filling up.
#[cfg(unix)]
extern "C" fn handle_signal(sig: libc::c_int) {
    if CAUGHT_SIGNAL.swap(sig, Ordering::Relaxed) != 0 {
        return;
    }

    let fd = ABORT_PIPE_WRITE.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = 0_u8;
        // SAFETY: `byte` is valid for reading one byte. The pipe is non-blocking, and a
        // failure can't be handled in a signal handler.
        unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
    }
}

/// Terminates the process with `SIGPIPE` unless [`write_as_subshell`] is writing, in which
/// case the signal is recorded in [`SIGPIPE_WHILE_WRITING`].
///
/// Loading and storing lock-free atomics, `signal()` and `raise()` are async-signal-safe.
/// `SIGPIPE` is blocked while the handler runs, so the raised signal is delivered once the
/// handler returns, with its default action.
#[cfg(unix)]
extern "C" fn handle_sigpipe(_sig: libc::c_int) {
    if WRITING_AS_SUBSHELL.load(Ordering::SeqCst) {
        SIGPIPE_WHILE_WRITING.store(true, Ordering::SeqCst);
        return;
    }

    // SAFETY: SIG_DFL is a valid action for SIGPIPE. raise() has no memory safety
    // requirements.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::raise(libc::SIGPIPE);
    }
}

/// Records that the progress has been requested.
///
/// Storing to a lock-free atomic is async-signal-safe.
#[cfg(unix)]
extern "C" fn request_progress(_sig: libc::c_int) {
    PROGRESS_REQUESTED.store(true, Ordering::Relaxed);
}

/// Stops the process with `SIGSTOP`, counting the time during which it is stopped in
/// [`STOPPED_MILLIS`], like upstream `mytime_sigtstp_handler()`.
///
/// `clock_gettime()` and `raise()` are async-signal-safe, and so is updating a lock-free
/// atomic.
#[cfg(unix)]
extern "C" fn handle_stop(_sig: libc::c_int) {
    let stopped = monotonic_millis();
    // SAFETY: raise() has no memory safety requirements.
    unsafe { libc::raise(libc::SIGSTOP) };
    if let (Some(stopped), Some(continued)) = (stopped, monotonic_millis()) {
        STOPPED_MILLIS.fetch_add(continued.saturating_sub(stopped), Ordering::Relaxed);
    }
}

/// Returns the time of the monotonic clock in milliseconds, or `None` if it can't be read.
///
/// This is the clock of [`std::time::Instant`], which measures the elapsed time of the
/// progress indicator, so that the time during which the process has been stopped is left
/// out of it exactly. On Apple platforms, it doesn't advance while the system is asleep.
#[cfg(unix)]
fn monotonic_millis() -> Option<u64> {
    #[cfg(target_vendor = "apple")]
    const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_vendor = "apple"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;

    // SAFETY: an all-zero timespec is a valid value to be overwritten.
    let mut now: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: `now` is a valid timespec to store the time in.
    if unsafe { libc::clock_gettime(CLOCK, &raw mut now) } != 0 {
        return None;
    }
    let seconds = u64::try_from(now.tv_sec).ok()?;
    let millis = u64::try_from(now.tv_nsec).ok()? / 1_000_000;
    seconds.checked_mul(1000)?.checked_add(millis)
}

/// Returns the set of the signals that xz handles, which upstream calls `hooked_signals`:
/// [`ABORT_SIGNALS`], [`PROGRESS_SIGNALS`] and `SIGTSTP`.
#[cfg(unix)]
fn hooked_signal_set() -> libc::sigset_t {
    let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset() initializes the set, and sigaddset() is given valid signals.
    unsafe {
        libc::sigemptyset(set.as_mut_ptr());
        for &sig in ABORT_SIGNALS
            .iter()
            .chain(PROGRESS_SIGNALS)
            .chain(&[libc::SIGTSTP])
        {
            libc::sigaddset(set.as_mut_ptr(), sig);
        }
        set.assume_init()
    }
}

/// Makes `handler` handle `sig` without `SA_RESTART`, blocking the signals of `mask` while it
/// runs.
///
/// # Errors
///
/// Returns the error of `sigaction()`.
#[cfg(unix)]
fn set_handler(
    sig: libc::c_int,
    handler: extern "C" fn(libc::c_int),
    mask: libc::sigset_t,
) -> io::Result<()> {
    set_handler_with_flags(sig, handler, mask, 0)
}

/// Makes `handler` handle `sig` with the `sigaction()` flags `flags`, blocking the signals of
/// `mask` while it runs.
///
/// # Errors
///
/// Returns the error of `sigaction()`.
#[cfg(unix)]
fn set_handler_with_flags(
    sig: libc::c_int,
    handler: extern "C" fn(libc::c_int),
    mask: libc::sigset_t,
    flags: libc::c_int,
) -> io::Result<()> {
    // SAFETY: an all-zero sigaction is a valid value, whose fields are set below.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handler as libc::sighandler_t;
    action.sa_mask = mask;
    action.sa_flags = flags;

    // SAFETY: `action` is a valid sigaction. The callers' handlers are async-signal-safe.
    if unsafe { libc::sigaction(sig, &action, std::ptr::null_mut()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Creates the pipe that the handler installed by [`install_signal_handlers`] writes to once
/// a signal that aborts the operation has been caught, like upstream `io_init()` creates its
/// self-pipe.
///
/// [`wait_until_ready`] polls it, so that a signal caught right before the wait starts ends it
/// at once. Both ends are non-blocking and closed in child processes. Does nothing if the
/// pipe has been created already, and on non-Unix platforms.
///
/// # Errors
///
/// Returns an error if the pipe cannot be created.
pub(crate) fn create_abort_pipe() -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};

        if ABORT_PIPE_READ.load(Ordering::Relaxed) >= 0 {
            return Ok(());
        }

        let mut fds = [-1; 2];
        // SAFETY: `fds` is valid for storing two file descriptors.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: pipe() has opened these file descriptors, which nothing else owns.
        let ends = fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
        for end in &ends {
            use std::os::fd::AsRawFd;

            let fd = end.as_raw_fd();
            // SAFETY: fcntl() is given an open file descriptor and valid flags.
            let set = unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                flags != -1
                    && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) != -1
                    && libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != -1
            };
            if !set {
                return Err(io::Error::last_os_error());
            }
        }

        let [read, write] = ends;
        ABORT_PIPE_READ.store(read.into_raw_fd(), Ordering::Relaxed);
        ABORT_PIPE_WRITE.store(write.into_raw_fd(), Ordering::Relaxed);
    }

    Ok(())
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
        for sig in ABORT_SIGNALS {
            if !is_ignored(sig) {
                // All the hooked signals are blocked while the handler runs.
                set_handler(sig, handle_signal, hooked_signal_set())?;
            }
        }

        INSTALLED.store(true, Ordering::Relaxed);
    }

    Ok(())
}

/// Installs handlers that make `signals` be caught (see [`caught_signal`]) instead of
/// terminating the process, like `trap ACTION SIGNALS` in the shell running an upstream script.
///
/// Like the shell, which cannot trap a signal that was ignored when it was started, signals
/// that the parent process has left ignored stay ignored. `SA_RESTART` is not used, so that a
/// blocking read through [`AbortOnSignal`] is interrupted. Child processes get the default
/// action for these signals. Unlike [`install_signal_handlers`], this doesn't change how files
/// are read and written.
///
/// `SIGBUS` and `SIGTRAP` are also raised by faults, which raise them again once the handler
/// has returned. They are therefore caught only once, after which their default action
/// terminates the process.
///
/// Does nothing on non-Unix platforms.
///
/// # Errors
///
/// Returns an error if a signal handler cannot be established.
pub fn trap_signals(signals: &[libc::c_int]) -> io::Result<()> {
    #[cfg(unix)]
    for &sig in signals {
        if !is_ignored(sig) {
            let flags = if sig == libc::SIGBUS || sig == libc::SIGTRAP {
                libc::SA_RESETHAND
            } else {
                0
            };
            set_handler_with_flags(sig, handle_signal, hooked_signal_set(), flags)?;
        }
    }
    #[cfg(not(unix))]
    let _ = signals;

    Ok(())
}

/// Makes `SIGPIPE` terminate the process, like it terminates the shell running an upstream
/// script, unless the parent process has left it ignored, while writing in
/// [`write_as_subshell`] fails with a broken pipe error instead.
///
/// This is for wrappers whose upstream script writes to pipes only in subshells or child
/// processes, which `SIGPIPE` terminates instead of the shell, so that only a `SIGPIPE` sent
/// to the process terminates it.
///
/// Does nothing on non-Unix platforms.
///
/// # Errors
///
/// Returns an error if the signal handler cannot be established.
pub fn terminate_on_sigpipe() -> io::Result<()> {
    #[cfg(unix)]
    if !is_ignored(libc::SIGPIPE) {
        // Restart interrupted calls, since the handler returns only within write_as_subshell().
        set_handler_with_flags(
            libc::SIGPIPE,
            handle_sigpipe,
            hooked_signal_set(),
            libc::SA_RESTART,
        )?;
    }

    Ok(())
}

/// Runs `write`, which writes like a subshell or a child process of an upstream script, such
/// as `printf` in a subshell or `sed`, which `SIGPIPE` terminates instead of the shell.
///
/// With the handler of [`terminate_on_sigpipe`], writing to a closed pipe meanwhile makes
/// `write` fail with a broken pipe error, which the caller handles like the shell handles the
/// exit status of that command (see [`script_write_error_status`]). If `SIGPIPE` was received
/// although `write` didn't fail like that, it was sent to the process, which is then
/// terminated by it. A `SIGPIPE` sent to the process while `write` itself fails with a broken
/// pipe error cannot be told apart from the one caused by that write, so it is handled as
/// that failure.
///
/// `write` must not run in more than one thread at a time.
///
/// # Errors
///
/// Returns the error of `write`.
pub fn write_as_subshell<T>(write: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    #[cfg(unix)]
    {
        WRITING_AS_SUBSHELL.store(true, Ordering::SeqCst);
        let result = write();
        WRITING_AS_SUBSHELL.store(false, Ordering::SeqCst);

        let received = SIGPIPE_WHILE_WRITING.swap(false, Ordering::SeqCst);
        let broken_pipe = matches!(&result, Err(err) if err.kind() == io::ErrorKind::BrokenPipe);
        if received && !broken_pipe {
            raise_with_default_action(libc::SIGPIPE);
        }
        result
    }
    #[cfg(not(unix))]
    write()
}

/// Installs handlers that make `SIGALRM`, `SIGINFO` (on the platforms that have it) and
/// `SIGUSR1` request showing the progress of the file being processed (see
/// [`take_progress_request`]) instead of terminating the process.
///
/// Mirrors `message_init()` from upstream xz: the handlers are installed even if the parent
/// process has left the signals ignored, and `SA_RESTART` is not used, so a blocking read or
/// write is interrupted and then retried. Child processes get the default action for these
/// signals.
///
/// Does nothing on non-Unix platforms.
///
/// # Errors
///
/// Returns an error if a signal handler cannot be established.
pub(crate) fn install_progress_signal_handlers() -> io::Result<()> {
    #[cfg(unix)]
    {
        let mut empty = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: sigemptyset() initializes the set.
        let empty = unsafe {
            libc::sigemptyset(empty.as_mut_ptr());
            empty.assume_init()
        };
        for &sig in PROGRESS_SIGNALS {
            set_handler(sig, request_progress, empty)?;
        }
    }

    Ok(())
}

/// Installs a handler of `SIGTSTP` that stops the process like its default action, so that
/// the time during which it is stopped can be left out of the elapsed time (see
/// [`stopped_time`]), unless the parent process has left the signal ignored.
///
/// Mirrors how `signals_init()` from upstream xz installs `mytime_sigtstp_handler()`, which
/// stops the process with `SIGSTOP`. Child processes get the default action.
///
/// Does nothing on non-Unix platforms.
///
/// # Errors
///
/// Returns an error if the signal handler cannot be established.
pub(crate) fn install_stop_handler() -> io::Result<()> {
    #[cfg(unix)]
    if !is_ignored(libc::SIGTSTP) {
        set_handler(libc::SIGTSTP, handle_stop, hooked_signal_set())?;
    }

    Ok(())
}

/// Returns `true` once after a signal has requested showing the progress of the file being
/// processed (see [`install_progress_signal_handlers`]), like upstream checks and resets
/// `progress_needs_updating`.
pub(crate) fn take_progress_request() -> bool {
    PROGRESS_REQUESTED.swap(false, Ordering::Relaxed)
}

/// Discards a request to show the progress that hasn't been taken, like upstream does when
/// it starts updating the progress indicator of a file automatically.
pub(crate) fn discard_progress_request() {
    PROGRESS_REQUESTED.store(false, Ordering::Relaxed);
}

/// Returns the total time during which the process has been stopped by `SIGTSTP` (see
/// [`install_stop_handler`]), which is always zero on non-Unix platforms.
pub(crate) fn stopped_time() -> Duration {
    #[cfg(unix)]
    {
        Duration::from_millis(STOPPED_MILLIS.load(Ordering::Relaxed))
    }
    #[cfg(not(unix))]
    Duration::ZERO
}

/// What [`wait_with_pipe`] has found ready.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Readiness {
    /// The file descriptor is ready.
    Ready,
    /// Only the pipe is readable.
    Pipe,
    /// Nothing is ready before the timeout.
    TimedOut,
}

/// Waits until `fd` is ready for the `poll()` `events` (`POLLIN` or `POLLOUT`), `pipe` is
/// readable or `timeout` milliseconds have passed (forever if negative). A negative `pipe` is
/// ignored.
///
/// This uses `poll()` like upstream, except on Apple platforms, where `select()` is used if
/// the file descriptors fit into an `fd_set`: `poll()` doesn't report there that the writer
/// of a FIFO has closed it, which leaves upstream xz waiting at the end of the input of a
/// FIFO forever.
///
/// # Errors
///
/// Returns the error of `poll()` or `select()`, which is [`io::ErrorKind::Interrupted`] if
/// a signal was caught.
#[cfg(unix)]
fn wait_with_pipe(
    fd: RawFd,
    events: libc::c_short,
    pipe: RawFd,
    timeout: libc::c_int,
) -> io::Result<Readiness> {
    #[cfg(target_vendor = "apple")]
    {
        let fits = |fd: RawFd| usize::try_from(fd).is_ok_and(|fd| fd < libc::FD_SETSIZE);
        if fits(fd) && (pipe < 0 || fits(pipe)) {
            return select_with_pipe(fd, events, pipe, timeout);
        }
    }
    poll_with_pipe(fd, events, pipe, timeout)
}

/// Performs [`wait_with_pipe`] with `select()`. The file descriptors must be less than
/// `FD_SETSIZE`.
///
/// # Errors
///
/// Returns the error of `select()`. Like `poll()` in upstream, it is retried if it fails
/// with `EAGAIN`.
#[cfg(target_vendor = "apple")]
fn select_with_pipe(
    fd: RawFd,
    events: libc::c_short,
    pipe: RawFd,
    timeout: libc::c_int,
) -> io::Result<Readiness> {
    /// Returns an empty `fd_set`.
    fn empty_set() -> libc::fd_set {
        let mut set = std::mem::MaybeUninit::<libc::fd_set>::uninit();
        // SAFETY: FD_ZERO() initializes the set.
        unsafe {
            libc::FD_ZERO(set.as_mut_ptr());
            set.assume_init()
        }
    }

    let writing = events & libc::POLLOUT != 0;
    loop {
        let (mut readable, mut writable) = (empty_set(), empty_set());
        // SAFETY: the file descriptors are less than FD_SETSIZE.
        unsafe {
            libc::FD_SET(
                fd,
                if writing {
                    &mut writable
                } else {
                    &mut readable
                },
            );
            if pipe >= 0 {
                libc::FD_SET(pipe, &mut readable);
            }
        }
        // SAFETY: an all-zero timeval is a valid value, whose fields are set below.
        let mut limit: libc::timeval = unsafe { std::mem::zeroed() };
        limit.tv_sec = (timeout / 1000).into();
        limit.tv_usec = timeout % 1000 * 1000;
        let limit = if timeout < 0 {
            std::ptr::null_mut()
        } else {
            &raw mut limit
        };

        // SAFETY: the sets are valid for the duration of the call and contain only file
        // descriptors less than `nfds`, and `limit` is null or a valid timeval.
        let ready = unsafe {
            libc::select(
                fd.max(pipe) + 1,
                &raw mut readable,
                &raw mut writable,
                std::ptr::null_mut(),
                limit,
            )
        };
        // SAFETY: the sets have been initialized and `fd` is less than FD_SETSIZE.
        let fd_ready = unsafe { libc::FD_ISSET(fd, if writing { &writable } else { &readable }) };
        match ready {
            -1 => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::WouldBlock {
                    return Err(err);
                }
            }
            0 => return Ok(Readiness::TimedOut),
            _ if fd_ready => return Ok(Readiness::Ready),
            _ => return Ok(Readiness::Pipe),
        }
    }
}

/// Performs [`wait_with_pipe`] with `poll()`.
///
/// # Errors
///
/// Returns the error of `poll()`. Like upstream, `poll()` is retried if it fails with
/// `EAGAIN`.
#[cfg(unix)]
fn poll_with_pipe(
    fd: RawFd,
    events: libc::c_short,
    pipe: RawFd,
    timeout: libc::c_int,
) -> io::Result<Readiness> {
    loop {
        let mut fds = [
            libc::pollfd {
                fd,
                events,
                revents: 0,
            },
            libc::pollfd {
                fd: pipe,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` is a valid array of two elements for the duration of the call.
        match unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) } {
            -1 => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::WouldBlock {
                    return Err(err);
                }
            }
            0 => return Ok(Readiness::TimedOut),
            // The file descriptor is ready, or reading or writing it reports the end of the
            // file or an error.
            _ if fds[0].revents != 0 => return Ok(Readiness::Ready),
            _ => return Ok(Readiness::Pipe),
        }
    }
}

/// Waits until `fd` is ready for the `poll()` `events` (`POLLIN` or `POLLOUT`), `timeout`
/// milliseconds have passed (forever if negative), or a signal that aborts the operation has
/// been caught, like upstream `io_wait()`.
///
/// The pipe of [`create_abort_pipe`] is polled too, so that a signal that is caught right
/// before `poll()` is called doesn't leave it waiting.
///
/// # Returns
///
/// `true` if `fd` is ready, or `false` if the timeout has passed.
///
/// # Errors
///
/// Returns the error of [`aborted_io_error`] if a signal that aborts the operation has been
/// caught, [`io::ErrorKind::Interrupted`] if another signal was caught, and the other errors
/// of `poll()`.
#[cfg(unix)]
pub(crate) fn wait_until_ready(
    fd: RawFd,
    events: libc::c_short,
    timeout: libc::c_int,
) -> io::Result<bool> {
    loop {
        let readiness =
            wait_with_pipe(fd, events, ABORT_PIPE_READ.load(Ordering::Relaxed), timeout);
        if user_abort() {
            return Err(aborted_io_error());
        }
        match readiness? {
            Readiness::Ready => return Ok(true),
            Readiness::TimedOut => return Ok(false),
            // The signal handler writes to the pipe after recording the signal.
            Readiness::Pipe => {}
        }
    }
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
    !handlers_installed()
}

/// Returns `true` if [`install_signal_handlers`] has been called.
#[cfg(unix)]
pub(crate) fn handlers_installed() -> bool {
    INSTALLED.load(Ordering::Relaxed)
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

/// Returns the exit status of a command of an upstream script, such as `printf ... || exit
/// 2`, that failed to write to standard output with `err`: 128 plus `SIGPIPE` if standard
/// output is a closed pipe, since the command is terminated by it, and `2` otherwise.
///
/// The wrappers use this when they write to standard output themselves, because the Rust
/// runtime ignores `SIGPIPE`. If the parent process has left `SIGPIPE` ignored, and on
/// non-Unix platforms, writing to a closed pipe just fails, so the status is `2` then too.
pub fn script_write_error_status(err: &io::Error) -> i32 {
    #[cfg(unix)]
    if err.kind() == io::ErrorKind::BrokenPipe && !is_ignored(libc::SIGPIPE) {
        return 128 + libc::SIGPIPE;
    }
    #[cfg(not(unix))]
    let _ = err;
    2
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
        raise_with_default_action(sig);

        // The default action of all the hooked signals terminates the process, so this is
        // reached only if raising the signal failed. Don't exit successfully anyway.
        std::process::exit(1);
    }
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

/// Whether [`AbortOnSignal`] reads or writes.
#[derive(Debug, Clone, Copy)]
enum Direction {
    Read,
    Write,
}

/// A reader or writer that fails once a signal has been caught.
///
/// Mirrors how `io_read()` and `io_write()` in upstream xz check `user_abort`: reading and
/// writing that was interrupted by a signal is retried, unless the signal is one that aborts
/// the operation. Since the handlers don't use `SA_RESTART`, a read or write that blocks (e.g.
/// on a pipe or a terminal) is interrupted when such a signal is caught. With
/// [`Self::nonblocking`], a read or write that would block waits instead, until it can be
/// done or such a signal has been caught.
pub struct AbortOnSignal<T> {
    inner: T,
    /// The file descriptor of `inner` to wait for when reading or writing would block, if it
    /// may be in non-blocking mode.
    #[cfg(unix)]
    fd: Option<RawFd>,
}

impl<T> AbortOnSignal<T> {
    /// Wraps `inner`.
    pub fn new(inner: T) -> Self {
        Self {
            inner,
            #[cfg(unix)]
            fd: None,
        }
    }

    /// Wraps `inner`, whose file descriptor may be in non-blocking mode, like xz reads and
    /// writes standard input and output and special files.
    ///
    /// Like upstream `io_read()` and `io_write()`, a read or write that would block waits
    /// with [`wait_until_ready`] until it can be done, so that a signal caught right before
    /// it starts aborts it too.
    #[cfg(unix)]
    pub(crate) fn nonblocking(inner: T) -> Self
    where
        T: std::os::fd::AsRawFd,
    {
        let fd = inner.as_raw_fd();
        Self {
            inner,
            fd: Some(fd),
        }
    }

    /// Wraps `inner` like [`Self::new`], as non-blocking mode isn't used on non-Unix
    /// platforms.
    #[cfg(not(unix))]
    pub(crate) fn nonblocking(inner: T) -> Self {
        Self::new(inner)
    }

    /// Fails if a signal has been caught.
    fn check() -> io::Result<()> {
        if user_abort() {
            Err(aborted_io_error())
        } else {
            Ok(())
        }
    }

    /// Runs `op`, which reads or writes in `direction`, on the inner reader or writer,
    /// retrying it when it is interrupted or, with [`Self::nonblocking`], once it would no
    /// longer block, unless a signal has been caught.
    fn retry<R>(
        &mut self,
        direction: Direction,
        mut op: impl FnMut(&mut T) -> io::Result<R>,
    ) -> io::Result<R> {
        #[cfg(not(unix))]
        let _ = direction;
        loop {
            Self::check()?;
            match op(&mut self.inner) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                #[cfg(unix)]
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    let Some(fd) = self.fd else {
                        return Err(err);
                    };
                    let events = match direction {
                        Direction::Read => libc::POLLIN,
                        Direction::Write => libc::POLLOUT,
                    };
                    match wait_until_ready(fd, events, -1) {
                        Err(err) if err.kind() != io::ErrorKind::Interrupted => return Err(err),
                        _ => {}
                    }
                }
                result => return result,
            }
        }
    }
}

impl<T: io::Read> io::Read for AbortOnSignal<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.retry(Direction::Read, |inner| inner.read(buf))
    }
}

impl<T: io::Write> io::Write for AbortOnSignal<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.retry(Direction::Write, |inner| inner.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.retry(Direction::Write, io::Write::flush)
    }
}

/// Seeking isn't interrupted by signals, so like in upstream xz, it is neither checked nor
/// retried.
impl<T: io::Seek> io::Seek for AbortOnSignal<T> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read, Write};

    use super::AbortOnSignal;

    /// Test that, like with the self-pipe of upstream, waiting for a file descriptor ends
    /// once the pipe that the signal handler writes to is readable, even if the file
    /// descriptor isn't ready, and otherwise once it is ready or the timeout has passed,
    /// both with `poll()` and with the way used on this platform.
    #[cfg(unix)]
    #[test]
    fn waiting_ends_once_abort_pipe_is_readable() {
        use std::os::fd::{AsRawFd, RawFd};

        use super::{poll_with_pipe, wait_with_pipe, Readiness};

        type Wait = fn(RawFd, libc::c_short, RawFd, libc::c_int) -> io::Result<Readiness>;
        for wait in [poll_with_pipe as Wait, wait_with_pipe] {
            let (data_read, mut data_write) = io::pipe().unwrap();
            let (pipe_read, mut pipe_write) = io::pipe().unwrap();
            let (data, pipe) = (data_read.as_raw_fd(), pipe_read.as_raw_fd());

            assert_eq!(
                wait(data, libc::POLLIN, pipe, 10).unwrap(),
                Readiness::TimedOut
            );
            pipe_write.write_all(&[0]).unwrap();
            assert_eq!(
                wait(data, libc::POLLIN, pipe, 60_000).unwrap(),
                Readiness::Pipe
            );
            data_write.write_all(b"x").unwrap();
            assert_eq!(
                wait(data, libc::POLLIN, pipe, 60_000).unwrap(),
                Readiness::Ready
            );
            // Without the pipe, only the file descriptor is waited for.
            assert_eq!(
                wait(data, libc::POLLIN, -1, 60_000).unwrap(),
                Readiness::Ready
            );
            assert_eq!(
                wait(data_write.as_raw_fd(), libc::POLLOUT, -1, 60_000).unwrap(),
                Readiness::Ready
            );
        }
    }

    /// Test that waiting for a FIFO ends once its writer has closed it, which `poll()` on
    /// Apple platforms doesn't report.
    #[cfg(unix)]
    #[test]
    fn waiting_for_fifo_ends_once_writer_closes_it() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;

        use super::{wait_with_pipe, Readiness};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fifo");
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated string.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let mut reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .unwrap();
        let mut writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();

        writer.write_all(b"x").unwrap();
        let fd = reader.as_raw_fd();
        assert_eq!(
            wait_with_pipe(fd, libc::POLLIN, -1, 60_000).unwrap(),
            Readiness::Ready
        );
        let mut buf = [0; 2];
        assert_eq!(reader.read(&mut buf).unwrap(), 1);
        drop(writer);
        assert_eq!(
            wait_with_pipe(fd, libc::POLLIN, -1, 60_000).unwrap(),
            Readiness::Ready
        );
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
    }

    /// Test that reading and writing a file descriptor in non-blocking mode waits until it
    /// can be done instead of failing when it would block.
    #[cfg(unix)]
    #[test]
    fn nonblocking_io_waits_until_ready() {
        use std::os::fd::AsRawFd;

        /// Puts `fd` into non-blocking mode.
        fn set_nonblocking(fd: &impl AsRawFd) {
            let fd = fd.as_raw_fd();
            // SAFETY: fcntl() with F_GETFL and F_SETFL has no memory safety requirements.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                assert_ne!(libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK), -1);
            }
        }

        let (reader, mut writer) = io::pipe().unwrap();
        set_nonblocking(&reader);
        let feeder = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            writer.write_all(b"data").unwrap();
        });
        let mut data = Vec::new();
        AbortOnSignal::nonblocking(reader)
            .read_to_end(&mut data)
            .unwrap();
        feeder.join().unwrap();
        assert_eq!(data, b"data");

        // More than the capacity of a pipe is written while the other end reads it.
        let (mut reader, writer) = io::pipe().unwrap();
        set_nonblocking(&writer);
        let drainer = std::thread::spawn(move || {
            let mut data = Vec::new();
            reader.read_to_end(&mut data).map(|_| data.len())
        });
        let mut writer = AbortOnSignal::nonblocking(writer);
        writer.write_all(&vec![0; 1 << 20]).unwrap();
        drop(writer);
        assert_eq!(drainer.join().unwrap().unwrap(), 1 << 20);
    }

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
