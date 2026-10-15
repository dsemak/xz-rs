//! Modern XZ compression utility
//!
//! A modern Rust implementation of the xz compression utility, compatible with
//! the original xz but with improved performance and user experience.

use std::path::PathBuf;
use std::process;

mod opts;

use opts::XzOpts;

use xz_cli::{argfiles, Diagnostic, DiagnosticCause, Error, IoErrorNoCode, Result};
use xz_cli::{
    exit_if_signaled, format_diagnostic_for_stderr, install_signal_handlers, run_cli, OperationMode,
};

const PROGRAM_NAME: &str = "xz";

fn main() {
    let opts = XzOpts::parse();

    let config = match opts.config() {
        Ok(config) => config,
        Err(err) => {
            // Match upstream `xz`: `-qq` suppresses runtime error messages but does
            // not suppress clap's own argument parsing errors.
            if opts.quiet < 2 {
                eprintln!("{PROGRAM_NAME}: {err}");
            }

            process::exit(1);
        }
    };

    let files = match resolve_input_files(&opts) {
        Ok(files) => files,
        Err(err) => {
            let diagnostic = Diagnostic::new(err, PROGRAM_NAME, None);
            if let Some(msg) = format_diagnostic_for_stderr(config.quiet, &diagnostic) {
                eprintln!("{msg}");
            }
            process::exit(1);
        }
    };

    // Like upstream, signals are not handled in --list mode, which creates no files.
    if config.mode != OperationMode::List && install_signal_handlers().is_err() {
        if config.quiet < 2 {
            eprintln!("{PROGRAM_NAME}: Cannot establish signal handlers");
        }
        process::exit(1);
    }

    let report = run_cli(&files, &config, PROGRAM_NAME);
    for diagnostic in &report.diagnostics {
        if let Some(msg) = format_diagnostic_for_stderr(config.quiet, diagnostic) {
            eprintln!("{msg}");
        }
    }
    // If a signal aborted the operation, terminate with it now that the output file has been
    // removed and the diagnostics have been printed.
    exit_if_signaled();
    let code = report.status.code();
    if code != 0 {
        process::exit(code);
    }
}

fn resolve_input_files(opts: &XzOpts) -> Result<Vec<PathBuf>> {
    let mut files = opts.files.clone();

    if let Some(path) = opts.files_from_file.as_deref() {
        let extra =
            argfiles::read_files(Some(path), argfiles::Delimiter::Line).map_err(|source| {
                DiagnosticCause::Error(Error::OpenInput {
                    source: IoErrorNoCode::new(source),
                })
            })?;
        files.extend(extra);
    }

    if let Some(path) = opts.files0_from_file.as_deref() {
        let extra =
            argfiles::read_files(Some(path), argfiles::Delimiter::Nul).map_err(|source| {
                DiagnosticCause::Error(Error::OpenInput {
                    source: IoErrorNoCode::new(source),
                })
            })?;
        files.extend(extra);
    }

    Ok(files)
}
