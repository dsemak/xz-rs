//! Tests that signals abort the operation and remove incomplete output and temporary files.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::common::{
    generate_random_data, path_with_first, write_fake_less, write_script, BinaryType,
};
use crate::MB;

/// How long to wait for a process or a file before failing the test.
const TIMEOUT: Duration = Duration::from_secs(60);

/// A child process that is killed if the test fails before it has exited.
struct ChildGuard(Child);

impl ChildGuard {
    /// Returns a command that runs the cargo binary `name` with `args` and the environment
    /// variables `env`, without standard input and output and with standard error piped.
    ///
    /// The action of `sig` is set to `action` (`SIG_DFL` or `SIG_IGN`) in the child, since the
    /// tests may be run with a signal ignored, which the tools keep ignored like upstream.
    fn command(
        name: &str,
        args: &[&Path],
        env: &[(&str, &Path)],
        sig: libc::c_int,
        action: libc::sighandler_t,
    ) -> Command {
        let mut command = BinaryType::cargo(name).command();
        command
            .args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // SAFETY: signal() is async-signal-safe.
        unsafe {
            command.pre_exec(move || {
                if libc::signal(sig, action) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command
    }

    /// Spawns `command`.
    fn spawn(command: &mut Command) -> Self {
        Self(command.spawn().unwrap())
    }

    /// Sends `sig` to the child, or to its process group if `group` is set, in which case the
    /// child must lead the group. The child must still be running.
    fn kill(&mut self, sig: libc::c_int, group: bool) {
        assert!(
            self.0.try_wait().unwrap().is_none(),
            "the child exited before signal {sig} was sent"
        );
        let pid = libc::pid_t::try_from(self.0.id()).unwrap();
        let pid = if group { -pid } else { pid };
        // SAFETY: kill() has no memory safety requirements.
        assert_eq!(unsafe { libc::kill(pid, sig) }, 0);
    }

    /// Waits for the child to exit and returns its exit status and standard error.
    fn wait(&mut self) -> (ExitStatus, String) {
        let status = self.wait_for_exit();
        (status, self.stderr())
    }

    /// Waits for the child to exit and returns its exit status, without waiting for its
    /// standard error to be closed by the processes that it may have left running.
    fn wait_for_exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "the child did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Returns the standard error of the child once it has been closed, if it is piped and
    /// has not been read yet.
    fn stderr(&mut self) -> String {
        let mut stderr = String::new();
        if let Some(mut pipe) = self.0.stderr.take() {
            pipe.read_to_string(&mut stderr).unwrap();
        }
        stderr
    }

    /// Returns `true` if a process of the process group that the child leads is running.
    fn group_exists(&self) -> bool {
        let pgid = libc::pid_t::try_from(self.0.id()).unwrap();
        // SAFETY: kill() has no memory safety requirements.
        unsafe { libc::kill(-pgid, 0) == 0 }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // The child has normally exited already, in which case this does nothing.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Waits until `condition` holds, failing the test with `what` on timeout.
fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Standard error of a child process, which a thread reads while the child runs.
struct CollectedStderr {
    data: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
}

impl CollectedStderr {
    /// Starts reading the standard error of `child`, which must be piped.
    fn start(child: &mut ChildGuard) -> Self {
        let mut pipe = child.0.stderr.take().unwrap();
        let data = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&data);
        let reader = std::thread::spawn(move || {
            let mut buf = [0; 4096];
            loop {
                match pipe.read(&mut buf).unwrap() {
                    0 => break,
                    n => collected.lock().unwrap().extend_from_slice(&buf[..n]),
                }
            }
        });
        Self { data, reader }
    }

    /// Returns what has been read so far.
    fn contents(&self) -> String {
        String::from_utf8(self.data.lock().unwrap().clone()).unwrap()
    }

    /// Returns everything once the child has closed its standard error.
    fn finish(self) -> String {
        let Self { data, reader } = self;
        reader.join().unwrap();
        let data = data.lock().unwrap();
        String::from_utf8(data.clone()).unwrap()
    }
}

/// Creates a FIFO at `path`.
fn make_fifo(path: &Path) {
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `c_path` is a valid NUL-terminated string.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
}

/// Opens the FIFO at `path` for writing once a process has opened it for reading, and
/// returns it in blocking mode.
fn open_fifo_writer(path: &Path) -> File {
    let mut writer = None;
    wait_until("the FIFO to be opened for reading", || {
        // Opening a FIFO without a reader for writing fails in non-blocking mode.
        writer = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .ok();
        writer.is_some()
    });
    let writer = writer.unwrap();
    set_nonblocking(&writer, false);
    writer
}

/// Puts the open file description of `fd` into non-blocking mode if `nonblocking` is set,
/// and otherwise into blocking mode.
fn set_nonblocking(fd: &impl AsRawFd, nonblocking: bool) {
    let fd = fd.as_raw_fd();
    // SAFETY: fcntl() with F_GETFL and F_SETFL has no memory safety requirements.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        let flags = if nonblocking {
            flags | libc::O_NONBLOCK
        } else {
            flags & !libc::O_NONBLOCK
        };
        assert_ne!(libc::fcntl(fd, libc::F_SETFL, flags), -1);
    }
}

/// Returns `true` if the open file description of `fd` is in non-blocking mode.
fn is_nonblocking(fd: &impl AsRawFd) -> bool {
    // SAFETY: fcntl() with F_GETFL has no memory safety requirements.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    assert_ne!(flags, -1);
    flags & libc::O_NONBLOCK != 0
}

/// Writes chunks of data to `writer` until `done` holds, failing the test with `what` on
/// timeout.
fn feed_until(writer: &mut impl Write, what: &str, mut done: impl FnMut() -> bool) {
    let chunk = generate_random_data(64 * 1024);
    wait_until(what, || {
        writer.write_all(&chunk).unwrap();
        done()
    });
}

/// Asserts that `line` shows the progress in the columns of the progress indicator like
/// upstream does when a signal requests it while the size of the input isn't known: an
/// unknown percentage and the sizes in MiB, without the speed and the elapsed time before
/// they are known, between carriage returns.
fn assert_progress_columns(line: &str) {
    assert!(line.starts_with("\r  --- % "), "{line:?}");
    assert!(line.ends_with('\r'), "{line:?}");
    assert!(
        line.contains(" MiB / ") && line.contains(" MiB "),
        "{line:?}"
    );
    assert_eq!(line.len(), 81, "{line:?}");
}

/// Returns the number of entries in `dir`.
fn entry_count(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

/// Compresses `data` to `path` with our xz.
fn write_xz(path: &Path, data: &[u8]) {
    write_compressed("xz", &[], path, data);
}

/// Compresses `data` to `path` with our `program` (`xz` or `lzma`) and the options `args`.
fn write_compressed(program: &str, args: &[&str], path: &Path, data: &[u8]) {
    let mut child = BinaryType::cargo(program)
        .command()
        .arg("-c")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let data = data.to_vec();
    let writer = std::thread::spawn(move || std::io::Write::write_all(&mut stdin, &data));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(output.status.success());
    std::fs::write(path, output.stdout).unwrap();
}

/// Like upstream, SIGINT, SIGTERM and SIGHUP during compression remove the incomplete output,
/// keep the input and terminate xz with the signal without an error message.
#[test]
fn signal_during_compression_removes_output() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let output = dir.path().join("input.xz");
    // Compressing this takes several seconds, so the signal arrives while xz is writing.
    std::fs::write(&input, generate_random_data(16 * MB)).unwrap();

    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let mut child = ChildGuard::spawn(&mut ChildGuard::command(
            "xz",
            &[Path::new("-6e"), Path::new("-T1"), Path::new("-k"), &input],
            &[],
            sig,
            libc::SIG_DFL,
        ));
        wait_until("the output to be created", || output.exists());
        child.kill(sig, false);

        let (status, stderr) = child.wait();
        assert_eq!(status.signal(), Some(sig), "signal {sig}: {status:?}");
        assert_eq!(stderr, "", "signal {sig}");
        assert!(!output.exists(), "signal {sig}: the output was not removed");
        assert!(input.exists(), "signal {sig}: the input was removed");
    }
}

/// Like upstream, a signal stops multi-threaded compression promptly also while the encoder
/// waits for its worker threads to compress a block, instead of once the block is complete.
#[test]
fn signal_during_multi_threaded_compression_stops_promptly() {
    /// Upstream exits about 0.3 seconds after the signal, the timeout of its encoder. The
    /// bound is far below the time needed to compress the block, so waiting for the block
    /// to be completed fails the test also on fast machines.
    const MAX_DELAY: Duration = Duration::from_secs(2);

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let output = dir.path().join("input.xz");
    // The input fits in one block of `-6`, which takes much longer than `MAX_DELAY` to
    // compress with `-e`, so the encoder waits for its worker when the signal arrives.
    // `-T+1` selects the multi-threaded encoder with one thread.
    std::fs::write(&input, generate_random_data(24 * MB)).unwrap();

    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let mut child = ChildGuard::spawn(&mut ChildGuard::command(
            "xz",
            &[Path::new("-6e"), Path::new("-T+1"), Path::new("-k"), &input],
            &[],
            sig,
            libc::SIG_DFL,
        ));
        wait_until("the output to be created", || output.exists());
        // Give xz time to pass all of the input to the worker thread. A signal that arrives
        // while xz is still reading stops it promptly as well.
        std::thread::sleep(Duration::from_millis(500));
        child.kill(sig, false);
        let signaled = Instant::now();

        let (status, stderr) = child.wait();
        let delay = signaled.elapsed();
        assert!(delay < MAX_DELAY, "signal {sig}: exited after {delay:?}");
        assert_eq!(status.signal(), Some(sig), "signal {sig}: {status:?}");
        assert_eq!(stderr, "", "signal {sig}");
        assert!(!output.exists(), "signal {sig}: the output was not removed");
        assert!(input.exists(), "signal {sig}: the input was removed");
    }
}

/// Like upstream, a signal stops multi-threaded decompression promptly also while xz neither
/// reads nor writes, instead of once all of the input has been decompressed.
#[test]
fn signal_during_multi_threaded_decompression_stops_promptly() {
    /// Upstream exits about 0.1 seconds after the signal. The bound is far below the time
    /// needed to decompress the input, so decompressing all of it fails the test also on
    /// fast machines.
    const MAX_DELAY: Duration = Duration::from_secs(2);
    /// Number of copies of the compressed Stream that the input consists of.
    const STREAMS: usize = 128;

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.xz");
    let output = dir.path().join("input");
    // Zeros compress so well that the 2 GiB of the concatenated Streams of 8 Blocks each
    // take only a few hundred KiB, which xz reads long before it has decoded them. With
    // `--test`, it then decodes them without reading or writing anything.
    write_compressed(
        "xz",
        &["-1", "-T2", "--block-size=2MiB"],
        &input,
        &vec![0; 16 * MB],
    );
    let stream = std::fs::read(&input).unwrap();
    std::fs::write(&input, stream.repeat(STREAMS)).unwrap();

    // Like upstream, xz uses the multi-threaded decoder for .xz input both with the default
    // automatic format detection and with `--format=xz`. `-t` covers the case without any
    // I/O after the input has been read, and `-dk` checks that the partial output is removed.
    for format in [None, Some("--format=xz")] {
        for operation in ["-t", "-dk"] {
            let mut args = vec![Path::new(operation)];
            args.extend(format.map(Path::new));
            args.extend([Path::new("-T2"), &input]);
            let mut child = ChildGuard::spawn(&mut ChildGuard::command(
                "xz",
                &args,
                &[],
                libc::SIGTERM,
                libc::SIG_DFL,
            ));
            if operation == "-dk" {
                wait_until("the output to be created", || output.exists());
            }
            // Give xz time to read all of the input.
            std::thread::sleep(Duration::from_millis(500));
            child.kill(libc::SIGTERM, false);
            let signaled = Instant::now();

            let what = format!("{} {operation}", format.unwrap_or("(no --format)"));
            let (status, stderr) = child.wait();
            let delay = signaled.elapsed();
            assert!(delay < MAX_DELAY, "{what}: exited after {delay:?}");
            assert_eq!(status.signal(), Some(libc::SIGTERM), "{what}: {status:?}");
            assert_eq!(stderr, "", "{what}");
            assert!(!output.exists(), "{what}: the output was not removed");
            assert!(input.exists(), "{what}: the input was removed");
        }
    }
}

/// Like upstream, which calls `lzma_get_progress()` when it shows the statistics of
/// `--verbose` after a signal has aborted decompression, they count the data that the
/// threads of the multi-threaded decoder have decoded while xz waited for more input, as
/// with one thread, instead of being left out as if nothing had been decoded.
#[test]
fn verbose_statistics_after_signal_count_data_decoded_by_threads() {
    let dir = tempfile::tempdir().unwrap();
    let compressed = dir.path().join("text.xz");
    let text: String = (0..100_000_u64)
        .map(|i| format!("line {} of the test data\n", i * i % 7919))
        .collect();
    // The Blocks have their sizes in their headers, so that the threads decode them.
    write_compressed(
        "xz",
        &["-1", "-T2", "--block-size=256KiB"],
        &compressed,
        text.as_bytes(),
    );
    let data = std::fs::read(&compressed).unwrap();

    let mut statistics = Vec::new();
    for threads in ["-T1", "-T2"] {
        let mut command = ChildGuard::command(
            "xz",
            &[Path::new("-dcv"), Path::new(threads)],
            &[],
            libc::SIGTERM,
            libc::SIG_DFL,
        );
        command.stdin(Stdio::piped());
        let mut child = ChildGuard::spawn(&mut command);
        let mut stdin = child.0.stdin.take().unwrap();
        stdin.write_all(&data[..data.len() / 2]).unwrap();
        // Give xz time to read the input and its threads time to decode it. Decoding these
        // few hundred KiB takes a few milliseconds, so a second leaves a wide margin; the
        // progress requested by a signal can't tell when it is done, since it shows the
        // sizes only in MiB.
        std::thread::sleep(Duration::from_secs(1));
        child.kill(libc::SIGTERM, false);

        let (status, stderr) = child.wait();
        drop(stdin);
        assert_eq!(
            status.signal(),
            Some(libc::SIGTERM),
            "{threads}: {status:?}"
        );
        let line = stderr.strip_suffix('\n').unwrap_or_default();
        assert!(!line.contains('\n'), "{threads}: {stderr:?}");
        // The elapsed time follows the sizes and the ratio.
        let sizes = line.split(", ").next().unwrap_or_default();
        assert!(sizes.starts_with("(stdin): "), "{threads}: {stderr:?}");
        statistics.push(sizes.to_string());
    }
    assert_eq!(statistics[0], statistics[1]);
}

/// Like upstream, the statistics of `--verbose` are shown also when a signal aborts
/// multi-threaded compression, which waits for more input to fill its Block.
#[test]
fn verbose_statistics_after_signal_during_multi_threaded_compression() {
    let mut command = ChildGuard::command(
        "xz",
        &[Path::new("-cv"), Path::new("-T2")],
        &[],
        libc::SIGTERM,
        libc::SIG_DFL,
    );
    command.stdin(Stdio::piped());
    let mut child = ChildGuard::spawn(&mut command);
    let mut stdin = child.0.stdin.take().unwrap();
    stdin.write_all(&generate_random_data(MB)).unwrap();
    // Give xz time to hand the input to its threads, which write the Stream Header.
    std::thread::sleep(Duration::from_secs(1));
    child.kill(libc::SIGTERM, false);

    let (status, stderr) = child.wait();
    drop(stdin);
    assert_eq!(status.signal(), Some(libc::SIGTERM), "{status:?}");
    let line = stderr.strip_suffix('\n').unwrap_or_default();
    assert!(!line.contains('\n'), "{stderr:?}");
    assert!(line.starts_with("(stdin): "), "{stderr:?}");
    assert!(line.contains(" / ") && line.contains(" = "), "{stderr:?}");
}

/// Like upstream, a signal that the parent has left ignored stays ignored.
#[test]
fn ignored_signal_does_not_abort_compression() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let output = dir.path().join("input.xz");
    std::fs::write(&input, generate_random_data(2 * MB)).unwrap();

    let mut child = ChildGuard::spawn(&mut ChildGuard::command(
        "xz",
        &[Path::new("-6e"), Path::new("-T1"), Path::new("-k"), &input],
        &[],
        libc::SIGHUP,
        libc::SIG_IGN,
    ));
    wait_until("the output to be created", || output.exists());
    child.kill(libc::SIGHUP, false);

    let (status, stderr) = child.wait();
    assert!(status.success(), "{status:?}: {stderr}");
    assert!(output.exists());
}

/// A signal interrupts reading from an idle pipe and writing to a full pipe, so that xz
/// terminates without waiting for the other end of the pipe.
#[test]
fn signal_aborts_blocked_io() {
    let dir = tempfile::tempdir().unwrap();
    let compressed = dir.path().join("zeros.xz");
    write_xz(&compressed, &vec![0; 8 * MB]);

    // Reading: standard input is a pipe that is kept open without data.
    let mut reader =
        ChildGuard::command("xz", &[Path::new("-c")], &[], libc::SIGTERM, libc::SIG_DFL);
    reader.stdin(Stdio::piped());
    // Writing: standard output is a pipe that is never read, which fills up.
    let mut writer = ChildGuard::command(
        "xz",
        &[Path::new("-dc"), &compressed],
        &[],
        libc::SIGTERM,
        libc::SIG_DFL,
    );
    writer.stdout(Stdio::piped());

    for (what, mut command) in [("reading", reader), ("writing", writer)] {
        let mut child = ChildGuard::spawn(&mut command);
        // Give xz time to block in the read or write.
        std::thread::sleep(Duration::from_millis(300));
        child.kill(libc::SIGTERM, false);

        let (status, stderr) = child.wait();
        assert_eq!(status.signal(), Some(libc::SIGTERM), "{what}: {status:?}");
        assert_eq!(stderr, "", "{what}");
    }
}

/// Like upstream, which reads one name at a time from the list given with `--files`, each
/// file is processed as soon as its name has been read, before the list ends, and a signal
/// interrupts waiting for the next name.
#[test]
fn files_list_is_processed_as_names_arrive() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a", "b"] {
        std::fs::write(dir.path().join(name), name).unwrap();
    }

    let mut command = ChildGuard::command(
        "xz",
        &[Path::new("-kv"), Path::new("-T1"), Path::new("--files")],
        &[],
        libc::SIGTERM,
        libc::SIG_DFL,
    );
    command.current_dir(dir.path()).stdin(Stdio::piped());
    let mut child = ChildGuard::spawn(&mut command);
    let mut stdin = child.0.stdin.take().unwrap();
    let stderr = CollectedStderr::start(&mut child);

    // The statistics of `--verbose` follow the processing of each file.
    for (name, statistics) in [("a", 1), ("b", 2)] {
        stdin.write_all(format!("{name}\n").as_bytes()).unwrap();
        wait_until(&format!("{name} to be compressed"), || {
            stderr.contents().lines().count() == statistics
        });
    }
    child.kill(libc::SIGTERM, false);

    let status = child.wait_for_exit();
    drop(stdin);
    let stderr = stderr.finish();
    assert_eq!(status.signal(), Some(libc::SIGTERM), "{status:?}: {stderr}");
    let lines: Vec<&str> = stderr.lines().collect();
    assert!(
        matches!(lines[..], [a, b] if a.starts_with("a: ") && b.starts_with("b: ")),
        "{stderr}"
    );
    assert!(dir.path().join("a.xz").exists());
    assert!(dir.path().join("b.xz").exists());
}

/// The signals that request the progress like in upstream xz.
fn progress_signals() -> Vec<libc::c_int> {
    #[allow(unused_mut)]
    let mut signals = vec![libc::SIGUSR1, libc::SIGALRM];
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd",
    ))]
    signals.push(libc::SIGINFO);
    signals
}

/// Like upstream, `SIGUSR1`, `SIGALRM` and `SIGINFO` don't terminate xz but make it show the
/// progress of the file being processed once, also without `--verbose` and when the parent
/// has left the signal ignored: the name of the file and then the progress in the columns of
/// the progress indicator on a line of its own, as standard error isn't a terminal. With
/// `--verbose`, the final statistics follow once the file has been processed, without its
/// name again.
#[test]
fn progress_signals_show_progress_once() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("fifo");
    make_fifo(&fifo);
    let name = fifo.to_str().unwrap();

    for sig in progress_signals() {
        for (verbose, action) in [
            (false, libc::SIG_DFL),
            (true, libc::SIG_DFL),
            (false, libc::SIG_IGN),
        ] {
            let what = format!(
                "signal {sig}, verbose {verbose}, ignored {}",
                action == libc::SIG_IGN
            );
            // A FIFO is read with `--stdout`, so that the test controls when data arrives.
            let mut args = vec![Path::new("-c"), Path::new("-T1"), &fifo];
            if verbose {
                args.push(Path::new("-v"));
            }
            let mut child =
                ChildGuard::spawn(&mut ChildGuard::command("xz", &args, &[], sig, action));
            let stderr = CollectedStderr::start(&mut child);

            // xz has handled the signals since before it opened the FIFO.
            let mut writer = open_fifo_writer(&fifo);
            writer.write_all(&generate_random_data(64 * 1024)).unwrap();
            child.kill(sig, false);
            // The progress is shown after xz has processed more data.
            feed_until(&mut writer, &what, || stderr.contents().ends_with("\r\n"));
            drop(writer);

            let (status, _) = child.wait();
            let stderr = stderr.finish();
            assert!(status.success(), "{what}: {status:?}: {stderr:?}");
            let lines: Vec<&str> = stderr.split('\n').collect();
            assert_eq!(
                lines.len(),
                if verbose { 4 } else { 3 },
                "{what}: {stderr:?}"
            );
            assert_eq!(lines[0], format!("{name} (1/1)"), "{what}");
            assert_progress_columns(lines[1]);
            if verbose {
                assert!(
                    lines[2].starts_with(&format!("{name}: ")),
                    "{what}: {stderr:?}"
                );
            }
            assert_eq!(lines.last(), Some(&""), "{what}");
        }
    }
}

/// Like upstream, which handles `SIGTSTP` to stop itself with `SIGSTOP`, the time during
/// which xz is stopped doesn't count as elapsed time in its progress.
#[test]
fn stopped_time_is_not_elapsed_time() {
    /// How long xz is kept stopped, which is longer than it usually runs in this test, so
    /// that the elapsed time would exceed the time it has been running if it counted.
    const STOPPED: Duration = Duration::from_secs(4);

    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("fifo");
    make_fifo(&fifo);

    let spawned = Instant::now();
    let mut child = ChildGuard::spawn(&mut ChildGuard::command(
        "xz",
        &[Path::new("-c"), Path::new("-T1"), &fifo],
        &[],
        libc::SIGTSTP,
        libc::SIG_DFL,
    ));
    let stderr = CollectedStderr::start(&mut child);
    let mut writer = open_fifo_writer(&fifo);
    writer.write_all(&generate_random_data(64 * 1024)).unwrap();

    child.kill(libc::SIGTSTP, false);
    let pid = libc::pid_t::try_from(child.0.id()).unwrap();
    let mut status = 0;
    wait_until("xz to stop", || {
        // SAFETY: `status` is valid for storing the status. WUNTRACED reports the child
        // having been stopped without reaping it.
        let ret = unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED | libc::WNOHANG) };
        assert_ne!(ret, -1);
        ret == pid
    });
    assert!(libc::WIFSTOPPED(status), "{status:#x}");
    assert_eq!(libc::WSTOPSIG(status), libc::SIGSTOP);
    std::thread::sleep(STOPPED);
    child.kill(libc::SIGCONT, false);

    child.kill(libc::SIGUSR1, false);
    feed_until(&mut writer, "the progress", || {
        stderr.contents().ends_with("\r\n")
    });
    // xz has been stopped at least for `STOPPED` since it was started.
    let running = spawned.elapsed().saturating_sub(STOPPED);
    drop(writer);

    let (status, _) = child.wait();
    let stderr = stderr.finish();
    assert!(status.success(), "{status:?}: {stderr:?}");
    let progress = stderr.split('\n').nth(1).unwrap();
    assert_progress_columns(progress);
    // The elapsed time is shown as `M:SS`, and not at all before the first second.
    let elapsed = progress
        .split_whitespace()
        .find_map(|column| column.split_once(':'))
        .map_or(0, |(minutes, seconds)| {
            minutes.parse::<u64>().unwrap() * 60 + seconds.parse::<u64>().unwrap()
        });
    assert!(elapsed <= running.as_secs(), "{running:?}: {progress:?}");
}

/// Like upstream, xz reads standard input and writes standard output in non-blocking mode
/// while it processes them, so that a signal caught right before a read or write that would
/// block isn't missed, and restores their mode afterwards. Standard output isn't changed
/// with `--test`, which doesn't write it.
#[test]
fn stdin_and_stdout_are_nonblocking_while_processed() {
    for test in [false, true] {
        let (stdin_reader, mut stdin_writer) = std::io::pipe().unwrap();
        let (mut stdout_reader, stdout_writer) = std::io::pipe().unwrap();
        // The file status flags belong to the pipe ends that are shared with xz.
        let (stdin, stdout) = (
            stdin_reader.try_clone().unwrap(),
            stdout_writer.try_clone().unwrap(),
        );
        let args = [Path::new(if test { "-t" } else { "-c" }), Path::new("-T1")];
        let mut command = ChildGuard::command("xz", &args, &[], libc::SIGTERM, libc::SIG_DFL);
        command.stdin(stdin_reader).stdout(stdout_writer);
        let mut child = ChildGuard::spawn(&mut command);
        // Only xz keeps the other end of the pipe of its standard output open.
        drop(command);
        let stdout_data = std::thread::spawn(move || {
            let mut data = Vec::new();
            stdout_reader.read_to_end(&mut data).unwrap();
            data
        });

        let what = format!("test {test}");
        wait_until(&what, || is_nonblocking(&stdin));
        stdin_writer.write_all(b"data").unwrap();
        if !test {
            wait_until(&what, || is_nonblocking(&stdout));
        }
        drop(stdin_writer);

        let (status, stderr) = child.wait();
        assert_eq!(status.success(), !test, "{what}: {status:?}: {stderr}");
        assert!(!is_nonblocking(&stdin), "{what}");
        assert!(!is_nonblocking(&stdout), "{what}");
        drop(stdout);
        assert_eq!(stdout_data.join().unwrap().is_empty(), test, "{what}");
    }
}

/// Like upstream, xzdec and lzmadec, which don't handle signals, read standard input and
/// write standard output in blocking mode, so that a signal that terminates them doesn't
/// leave the open file descriptions they share with the parent in non-blocking mode.
#[test]
fn xzdec_leaves_stdin_and_stdout_blocking_when_terminated_by_signal() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![0; 4 * MB];
    let xz = dir.path().join("a.xz");
    let lzma = dir.path().join("a.lzma");
    write_xz(&xz, &data);
    write_compressed("lzma", &[], &lzma, &data);

    for (name, input) in [("xzdec", &xz), ("lzmadec", &lzma)] {
        let (stdin_reader, mut stdin_writer) = std::io::pipe().unwrap();
        let (stdout_reader, stdout_writer) = std::io::pipe().unwrap();
        // The file status flags belong to the pipe ends that are shared with the tool.
        let (stdin, stdout) = (
            stdin_reader.try_clone().unwrap(),
            stdout_writer.try_clone().unwrap(),
        );
        let mut command = ChildGuard::command(name, &[], &[], libc::SIGINT, libc::SIG_DFL);
        command.stdin(stdin_reader).stdout(stdout_writer);
        let mut child = ChildGuard::spawn(&mut command);
        drop(command);
        // Like upstream with stdio, the tool reads until its buffer is full or at the end of
        // the input, which is shorter.
        stdin_writer
            .write_all(&std::fs::read(input).unwrap())
            .unwrap();
        drop(stdin_writer);

        // Standard output is never read, so the tool blocks writing it once the pipe is full,
        // and while it is decompressing, both are in the mode they will have when it's killed.
        wait_until(name, || {
            let mut pending: libc::c_int = 0;
            // SAFETY: FIONREAD stores the number of bytes in the pipe into `pending`.
            let result =
                unsafe { libc::ioctl(stdout_reader.as_raw_fd(), libc::FIONREAD, &mut pending) };
            assert_ne!(result, -1);
            pending > 0
        });
        assert!(!is_nonblocking(&stdin), "{name}");
        assert!(!is_nonblocking(&stdout), "{name}");

        child.kill(libc::SIGINT, false);
        let (status, stderr) = child.wait();
        assert_eq!(status.signal(), Some(libc::SIGINT), "{name}: {status:?}");
        assert_eq!(stderr, "", "{name}");
        assert!(!is_nonblocking(&stdin), "{name}");
        assert!(!is_nonblocking(&stdout), "{name}");
    }
}

/// Files used to test the helper tools.
///
/// The tools are run with `sh` as diff, cmp or pager, so that the first decompressed file, a
/// script, is run by `sh` while the tool waits for it and its temporary files, if any, exist.
/// With `sh` as grep, the pattern is the uncompressed script.
/// The script writes its process ID to `marker` once it runs (see
/// [`HelperFixture::script_exists`]) and then waits until `gate` has been removed,
/// which the tests do only after sending the signal. Using `sh` avoids executing a script
/// that the test has just written, which may fail with ETXTBSY.
struct HelperFixture {
    _dir: tempfile::TempDir,
    /// Compressed script
    script: PathBuf,
    /// The script uncompressed
    plain_script: PathBuf,
    /// Another compressed file
    other: PathBuf,
    /// Directory for the temporary files of the tools
    tmp: PathBuf,
    /// File to which the script writes its process ID
    marker: PathBuf,
    /// File whose removal ends the script
    gate: PathBuf,
}

impl HelperFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("script.xz");
        let plain_script = dir.path().join("script");
        let other = dir.path().join("other.xz");
        let tmp = dir.path().join("tmp");
        let marker = dir.path().join("marker");
        let gate = dir.path().join("gate");
        // The script ends after about a minute anyway, in case the test fails without
        // removing the gate.
        // The marker is renamed into place so that it never shows without the process ID.
        let source = b"echo $$ > \"$MARKER.new\" && mv \"$MARKER.new\" \"$MARKER\"\n\
              i=0\n\
              while [ -e \"$GATE\" ] && [ \"$i\" -lt 600 ]; do sleep 0.1; i=$((i + 1)); done\n";
        write_xz(&script, source);
        std::fs::write(&plain_script, source).unwrap();
        write_xz(&other, b"other\n");
        std::fs::create_dir(&tmp).unwrap();
        Self {
            _dir: dir,
            script,
            plain_script,
            other,
            tmp,
            marker,
            gate,
        }
    }

    /// Returns whether the process of the script that has written the marker still exists.
    fn script_exists(&self) -> bool {
        let pid: libc::pid_t = std::fs::read_to_string(&self.marker)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: kill() has no memory safety requirements.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// Returns a command that runs the helper tool `name` with `args`, with `sh` as the
    /// program named by the environment variable `program_var`, in a process group of its
    /// own, and resets the marker and the gate.
    fn command(&self, name: &str, args: &[&Path], program_var: &str, sig: libc::c_int) -> Command {
        if self.marker.exists() {
            std::fs::remove_file(&self.marker).unwrap();
        }
        std::fs::write(&self.gate, b"").unwrap();

        let mut command = ChildGuard::command(
            name,
            args,
            &[
                (program_var, Path::new("sh")),
                ("TMPDIR", &self.tmp),
                ("MARKER", &self.marker),
                ("GATE", &self.gate),
            ],
            sig,
            libc::SIG_DFL,
        );
        command.process_group(0);
        command
    }
}

/// Like upstream, which traps no signals where it compares through `/dev/fd`, a signal
/// terminates xzdiff and xzcmp at once, also while they decompress standard input for diff or
/// cmp and no data arrives. Like upstream, diff or cmp and the decompressors keep running
/// unless the signal is sent to the process group too.
#[test]
fn signal_terminates_xzdiff_and_xzcmp_at_once() {
    let fixture = HelperFixture::new();

    for (name, program_var) in [("xzdiff", "DIFF"), ("xzcmp", "CMP")] {
        for second in [fixture.other.as_path(), Path::new("-")] {
            for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGPIPE] {
                for group in [false, true] {
                    let what = format!("{name} {second:?}, signal {sig}, group {group}");
                    // Standard input is kept open without data until the tool has exited, so
                    // that the decompressor of `-` is blocked reading it.
                    let mut command =
                        fixture.command(name, &[&fixture.script, second], program_var, sig);
                    command.stdin(Stdio::piped());
                    let mut child = ChildGuard::spawn(&mut command);
                    let stdin = child.0.stdin.take();
                    wait_until("the script to run", || fixture.marker.exists());
                    child.kill(sig, group);

                    // The script runs until the gate is removed, unless the signal terminated
                    // it, and its process keeps standard error open.
                    let status = child.wait_for_exit();
                    let script_running = fixture.script_exists();
                    std::fs::remove_file(&fixture.gate).unwrap();
                    drop(stdin);
                    assert_eq!(status.signal(), Some(sig), "{what}: {status:?}");
                    assert_eq!(child.stderr(), "", "{what}");
                    if !group {
                        assert!(script_running, "{what}: the script was terminated");
                    }
                }
            }
        }
    }
}

/// Like upstream, which traps `SIGINT`, `SIGQUIT`, `SIGTRAP`, signal 10, `SIGPIPE` and
/// `SIGTERM` and handles them once the pager has exited, such a signal makes xzmore exit
/// without showing further files, with status 1 since standard input is not a terminal whose
/// settings `stty` restores, whether the signal terminated the pager or not. Other signals,
/// such as `SIGHUP` and `SIGUSR2`, terminate it at once. This holds also when xzmore shows standard input.
#[test]
fn signal_makes_xzmore_exit_once_the_pager_has_exited() {
    let fixture = HelperFixture::new();
    let output = fixture.tmp.join("output");
    let script = std::fs::read(&fixture.script).unwrap();

    // The signals are given with whether they terminate xzmore at once and whether they are
    // sent to the process group too. `SIGQUIT` and `SIGTRAP` aren't sent to the process
    // group, where they would make the pager dump core.
    let cases = [
        (libc::SIGINT, false, &[false, true][..]),
        (libc::SIGQUIT, false, &[false]),
        (libc::SIGTRAP, false, &[false]),
        (libc::SIGTERM, false, &[false, true]),
        (libc::SIGPIPE, false, &[false, true]),
        (libc::SIGHUP, true, &[false, true]),
        (libc::SIGUSR2, true, &[false, true]),
    ];
    for from_stdin in [false, true] {
        for (sig, immediate, groups) in cases {
            for &group in groups {
                let what = format!("stdin {from_stdin}, signal {sig}, group {group}");
                let files: &[&Path] = if from_stdin {
                    &[]
                } else {
                    &[&fixture.script, &fixture.other]
                };
                let mut command = fixture.command("xzmore", files, "PAGER", sig);
                command.stdout(File::create(&output).unwrap());
                if from_stdin {
                    command.stdin(Stdio::piped());
                }
                let mut child = ChildGuard::spawn(&mut command);
                if let Some(mut stdin) = child.0.stdin.take() {
                    stdin.write_all(&script).unwrap();
                }
                wait_until("the pager to run", || fixture.marker.exists());
                child.kill(sig, group);

                if immediate {
                    let status = child.wait_for_exit();
                    std::fs::remove_file(&fixture.gate).unwrap();
                    assert_eq!(status.signal(), Some(sig), "{what}: {status:?}");
                } else {
                    std::fs::remove_file(&fixture.gate).unwrap();
                    let status = child.wait_for_exit();
                    assert_eq!(status.code(), Some(1), "{what}: {status:?}");
                }
                assert_eq!(child.stderr(), "", "{what}");
                let shown = std::fs::read_to_string(&output).unwrap();
                assert!(!shown.contains("other"), "{what}: {shown}");
                std::fs::remove_file(&output).unwrap();
                assert_eq!(entry_count(&fixture.tmp), 0, "{what}");
            }
        }
    }
}

/// Like the shell running the upstream script, a signal sent to xzgrep terminates it at once,
/// `SIGPIPE` too, while grep keeps running.
#[test]
fn signal_terminates_xzgrep_at_once() {
    let fixture = HelperFixture::new();

    for sig in [libc::SIGPIPE, libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let what = format!("signal {sig}");
        // Standard input is kept open without data until xzgrep has exited.
        let mut command = fixture.command(
            "xzgrep",
            &[&fixture.plain_script, Path::new("-")],
            "GREP",
            sig,
        );
        command.stdin(Stdio::piped());
        let mut child = ChildGuard::spawn(&mut command);
        let stdin = child.0.stdin.take();
        wait_until("grep to run", || fixture.marker.exists());
        child.kill(sig, false);

        let status = child.wait_for_exit();
        let grep_running = fixture.script_exists();
        std::fs::remove_file(&fixture.gate).unwrap();
        drop(stdin);
        assert_eq!(status.signal(), Some(sig), "{what}: {status:?}");
        assert_eq!(child.stderr(), "", "{what}");
        assert!(grep_running, "{what}: grep was terminated");
    }
}

/// Like upstream, whose `true <"$file"` waits for a writer, xzdiff and xzcmp wait for a writer
/// of a FIFO operand before they start diff or cmp or decompress anything, whether the FIFO
/// is decompressed or not, and a signal terminates them meanwhile.
#[test]
fn signal_while_opening_fifo_terminates_xzdiff_and_xzcmp() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain");
    let compressed = dir.path().join("compressed.xz");
    let fifo = dir.path().join("fifo");
    let compressed_fifo = dir.path().join("fifo.xz");
    std::fs::write(&plain, b"plain\n").unwrap();
    write_xz(&compressed, b"compressed\n");
    for path in [&fifo, &compressed_fifo] {
        make_fifo(path);
    }

    let cases: [&[&Path]; 4] = [
        &[&compressed_fifo, &plain],
        &[&compressed, &compressed_fifo],
        &[&compressed, &fifo],
        &[&fifo, &compressed],
    ];
    for name in ["xzdiff", "xzcmp"] {
        // Starting a binary for the first time can take long (e.g. while macOS checks it), so
        // do that before relying on the delay below.
        let status = BinaryType::cargo(name)
            .command()
            .arg("--version")
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{name} --version: {status:?}");

        for args in cases {
            for sig in [libc::SIGINT, libc::SIGTERM] {
                let what = format!("{name} {args:?}, signal {sig}");
                let mut command = ChildGuard::command(name, args, &[], sig, libc::SIG_DFL);
                command.process_group(0);
                let mut child = ChildGuard::spawn(&mut command);
                // Nothing shows when the FIFO is being opened, so give the tool time to get
                // there. The assertions hold whenever the signal arrives; the delay only makes
                // it likely that the signal interrupts the blocked open().
                std::thread::sleep(Duration::from_millis(500));
                child.kill(sig, false);

                let (status, stderr) = child.wait();
                assert_eq!(status.signal(), Some(sig), "{what}: {status:?}: {stderr}");
                assert_eq!(stderr, "", "{what}");
                assert!(!child.group_exists(), "{what}: a child process was started");
            }
        }
    }
}

/// xzdiff and xzcmp report the exit status of diff or cmp also if the parent process has left
/// `SIGCHLD` ignored, which would make the kernel reap their child processes on its own.
#[test]
fn xzdiff_and_xzcmp_with_sigchld_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain");
    let compressed = dir.path().join("compressed.xz");
    std::fs::write(&plain, b"plain\n").unwrap();
    write_xz(&compressed, b"compressed\n");

    for name in ["xzdiff", "xzcmp"] {
        let mut command = ChildGuard::command(
            name,
            &[&compressed, &plain],
            &[],
            libc::SIGCHLD,
            libc::SIG_IGN,
        );
        let (status, stderr) = ChildGuard::spawn(&mut command).wait();
        assert_eq!(status.code(), Some(1), "{name}: {status:?}: {stderr}");
        assert_eq!(stderr, "", "{name}");
    }
}

/// Returns a pipe whose reading end has been closed, so that writing to it raises `SIGPIPE`
/// or, if that is ignored, fails with a broken pipe.
fn closed_pipe() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    Stdio::from(writer)
}

/// Files for testing writing to standard output when it is a closed pipe. `missing` doesn't
/// exist, so that processing it would be reported.
struct BrokenPipeFixture {
    dir: tempfile::TempDir,
}

impl BrokenPipeFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("plain"), b"plain\n").unwrap();
        write_xz(&dir.path().join("a.xz"), b"a\n");
        write_xz(&dir.path().join("b.xz"), b"b\n");
        write_compressed("lzma", &[], &dir.path().join("a.lzma"), b"a\n");
        Self { dir }
    }

    /// Runs the cargo binary `name` with `args` in the directory of the files and with
    /// standard output being a closed pipe, after setting the action of `SIGPIPE` to
    /// `action`.
    ///
    /// Returns the exit status and standard error.
    fn run(&self, name: &str, args: &[&str], action: libc::sighandler_t) -> (ExitStatus, String) {
        let args: Vec<&Path> = args.iter().map(Path::new).collect();
        let mut command = ChildGuard::command(name, &args, &[], libc::SIGPIPE, action);
        command.current_dir(self.dir.path()).stdout(closed_pipe());
        ChildGuard::spawn(&mut command).wait()
    }
}

/// Like upstream, writing to a closed pipe terminates the tools by `SIGPIPE` without an error
/// message and before further files are processed: xz and the tools based on it catch it and
/// then raise it again, while xzdec, lzmainfo and `xz --list` don't handle it. Like upstream
/// with stdio, xzdec writes output that fits into the buffer of stdout only when exiting,
/// after the files have been processed.
#[test]
fn closed_stdout_terminates_with_sigpipe() {
    let fixture = BrokenPipeFixture::new();

    for (name, args) in [
        ("xz", &["-dc", "a.xz", "missing"][..]),
        ("xz", &["-c", "plain", "missing"]),
        ("xz", &["-dcf", "plain", "missing"]),
        ("xz", &["-l", "a.xz", "b.xz"]),
        ("unxz", &["-c", "a.xz", "missing"]),
        ("xzcat", &["a.xz", "missing"]),
        ("lzma", &["-c", "plain", "missing"]),
        ("unlzma", &["-c", "a.lzma", "missing"]),
        ("lzcat", &["a.lzma", "missing"]),
        ("xzdec", &["a.xz", "b.xz"]),
        ("lzmainfo", &["a.lzma", "a.lzma"]),
    ] {
        let (status, stderr) = fixture.run(name, args, libc::SIG_DFL);
        let what = format!("{name} {args:?}");
        assert_eq!(status.signal(), Some(libc::SIGPIPE), "{what}: {status:?}");
        assert_eq!(stderr, "", "{what}");
    }
}

/// Like upstream, where `exit()` writes the output of xzdec still buffered after the error
/// has been reported, xzdec is terminated by `SIGPIPE` after reporting a missing file.
#[test]
fn closed_stdout_terminates_xzdec_after_error() {
    let fixture = BrokenPipeFixture::new();

    for name in ["xzdec", "lzmadec"] {
        let input = if name == "xzdec" { "a.xz" } else { "a.lzma" };
        let (status, stderr) = fixture.run(name, &[input, "missing"], libc::SIG_DFL);
        assert_eq!(status.signal(), Some(libc::SIGPIPE), "{name}: {status:?}");
        assert_eq!(
            stderr,
            format!("{name}: missing: No such file or directory\n"),
            "{name}"
        );
    }
}

/// Like upstream, if the parent has left `SIGPIPE` ignored, xz and the tools based on it
/// don't report writing to a closed pipe and process the further files, without the broken
/// pipe affecting the exit status. `xz --list`, lzmainfo and xzdec, whose output fits into
/// the buffer of stdout, process the further files and, like `tuklib_exit()`, report it once
/// at the end and only if no other error has been reported.
#[test]
fn closed_stdout_with_sigpipe_ignored() {
    let fixture = BrokenPipeFixture::new();

    for (name, args, code, expected_stderr) in [
        (
            "xz",
            &["-dc", "a.xz", "missing", "b.xz"][..],
            1,
            "xz: missing: No such file or directory\n",
        ),
        ("xz", &["-c", "plain"], 0, ""),
        ("xzcat", &["a.xz", "b.xz"], 0, ""),
        (
            "xz",
            &["-l", "a.xz", "b.xz"],
            1,
            "xz: Writing to standard output failed: Broken pipe\n",
        ),
        (
            "xz",
            &["-l", "a.xz", "missing", "b.xz"],
            1,
            "xz: missing: No such file or directory\n",
        ),
        (
            "xz",
            &["--robot", "-l", "a.xz", "b.xz"],
            1,
            "xz: Writing to standard output failed: Broken pipe\n",
        ),
        (
            "xzdec",
            &["a.xz", "b.xz"],
            1,
            "xzdec: Writing to standard output failed: Broken pipe\n",
        ),
        (
            "xzdec",
            &["a.xz", "missing"],
            1,
            "xzdec: missing: No such file or directory\n",
        ),
        (
            "lzmainfo",
            &["a.lzma", "a.lzma"],
            1,
            "lzmainfo: Writing to standard output failed: Broken pipe\n",
        ),
        (
            "lzmainfo",
            &["missing", "a.lzma"],
            1,
            "lzmainfo: missing: No such file or directory\n",
        ),
    ] {
        let (status, stderr) = fixture.run(name, args, libc::SIG_IGN);
        let what = format!("{name} {args:?}");
        assert_eq!(status.code(), Some(code), "{what}: {status:?}: {stderr}");
        assert_eq!(stderr, expected_stderr, "{what}");
    }
}

/// Like `xz -dc file.xz | head -c 1`: once the reader has closed the pipe, xz is terminated
/// by `SIGPIPE` without an error message and doesn't process the next file.
#[test]
fn reader_closing_stdout_early_terminates_xz() {
    let dir = tempfile::tempdir().unwrap();
    let compressed = dir.path().join("zeros.xz");
    // The decompressed data doesn't fit into the pipe, so xz writes after the reader is gone.
    write_xz(&compressed, &vec![0; 4 * MB]);
    let missing = dir.path().join("missing");

    let mut command = ChildGuard::command(
        "xz",
        &[Path::new("-dc"), &compressed, &missing],
        &[],
        libc::SIGPIPE,
        libc::SIG_DFL,
    );
    command.stdout(Stdio::piped());
    let mut child = ChildGuard::spawn(&mut command);
    let mut stdout = child.0.stdout.take().unwrap();
    let mut byte = [0; 1];
    stdout.read_exact(&mut byte).unwrap();
    drop(stdout);

    let (status, stderr) = child.wait();
    assert_eq!(status.signal(), Some(libc::SIGPIPE), "{status:?}");
    assert_eq!(stderr, "");
}

/// Like the upstream scripts, xzgrep, xzdiff and xzcmp exit with 128 plus the signal number
/// if grep, diff or cmp is terminated by a signal, such as `SIGPIPE` when standard output is a
/// closed pipe.
#[test]
fn closed_stdout_of_wrapper_children() {
    let fixture = BrokenPipeFixture::new();

    for (name, args) in [
        ("xzgrep", &["a", "a.xz", "b.xz"][..]),
        ("xzdiff", &["a.xz", "b.xz"]),
        ("xzcmp", &["a.xz", "b.xz"]),
    ] {
        let (status, stderr) = fixture.run(name, args, libc::SIG_DFL);
        let what = format!("{name} {args:?}");
        assert_eq!(
            status.code(),
            Some(128 + libc::SIGPIPE),
            "{what}: {status:?}: {stderr}"
        );
        assert_eq!(stderr, "", "{what}");
    }
}

/// Like upstream, whose `sed` prefixes the output of a `grep` that doesn't support `--label`,
/// xzgrep exits with 128 plus `SIGPIPE` when writing that output to a closed pipe, or with
/// status 2 if the parent has left `SIGPIPE` ignored.
#[test]
fn closed_stdout_of_xzgrep_prefixed_output() {
    let fixture = BrokenPipeFixture::new();
    let grep = fixture.dir.path().join("grep-without-label");
    write_script(
        &grep,
        "case \"$*\" in *--label*) exit 2;; esac\nexec grep \"$@\"\n",
    );

    for (action, code) in [(libc::SIG_DFL, 128 + libc::SIGPIPE), (libc::SIG_IGN, 2)] {
        let args = [Path::new("a"), Path::new("a.xz"), Path::new("b.xz")];
        let mut command =
            ChildGuard::command("xzgrep", &args, &[("GREP", &grep)], libc::SIGPIPE, action);
        command
            .current_dir(fixture.dir.path())
            .stdout(closed_pipe());
        let (status, stderr) = ChildGuard::spawn(&mut command).wait();
        assert_eq!(status.code(), Some(code), "{status:?}: {stderr}");
    }
}

/// Like upstream, whose `printf` is terminated by `SIGPIPE`, `xzgrep -l` and `-L` exit with
/// 128 plus `SIGPIPE` when writing a file name to a closed pipe, without searching the
/// further files, and `--help` and `--version` are terminated by `SIGPIPE` like the shell
/// running the upstream script.
#[test]
fn closed_stdout_of_xzgrep_file_names() {
    let fixture = BrokenPipeFixture::new();

    for args in [
        &["-l", "a", "a.xz", "missing", "b.xz"][..],
        &["-L", "b", "a.xz", "missing", "b.xz"],
    ] {
        let (status, stderr) = fixture.run("xzgrep", args, libc::SIG_DFL);
        let what = format!("{args:?}");
        assert_eq!(
            status.code(),
            Some(128 + libc::SIGPIPE),
            "{what}: {status:?}: {stderr}"
        );
        assert_eq!(stderr, "", "{what}");
    }

    for option in ["--help", "--version"] {
        let (status, stderr) = fixture.run("xzgrep", &[option], libc::SIG_DFL);
        assert_eq!(status.signal(), Some(libc::SIGPIPE), "{option}: {status:?}");
        assert_eq!(stderr, "", "{option}");
    }
}

/// Like the shell running the upstream scripts, the wrappers are terminated by `SIGPIPE` when
/// writing the help or the version to a closed pipe, or, like `printf ... || exit 2`, report
/// the error and exit with status 2 if the parent has left `SIGPIPE` ignored.
#[test]
fn closed_stdout_of_wrapper_help() {
    let fixture = BrokenPipeFixture::new();

    for name in ["xzgrep", "xzdiff", "xzcmp", "xzless", "xzmore"] {
        for option in ["--help", "--version"] {
            let what = format!("{name} {option}");
            let (status, stderr) = fixture.run(name, &[option], libc::SIG_DFL);
            assert_eq!(
                status.signal(),
                Some(libc::SIGPIPE),
                "{what}: {status:?}: {stderr}"
            );
            assert_eq!(stderr, "", "{what}");

            let (status, stderr) = fixture.run(name, &[option], libc::SIG_IGN);
            assert_eq!(status.code(), Some(2), "{what}: {status:?}: {stderr}");
            assert_eq!(
                stderr,
                format!("{name}: printf: write error: Broken pipe\n"),
                "{what}"
            );
        }
    }
}

/// Like upstream, whose trap of `SIGPIPE` turns that signal into an exit, xzmore started
/// without files on a terminal exits with status 1 after printing its usage, also when
/// standard output is a closed pipe and whatever the action of `SIGPIPE`. Like the shell,
/// whose `printf` fails since the signal is trapped or ignored, the error is reported.
#[test]
fn closed_stdout_of_xzmore_usage_on_terminal() {
    let mut controller: libc::c_int = -1;
    let mut terminal: libc::c_int = -1;
    // SAFETY: The pointers to the descriptors are valid, and the name, termios and window size
    // pointers may be null.
    let ret = unsafe {
        libc::openpty(
            &mut controller,
            &mut terminal,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(ret, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: openpty() succeeded, so both descriptors are open and owned by nobody else.
    let (_controller, terminal) =
        unsafe { (File::from_raw_fd(controller), File::from_raw_fd(terminal)) };

    for action in [libc::SIG_DFL, libc::SIG_IGN] {
        let mut command = ChildGuard::command("xzmore", &[], &[], libc::SIGPIPE, action);
        command
            .stdin(terminal.try_clone().unwrap())
            .stdout(closed_pipe());
        let (status, stderr) = ChildGuard::spawn(&mut command).wait();
        assert_eq!(status.code(), Some(1), "{action}: {status:?}: {stderr}");
        assert_eq!(
            stderr, "xzmore: printf: write error: Broken pipe\n",
            "{action}"
        );
    }
}

/// Like upstream, whose `printf` fails since `SIGPIPE` is trapped or ignored, xzmore reports
/// writing the header of a file to a closed pipe. The trapped `SIGPIPE` then makes it exit
/// with status 1 without showing the file, while it shows all the files if the parent has
/// left `SIGPIPE` ignored.
#[test]
fn closed_stdout_of_xzmore_header() {
    let fixture = BrokenPipeFixture::new();
    let pager = Path::new("cat >/dev/null");

    for (action, code, errors) in [(libc::SIG_DFL, 1, 1), (libc::SIG_IGN, 0, 2)] {
        let args = [Path::new("a.xz"), Path::new("b.xz")];
        let mut command =
            ChildGuard::command("xzmore", &args, &[("PAGER", pager)], libc::SIGPIPE, action);
        command
            .current_dir(fixture.dir.path())
            .stdout(closed_pipe());
        let (status, stderr) = ChildGuard::spawn(&mut command).wait();
        assert_eq!(status.code(), Some(code), "{action}: {status:?}: {stderr}");
        assert_eq!(
            stderr,
            "xzmore: printf: write error: Broken pipe\n".repeat(errors),
            "{action}"
        );
    }
}

/// Like the upstream scripts, the programs that xzgrep, xzdiff, xzcmp, xzless and xzmore run
/// keep `SIGPIPE` ignored if the parent has left it ignored, and otherwise get its default
/// action. Like upstream, which executes `less` in its place, xzless is terminated by the
/// signal that terminated `less`, while xzmore exits successfully whatever the exit status of
/// the pager, also if a signal terminated it, like upstream.
#[test]
fn wrapper_children_inherit_sigpipe_action() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("script");
    // A shell started with SIGPIPE ignored can't restore its action, so the script survives
    // raising it only in that case. The tools run it as `sh [ARG]... -- script ...`, with the
    // script as the pattern of xzgrep.
    std::fs::write(&script, b"kill -s PIPE $$\nexit 3\n").unwrap();
    std::fs::write(dir.path().join("plain"), b"plain\n").unwrap();
    // xzless always runs `less`, so a fake one runs the script. `less -V`, which xzless runs
    // first, gets the same action of SIGPIPE: only if it survives is the version known, and
    // so the input preprocessor that it selects.
    let fake_less = dir.path().join("bin");
    std::fs::create_dir(&fake_less).unwrap();
    write_fake_less(
        &fake_less,
        "kill -s PIPE $$\n\
         if [ \"$1\" = -V ]; then echo 'less 668 (fake)'; exit; fi\n\
         case $LESSOPEN in '||-'*) exit 3;; esac\n\
         exit 4\n",
    );
    let fake_less_path = PathBuf::from(path_with_first(&fake_less));

    for (name, program_var, program, args) in [
        ("xzgrep", "GREP", Path::new("sh"), &["script", "plain"][..]),
        ("xzdiff", "DIFF", Path::new("sh"), &["script", "plain"]),
        ("xzcmp", "CMP", Path::new("sh"), &["script", "plain"]),
        ("xzless", "PATH", &fake_less_path, &["a.xz"]),
        ("xzmore", "PAGER", Path::new("sh"), &["script"]),
    ] {
        let args: Vec<&Path> = args.iter().map(Path::new).collect();
        for action in [libc::SIG_DFL, libc::SIG_IGN] {
            let mut command = ChildGuard::command(
                name,
                &args,
                &[(program_var, program)],
                libc::SIGPIPE,
                action,
            );
            command.current_dir(dir.path());
            let (status, stderr) = ChildGuard::spawn(&mut command).wait();
            let what = format!("{name}, ignored {}", action == libc::SIG_IGN);
            if action == libc::SIG_IGN {
                let code = if name == "xzmore" { 0 } else { 3 };
                assert_eq!(status.code(), Some(code), "{what}: {status:?}: {stderr}");
            } else if name == "xzless" {
                assert_eq!(status.signal(), Some(libc::SIGPIPE), "{what}: {status:?}");
            } else if name == "xzmore" {
                assert_eq!(status.code(), Some(0), "{what}: {status:?}: {stderr}");
            } else {
                assert_eq!(
                    status.code(),
                    Some(128 + libc::SIGPIPE),
                    "{what}: {status:?}: {stderr}"
                );
            }
            assert_eq!(stderr, "", "{what}");
        }
    }
}
