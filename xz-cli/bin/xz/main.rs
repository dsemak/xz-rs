//! Modern XZ compression utility
//!
//! A modern Rust implementation of the xz compression utility, compatible with
//! the original xz but with improved performance and user experience.

use std::path::Path;
use std::process;

mod opts;

use opts::XzOpts;

use xz_cli::argfiles::NameList;
use xz_cli::{
    check_compressed_output, check_compression_settings, exit_if_signaled,
    format_diagnostic_for_stderr, format_option_error, install_signal_handlers, print_usage_error,
    restore_default_sigpipe, run_cli_with_listed_files, write_stdout, ListedFiles, OperationMode,
};
use xz_cli::{CliConfig, Diagnostic, DiagnosticCause, Error, IoErrorNoCode};

const PROGRAM_NAME: &str = "xz";

fn main() {
    let opts = XzOpts::parse();

    if let Some(help) = opts.filters_help() {
        show_filters_help(&opts, help);
    }

    let settings = opts.config();

    // Like upstream, this is reported once the options have been parsed, before the
    // configuration is checked any further.
    let options_parsed = match &settings {
        Ok(_) => true,
        Err(err) => matches!(
            err.downcast_ref::<Error>(),
            Some(Error::RawFormatRequiresSuffix)
        ),
    };
    if options_parsed && opts.block_list_ignored() && opts.quiet == 0 {
        eprintln!("{PROGRAM_NAME}: --block-list is ignored unless compressing to the .xz format");
    }

    let (config, name_list) = match settings {
        Ok(settings) => settings,
        Err(err) => {
            // Match upstream `xz`: `-qq` suppresses runtime error messages but does
            // not suppress clap's own argument parsing errors.
            if opts.quiet < 2 {
                eprintln!("{}", format_option_error(PROGRAM_NAME, &*err));
            }

            process::exit(1);
        }
    };

    // Like upstream, the compression settings are checked against the memory usage limit
    // before anything else is done.
    if let Err(err) = check_compression_settings(&config, PROGRAM_NAME) {
        exit_with_error(&config, &Diagnostic::new(err, PROGRAM_NAME, None));
    }

    // Like upstream, this is checked before reading any name from the list, which may be
    // typed on the terminal.
    if let Err(err) = check_compressed_output(&config, &opts.files, name_list.is_some()) {
        print_usage_error(config.quiet, &Diagnostic::new(err, PROGRAM_NAME, None));
        process::exit(1);
    }

    let listed = name_list.map(|name_list| match read_name_list(name_list) {
        Ok(listed) => listed,
        Err(diagnostic) => exit_with_error(&config, &diagnostic),
    });

    // Like upstream, signals are not handled in --list mode, which creates no files, so a
    // closed pipe on stdout terminates xz.
    if config.mode == OperationMode::List {
        restore_default_sigpipe();
    } else if install_signal_handlers().is_err() {
        if config.quiet < 2 {
            eprintln!("{PROGRAM_NAME}: Cannot establish signal handlers");
        }
        process::exit(1);
    }

    let report = run_cli_with_listed_files(&opts.files, listed.as_ref(), &config, PROGRAM_NAME);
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

/// Prints the text of `--filters-help` to stdout and exits successfully, or reports the error
/// of the options given before it, or of writing the text, and exits with status 1.
///
/// Like upstream, which hasn't established its signal handlers yet, a closed pipe on stdout
/// terminates xz.
fn show_filters_help(opts: &XzOpts, help: Result<String, Box<dyn std::error::Error>>) -> ! {
    let result = help.and_then(|text| {
        restore_default_sigpipe();
        write_stdout(text.as_bytes()).map_err(|source| {
            Error::WriteOutput {
                source: IoErrorNoCode::new(source),
            }
            .into()
        })
    });
    match result {
        Ok(()) => process::exit(0),
        Err(err) => {
            if opts.quiet < 2 {
                eprintln!("{}", format_option_error(PROGRAM_NAME, &*err));
            }
            process::exit(1);
        }
    }
}

/// Prints `diagnostic` like upstream `xz` reports a fatal error and exits with status 1.
fn exit_with_error(config: &CliConfig, diagnostic: &Diagnostic) -> ! {
    if let Some(msg) = format_diagnostic_for_stderr(config.quiet, diagnostic) {
        eprintln!("{msg}");
    }
    process::exit(1);
}

/// Reads the names in the list of input file names given with `--files` or `--files0`.
fn read_name_list(name_list: NameList) -> std::result::Result<ListedFiles, Diagnostic> {
    let path = name_list.path().map(Path::to_path_buf);
    match name_list.read() {
        Ok(names) => Ok(ListedFiles {
            names,
            from_stdin: path.is_none(),
        }),
        Err(source) => Err(Diagnostic::new(
            DiagnosticCause::Error(Error::ReadFileList {
                source: IoErrorNoCode::new(source),
            }),
            PROGRAM_NAME,
            path.as_deref(),
        )),
    }
}
