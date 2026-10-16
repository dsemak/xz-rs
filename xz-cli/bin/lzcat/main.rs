//! LZMA decompression and concatenation utility
//!
//! This utility decompresses `.lzma` files and outputs the result to stdout,
//! similar to `zcat` for gzip files. It can handle multiple files and
//! concatenate their decompressed content.

use std::process;

mod opts;

use opts::LzCatOpts;

use xz_cli::{
    exit_if_signaled, format_diagnostic_for_stderr, format_option_error, install_signal_handlers,
    run_cli,
};

const PROGRAM_NAME: &str = "lzcat";

fn main() {
    let opts = LzCatOpts::parse();
    let config = match opts.config() {
        Ok(config) => config,
        Err(err) => {
            if opts.quiet < 2 {
                eprintln!("{}", format_option_error(PROGRAM_NAME, &*err));
            }
            process::exit(1);
        }
    };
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
