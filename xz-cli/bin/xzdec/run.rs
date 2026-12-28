//! Main loop of the small decompressors `xzdec` and `lzmadec`.

use std::io;
use std::path::{Path, PathBuf};
use std::process;

use xz_cli::{
    exit_success, format_diagnostic_for_stderr, init_locale, progname, restore_default_sigpipe,
    run_cli_with_stdout, BufferedStdout, CliConfig, Diagnostic, DiagnosticCause, Error, ExitStatus,
    IoErrorNoCode, Warning,
};
use xz_pipeline::BackendError;

use crate::opts::{Tool, XzDecOpts};

/// Maps a diagnostic of the shared `xz` pipeline to what `xzdec` reports, or `None` to drop it.
///
/// `xzdec` has no warnings: unsupported integrity checks pass silently, while a directory or
/// an empty filename is an error rather than a skipped file. Several messages are also worded
/// differently from `xz`.
fn xzdec_diagnostic(diagnostic: Diagnostic) -> Option<Diagnostic> {
    let cause = match diagnostic.cause {
        DiagnosticCause::Error(Error::Decompression { message }) => Error::Decompression {
            message: xzdec_decompression_message(message),
        },
        DiagnosticCause::Warning(Warning::UnsupportedCheck) => return None,
        DiagnosticCause::Warning(Warning::Directory) => Error::XzdecReadInput {
            source: IoErrorNoCode::new(is_a_directory()),
        },
        DiagnosticCause::Error(Error::EmptyFilename) => Error::OpenInput {
            source: IoErrorNoCode::new(no_such_file()),
        },
        DiagnosticCause::Error(Error::ReadInput { source }) => Error::XzdecReadInput { source },
        DiagnosticCause::Error(Error::WriteCodedOutput { source }) => {
            Error::XzdecWriteOutput { source }
        }
        _ => return Some(diagnostic),
    };
    Some(Diagnostic {
        cause: DiagnosticCause::from(cause),
        ..diagnostic
    })
}

/// Rewords an `xz` decompression error message the way `xzdec` words it.
fn xzdec_decompression_message(message: String) -> String {
    if message == BackendError::DataError.xz_message() {
        "File is corrupt".into()
    } else if message == BackendError::OptionsError.xz_message() {
        "Unsupported compression options".into()
    } else {
        message
    }
}

/// Returns the error `xzdec` reports for reading a directory.
fn is_a_directory() -> io::Error {
    #[cfg(unix)]
    {
        io::Error::from_raw_os_error(libc::EISDIR)
    }
    // Raw OS error codes are not errno values here, so spell the text out.
    #[cfg(not(unix))]
    {
        io::Error::other("Is a directory")
    }
}

/// Returns the error `xzdec` reports for opening an empty filename.
fn no_such_file() -> io::Error {
    #[cfg(unix)]
    {
        io::Error::from_raw_os_error(libc::ENOENT)
    }
    // Raw OS error codes are not errno values here, so spell the text out.
    #[cfg(not(unix))]
    {
        io::Error::other("No such file or directory")
    }
}

/// Decompresses `files`, or stdin if empty, to `stdout` and reports diagnostics as `xzdec`.
///
/// Returns `true` if there was no error.
fn decompress(
    files: &[PathBuf],
    config: &CliConfig,
    program: &str,
    stdout: &mut BufferedStdout,
) -> bool {
    let report = run_cli_with_stdout(files, config, program, stdout);
    // An error can be indicated without a diagnostic, e.g. for a broken pipe on Windows.
    let mut status = if report.status == ExitStatus::Error {
        ExitStatus::Error
    } else {
        ExitStatus::Ok
    };
    for diagnostic in report.diagnostics.into_iter().filter_map(xzdec_diagnostic) {
        status.observe_cli_error(&diagnostic.cause);
        if let Some(msg) = format_diagnostic_for_stderr(config.quiet, &diagnostic) {
            eprintln!("{msg}");
        }
    }
    // xzdec never exits with 2: whatever the pipeline still counts as a warning is a failure.
    status == ExitStatus::Ok
}

/// Runs `tool` with the process arguments, exiting with status 1 on failure.
pub fn run(tool: &Tool) {
    // The locale decides which characters are masked in messages, so set it first.
    init_locale();
    let program = progname(tool.name);
    // xzdec does not handle signals, so a closed stdout pipe kills the process.
    restore_default_sigpipe();
    let opts = XzDecOpts::parse_for(tool, &program);
    let config = opts.config(tool.format);
    // Stop at the first failing file, as xzdec exits right after reporting an error.
    let files = opts.files();
    let mut stdout = BufferedStdout::for_xzdec();
    let succeeded = if files.is_empty() {
        decompress(&[], &config, &program, &mut stdout)
    } else {
        files.iter().all(|file| {
            stdout.set_input(Some(file.as_path()).filter(|&file| file != Path::new("-")));
            decompress(std::slice::from_ref(file), &config, &program, &mut stdout)
        })
    };
    // The buffered tail is flushed after the error messages, as C `exit()` does, and a flush
    // failure is reported only if decompression succeeded.
    let written = stdout.finish();
    if !succeeded {
        process::exit(1);
    }
    // Without `SIGPIPE`, a broken pipe on the final flush fails silently, as it does mid-stream.
    #[cfg(not(unix))]
    if written
        .as_ref()
        .is_err_and(|err| err.kind() == io::ErrorKind::BrokenPipe)
    {
        process::exit(1);
    }
    // Closing stdout and stderr can still fail.
    exit_success(&program, written.err(), opts.quiet < 2);
}
