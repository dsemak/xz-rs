//! LZMA compression and decompression utility
//!
//! This utility provides LZMA compression and decompression functionality,
//! serving as a legacy compatibility layer for the older LZMA format.
//! It supports both compression and decompression operations.

use std::process;

mod opts;

use opts::LzmaOpts;

use xz_cli::{
    check_compressed_output, check_compression_settings, exit_if_signaled,
    format_diagnostic_for_stderr, format_option_error, install_signal_handlers, print_usage_error,
    run_cli, Diagnostic,
};

const PROGRAM_NAME: &str = "lzma";

fn main() {
    let opts = LzmaOpts::parse();
    let config = match opts.config() {
        Ok(config) => config,
        Err(err) => {
            if opts.quiet < 2 {
                eprintln!("{}", format_option_error(PROGRAM_NAME, &*err));
            }
            process::exit(1);
        }
    };
    // Like upstream, the compression settings are checked against the memory usage limit
    // before anything else is done.
    if let Err(err) = check_compression_settings(&config, PROGRAM_NAME) {
        if let Some(msg) =
            format_diagnostic_for_stderr(config.quiet, &Diagnostic::new(err, PROGRAM_NAME, None))
        {
            eprintln!("{msg}");
        }
        process::exit(1);
    }
    if let Err(err) = check_compressed_output(&config, opts.files(), false) {
        print_usage_error(config.quiet, &Diagnostic::new(err, PROGRAM_NAME, None));
        process::exit(1);
    }
    if install_signal_handlers().is_err() {
        if config.quiet < 2 {
            eprintln!("{PROGRAM_NAME}: Cannot establish signal handlers");
        }
        process::exit(1);
    }

    let report = run_cli(opts.files(), &config, PROGRAM_NAME);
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
