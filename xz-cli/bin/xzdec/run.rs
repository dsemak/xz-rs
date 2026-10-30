//! The program of the small decompressors `xzdec` and `lzmadec`.

use std::io;
use std::path::PathBuf;
use std::process;

use xz_cli::{
    exit_success, format_diagnostic_for_stderr, init_locale, progname, restore_default_sigpipe,
    run_cli, CliConfig, Diagnostic, DiagnosticCause, Error, ExitStatus, IoErrorNoCode, Warning,
};
use xz_core::BackendError;

use crate::opts::{Tool, XzDecOpts};

/// Converts a diagnostic of the shared pipeline into the one upstream `xzdec` and `lzmadec`
/// report, if any.
///
/// Upstream `xzdec` has no warnings: it doesn't ask liblzma to tell about integrity checks
/// that it doesn't support, so Streams whose integrity check isn't verified aren't reported,
/// and it fails to read a directory and to open a file with an empty name instead of skipping
/// them. Read and write errors, corrupt data and unsupported options are worded differently
/// from upstream `xz`.
fn upstream_diagnostic(diagnostic: Diagnostic) -> Option<Diagnostic> {
    let cause = match diagnostic.cause {
        DiagnosticCause::Error(Error::Decompression { message }) => Error::Decompression {
            message: upstream_decompression_message(message),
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

/// Returns the message upstream `xzdec` reports instead of the message of a decompression
/// error that upstream `xz` reports.
fn upstream_decompression_message(message: String) -> String {
    if message == BackendError::DataError.xz_message() {
        "File is corrupt".into()
    } else if message == BackendError::OptionsError.xz_message() {
        "Unsupported compression options".into()
    } else {
        message
    }
}

/// Returns the error that reading a directory fails with, which upstream `xzdec` reports.
fn is_a_directory() -> io::Error {
    #[cfg(unix)]
    {
        io::Error::from_raw_os_error(libc::EISDIR)
    }
    // Elsewhere, raw OS error codes are not errno values, so the text is spelled out.
    #[cfg(not(unix))]
    {
        io::Error::other("Is a directory")
    }
}

/// Returns the error that opening a file with an empty name fails with, which upstream
/// `xzdec` reports.
fn no_such_file() -> io::Error {
    #[cfg(unix)]
    {
        io::Error::from_raw_os_error(libc::ENOENT)
    }
    // Elsewhere, raw OS error codes are not errno values, so the text is spelled out.
    #[cfg(not(unix))]
    {
        io::Error::other("No such file or directory")
    }
}

/// Decompresses the input files `files` to stdout, or stdin if `files` is empty, reporting
/// the diagnostics the way upstream `xzdec` named `program` does.
///
/// Returns `true` if the input files were decompressed without an error.
fn decompress(files: &[PathBuf], config: &CliConfig, program: &str) -> bool {
    let report = run_cli(files, config, program);
    // An error can be indicated without a diagnostic, e.g. for a broken pipe on Windows.
    let mut status = if report.status == ExitStatus::Error {
        ExitStatus::Error
    } else {
        ExitStatus::Ok
    };
    for diagnostic in report
        .diagnostics
        .into_iter()
        .filter_map(upstream_diagnostic)
    {
        status.observe_cli_error(&diagnostic.cause);
        if let Some(msg) = format_diagnostic_for_stderr(config.quiet, &diagnostic) {
            eprintln!("{msg}");
        }
    }
    // Like upstream, the exit status 2 is never used: anything left that the shared pipeline
    // treats as a warning is a failure.
    status == ExitStatus::Ok
}

/// Runs `tool` with the arguments of the process, exiting with the status 1 if it fails.
pub fn run(tool: &Tool) {
    // Like upstream, the locale is selected first, which decides what is masked in messages.
    init_locale();
    // Like upstream, the messages are prefixed with the name the program is invoked with.
    let program = progname(tool.name);
    // Like upstream, signals are not handled, so a closed pipe on stdout terminates the program.
    restore_default_sigpipe();
    let opts = XzDecOpts::parse_for(tool, &program);
    let config = opts.config(tool.format);
    // Like upstream, which exits as soon as it has reported an error, the files after the one
    // that failed are not decompressed.
    let files = opts.files();
    let succeeded = if files.is_empty() {
        decompress(&[], &config, &program)
    } else {
        files
            .iter()
            .all(|file| decompress(std::slice::from_ref(file), &config, &program))
    };
    if !succeeded {
        process::exit(1);
    }
    // Like upstream, closing stdout and stderr can still fail.
    exit_success(&program, None, opts.quiet < 2);
}
