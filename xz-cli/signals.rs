//! Signal handling: aborting the operation, progress requests and job control.
//!
//! After [`install_signal_handlers`], `SIGINT`, `SIGTERM`, `SIGHUP`, `SIGPIPE`, `SIGXCPU` and
//! `SIGXFSZ` only record the signal. Reads and writes through [`AbortOnSignal`] then fail, the
//! incomplete output is removed, and [`exit_if_signaled`] re-raises the signal so the parent
//! sees the same exit status as without a handler.
//!
//! A signal caught after [`AbortOnSignal`] has checked for one but before a read or write
//! starts must not leave it blocked on an idle pipe. The handler therefore also writes to a
//! self-pipe ([`create_abort_pipe`]) that [`wait_until_ready`] polls together with the file
//! descriptor.
//!
//! `SIGALRM`, `SIGINFO` and `SIGUSR1` request a progress update, and `SIGTSTP` is handled so
//! that time spent stopped isn't counted as elapsed time.
//!
//! The Rust runtime ignores `SIGPIPE` before `main()`, so whether the parent had left it
//! ignored is recorded earlier, from an executable constructor.
//!
//! The script wrappers get the signal behavior of the shell running the original script:
//! [`trap_signals`] mirrors `trap`, and [`terminate_on_sigpipe`] with [`write_as_subshell`]
//! models writes done by subshells and child processes.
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

/// Whether a progress update has been requested since the request was last taken.
static PROGRESS_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Read end of the self-pipe from [`create_abort_pipe`], or -1.
#[cfg(unix)]
static ABORT_PIPE_READ: AtomicI32 = AtomicI32::new(-1);

/// Write end of the self-pipe from [`create_abort_pipe`], or -1.
#[cfg(unix)]
static ABORT_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

/// Total milliseconds the process has spent stopped by `SIGTSTP`.
#[cfg(unix)]
static STOPPED_MILLIS: AtomicU64 = AtomicU64::new(0);

/// Whether I/O or coding has been given up because a signal was caught.
static IO_ABORTED: AtomicBool = AtomicBool::new(false);

/// Whether [`write_as_subshell`] is writing.
#[cfg(unix)]
static WRITING_AS_SUBSHELL: AtomicBool = AtomicBool::new(false);

/// Whether `SIGPIPE` arrived while [`write_as_subshell`] was writing.
#[cfg(unix)]
static SIGPIPE_WHILE_WRITING: AtomicBool = AtomicBool::new(false);

/// Whether the signal handlers have been installed.
#[cfg(unix)]
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Whether `SIGPIPE` was ignored at process start, before the Rust runtime changed it.
/// Assumed `false` on platforms where it can't be recorded.
#[cfg(unix)]
static SIGPIPE_IGNORED_AT_START: AtomicBool = AtomicBool::new(false);

/// Executable constructor that fills [`SIGPIPE_IGNORED_AT_START`] before `main()`.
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
    /// Runs before the Rust runtime is initialized, so it uses only `sigaction()` and an
    /// atomic store.
    extern "C" fn record() {
        // SAFETY: an all-zero sigaction is a valid value to be overwritten.
        let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: `old` is a valid sigaction to store the current action in.
        if unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &mut old) } == 0 {
            SIGPIPE_IGNORED_AT_START.store(old.sa_sigaction == libc::SIG_IGN, Ordering::Relaxed);
        }
    }
}

/// Signals that abort the operation.
#[cfg(unix)]
const ABORT_SIGNALS: [libc::c_int; 6] = [
    libc::SIGINT,
    libc::SIGTERM,
    libc::SIGHUP,
    libc::SIGPIPE,
    libc::SIGXCPU,
    libc::SIGXFSZ,
];

/// Signals that request a progress update.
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

/// Records the caught signal and, the first time, wakes the self-pipe.
///
/// Lock-free atomics and `write()` are async-signal-safe. Writing only once keeps the pipe
/// from filling up.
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

/// Terminates the process with `SIGPIPE`, unless [`write_as_subshell`] is writing, in which
/// case the signal is only recorded.
///
/// Lock-free atomics, `signal()` and `raise()` are async-signal-safe. `SIGPIPE` is blocked
/// while the handler runs, so the raised signal is delivered with its default action once
/// the handler returns.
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

/// Records a progress request. Storing to a lock-free atomic is async-signal-safe.
#[cfg(unix)]
extern "C" fn request_progress(_sig: libc::c_int) {
    PROGRESS_REQUESTED.store(true, Ordering::Relaxed);
}

/// Stops the process with `SIGSTOP` and adds the time spent stopped to [`STOPPED_MILLIS`].
///
/// `clock_gettime()`, `raise()` and lock-free atomics are async-signal-safe.
#[cfg(unix)]
extern "C" fn handle_stop(_sig: libc::c_int) {
    let stopped = monotonic_millis();
    // SAFETY: raise() has no memory safety requirements.
    unsafe { libc::raise(libc::SIGSTOP) };
    if let (Some(stopped), Some(continued)) = (stopped, monotonic_millis()) {
        STOPPED_MILLIS.fetch_add(continued.saturating_sub(stopped), Ordering::Relaxed);
    }
}

/// Returns the monotonic clock in milliseconds, or `None` if it can't be read.
///
/// Uses the same clock as [`std::time::Instant`], which times the progress indicator, so the
/// stopped time subtracts exactly.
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

/// Returns the set of all handled signals: [`ABORT_SIGNALS`], [`PROGRESS_SIGNALS`] and
/// `SIGTSTP`.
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

/// Like [`set_handler`], with explicit `sigaction()` flags.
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

/// Creates the self-pipe that the abort handler writes to and [`wait_until_ready`] polls.
///
/// Both ends are non-blocking and close-on-exec. Does nothing if the pipe already exists, and
/// on non-Unix platforms.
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

/// Makes `SIGINT`, `SIGTERM`, `SIGHUP`, `SIGPIPE`, `SIGXCPU` and `SIGXFSZ` abort the
/// operation instead of terminating the process.
///
/// Signals the parent left ignored stay ignored. `SA_RESTART` is not used, so blocking reads
/// and writes get interrupted. From then on, a broken pipe on output is not reported as an
/// error.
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

/// Records `signals` (see [`caught_signal`]) instead of terminating, like the shell's
/// `trap ACTION SIGNALS`.
///
/// As in the shell, signals ignored at startup stay ignored. `SA_RESTART` is not used, so a
/// blocking read through [`AbortOnSignal`] is interrupted.
///
/// `SIGBUS` and `SIGTRAP` can come from faults that re-trigger after the handler returns, so
/// they are caught only once and then fall back to the default action.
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

/// Makes `SIGPIPE` terminate the process (unless the parent left it ignored), except while
/// [`write_as_subshell`] runs, where the write fails with a broken pipe error instead.
///
/// For wrappers whose script writes only from subshells or child processes: there `SIGPIPE`
/// kills the writer, not the shell.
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

/// Runs `write` as if it were a subshell or child command of the script (e.g. `printf` in a
/// subshell, or `sed`).
///
/// With [`terminate_on_sigpipe`] active, a closed pipe makes `write` fail with a broken pipe
/// error, which the caller maps to an exit status with [`script_write_error_status`]. A
/// `SIGPIPE` received without such a failure was sent from outside, so the process is
/// terminated by it.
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

/// Makes [`PROGRESS_SIGNALS`] request a progress update (see [`take_progress_request`])
/// instead of terminating the process.
///
/// The handlers are installed even if the parent left these signals ignored, as XZ Utils
/// does. Without `SA_RESTART`, a blocking read or write is interrupted and retried, which
/// lets the progress line update promptly.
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

/// Installs a `SIGTSTP` handler that stops the process and measures the stopped time (see
/// [`stopped_time`]), unless the parent left the signal ignored.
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

/// Returns `true` once per progress request, clearing it.
pub(crate) fn take_progress_request() -> bool {
    PROGRESS_REQUESTED.swap(false, Ordering::Relaxed)
}

/// Drops a pending progress request, e.g. when automatic progress updates start.
pub(crate) fn discard_progress_request() {
    PROGRESS_REQUESTED.store(false, Ordering::Relaxed);
}

/// Returns the total time the process has spent stopped by `SIGTSTP`; always zero on
/// non-Unix platforms.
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

/// Waits until `fd` is ready for `events` (`POLLIN` or `POLLOUT`), `pipe` is readable, or
/// `timeout` milliseconds pass (forever if negative). A negative `pipe` is ignored.
///
/// On Apple platforms `select()` is preferred when the descriptors fit in an `fd_set`:
/// there `poll()` doesn't report that a FIFO's writer has closed it, so it would wait forever
/// at the end of FIFO input (XZ Utils has this bug).
///
/// # Errors
///
/// Returns the error of `poll()`/`select()`; [`io::ErrorKind::Interrupted`] if a signal was
/// caught.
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
/// Returns the error of `select()`. `EAGAIN` is retried.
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
/// Returns the error of `poll()`. `EAGAIN` is retried.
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

/// Waits until `fd` is ready for `events` (`POLLIN` or `POLLOUT`), `timeout` milliseconds
/// pass (forever if negative), or an abort signal is caught.
///
/// The self-pipe is polled too, so a signal caught just before the wait still ends it.
///
/// # Returns
///
/// `true` if `fd` is ready, `false` on timeout.
///
/// # Errors
///
/// [`aborted_io_error`] if an abort signal was caught, [`io::ErrorKind::Interrupted`] for
/// other signals, and other `poll()` errors.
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

/// Returns `true` if the parent process left `sig` ignored.
///
/// For `SIGPIPE` the action at startup is used, since the Rust runtime has changed it since.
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

/// Restores the default (terminating) action of `SIGPIPE`, unless the parent left it ignored.
///
/// For programs that don't call [`install_signal_handlers`], such as `xzdec` and
/// `xz --list`: a closed output pipe should end them silently, as in C programs.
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

/// Makes `command` start with `SIGPIPE` ignored if our parent left it ignored.
///
/// The standard library resets `SIGPIPE` to default in children, while commands run from a
/// shell script would inherit the ignored state.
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

/// Returns `true` if a broken pipe on standard output must be reported as an error.
///
/// Once [`install_signal_handlers`] has run it isn't: `SIGPIPE` then aborts like the other
/// signals, or, if ignored, the current file fails silently and the next one is processed.
#[cfg(unix)]
pub(crate) fn reports_broken_pipe() -> bool {
    !handlers_installed()
}

/// Returns `true` if [`install_signal_handlers`] has been called.
#[cfg(unix)]
pub(crate) fn handlers_installed() -> bool {
    INSTALLED.load(Ordering::Relaxed)
}

/// Returns a child's exit status as a POSIX shell's `$?`: the exit code, or 128 plus the
/// terminating signal. `None` if neither is known.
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

/// Returns the exit status a script command like `printf ... || exit 2` would have after
/// failing to write to standard output with `err`.
///
/// That is 128 plus `SIGPIPE` for a closed pipe (the command would be killed by it), and `2`
/// otherwise, including when `SIGPIPE` is ignored and on non-Unix platforms.
pub fn script_write_error_status(err: &io::Error) -> i32 {
    #[cfg(unix)]
    if err.kind() == io::ErrorKind::BrokenPipe && !is_ignored(libc::SIGPIPE) {
        return 128 + libc::SIGPIPE;
    }
    #[cfg(not(unix))]
    let _ = err;
    2
}

/// Returns the caught signal, if any.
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

/// Abort check for the coder (see
/// [`xz_pipeline::options::CompressionOptions::with_abort_check`] and
/// [`xz_pipeline::options::DecompressionOptions::with_abort_check`]).
///
/// Notices a signal when no I/O happens, e.g. while threaded coders wait for workers or
/// `--test` produces no output. Records the abort like [`aborted_io_error`].
pub(crate) fn coding_aborted() -> bool {
    let abort = user_abort();
    if abort {
        IO_ABORTED.store(true, Ordering::Relaxed);
    }
    abort
}

/// Records that I/O was given up because of a signal and returns the error to fail with.
pub(crate) fn aborted_io_error() -> io::Error {
    IO_ABORTED.store(true, Ordering::Relaxed);
    io::Error::other("Interrupted by a signal")
}

/// Returns `true` if I/O or coding was given up because of a signal.
///
/// Such failures are not reported, unlike unrelated errors that happen after the signal.
pub(crate) fn io_aborted() -> bool {
    IO_ABORTED.load(Ordering::Relaxed)
}

/// Re-raises the caught signal with its default action, so the parent sees the process
/// killed by it. Call after all cleanup. Returns if no signal was caught.
pub fn exit_if_signaled() {
    #[cfg(unix)]
    if let Some(sig) = caught_signal() {
        raise_with_default_action(sig);

        // Reached only if raising failed; still don't exit successfully.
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

/// Blocks the handled signals until dropped.
///
/// Used while finishing an output file so those steps aren't interrupted; pending signals are
/// delivered on drop. Does nothing if the handlers aren't installed.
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

/// A reader or writer that fails once an abort signal has been caught.
///
/// Interrupted calls are retried unless the signal aborts the operation. Because handlers
/// don't use `SA_RESTART`, a blocked read or write returns when such a signal arrives. With
/// `nonblocking`, an operation that would block waits for readiness or the signal.
pub struct AbortOnSignal<T> {
    inner: T,
    /// Descriptor of `inner` to wait on when an operation would block (non-blocking mode).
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

    /// Wraps `inner`, whose descriptor may be in non-blocking mode (standard streams and
    /// special files).
    ///
    /// An operation that would block waits with [`wait_until_ready`], so a signal caught
    /// right before it still aborts it.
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

    /// Same as [`Self::new`]; non-blocking mode isn't used on non-Unix platforms.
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

    /// Runs `op` on the inner value, retrying after `EINTR` and, in non-blocking mode, after
    /// waiting for readiness. Stops once an abort signal has been caught.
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

/// Seeking isn't interrupted by signals, so it is neither checked nor retried.
impl<T: io::Seek> io::Seek for AbortOnSignal<T> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read, Write};

    use super::AbortOnSignal;

    /// Waiting ends when the self-pipe is readable, when the descriptor is ready, or on
    /// timeout, both with `poll()` and with the platform's preferred method.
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

    /// Waiting on a FIFO ends once its writer closes it (Apple's `poll()` misses this).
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

    /// Non-blocking reads and writes wait for readiness instead of failing with `WouldBlock`.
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
