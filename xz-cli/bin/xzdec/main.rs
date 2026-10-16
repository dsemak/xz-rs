//! Small XZ decompression utility
//!
//! A minimal decompression-only utility for XZ files that serves as a drop-in
//! replacement for xz --decompress --stdout in common scenarios.

use std::io;
use std::process;

mod opts;

use opts::XzDecOpts;

use xz_cli::{
    format_diagnostic_for_stderr, format_option_error, restore_default_sigpipe, run_cli,
    Diagnostic, DiagnosticCause, Error, ExitStatus, IoErrorNoCode, Warning,
};

const PROGRAM_NAME: &str = "xzdec";

/// Converts a diagnostic of the shared pipeline into the one upstream `xzdec` reports, if any.
///
/// Upstream `xzdec` has no warnings: it doesn't ask liblzma to tell about integrity checks
/// that it doesn't support, so Streams whose integrity check isn't verified aren't reported,
/// and it fails to read a directory instead of skipping it. Read and write errors are worded
/// differently from upstream `xz`.
fn upstream_diagnostic(diagnostic: Diagnostic) -> Option<Diagnostic> {
    let cause = match diagnostic.cause {
        DiagnosticCause::Warning(Warning::UnsupportedCheck) => return None,
        DiagnosticCause::Warning(Warning::Directory) => Error::XzdecReadInput {
            source: IoErrorNoCode::new(is_a_directory()),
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

fn main() {
    let opts = XzDecOpts::parse();
    let config = match opts.config() {
        Ok(config) => config,
        Err(err) => {
            if opts.quiet < 2 {
                eprintln!("{}", format_option_error(PROGRAM_NAME, &*err));
            }
            process::exit(1);
        }
    };
    // Like upstream, signals are not handled, so a closed pipe on stdout terminates xzdec.
    restore_default_sigpipe();
    let report = run_cli(opts.files(), &config, PROGRAM_NAME);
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
    if status == ExitStatus::Warning {
        status = ExitStatus::Error;
    }
    let code = status.code();
    if code != 0 {
        process::exit(code);
    }
}
