//! Shared implementation of the XZ Utils command line tools: argument parsing, file
//! processing, diagnostics and signal handling.
//!
//! On Unix, linking this library installs a constructor that runs before `main()` and opens
//! `/dev/null` in place of any closed standard stream, exiting with status 1 if that fails.
//! See [`exit_success`].
//!
//! The man pages are the XZ Utils 5.8.5 ones in `man/man1` at the repository root. Some
//! man(1) implementations, such as macOS's, don't resolve a relative `-M` path, so pass an
//! absolute one, e.g. `man -M "$PWD/man" xz` from the repository root.

mod args;
mod config;
mod error;
mod filters;
mod format;
mod io;
mod lzmainfo;
mod operations;
mod process;
mod signals;
mod terminal;
mod utils;
mod xz_args;
mod xz_main;
mod xzdec_args;

#[cfg(test)]
mod tests;

pub use args::{
    parse_block_list, parse_block_size, parse_flush_timeout, BlockListEntry, Limits, MemlimitOption,
};
pub use config::{CliConfig, OperationMode, DEFAULT_BUFFER_SIZE, LZMA_EXTENSION, XZ_EXTENSION};
pub use error::{
    format_diagnostic_for_stderr, format_option_error, print_usage_error, Diagnostic,
    DiagnosticCause, Error, ExitStatus, IoErrorNoCode, ProgressMessage, Report, Result, Severity,
    Warning,
};
pub use filters::{filters_help, FilterChains};
pub use io::{
    generate_output_filename, open_input_file, open_output, print_script_write_error,
    script_write_failed, script_write_stdout, validate_suffix, write_stdout, BufferedStdout,
};
pub use lzmainfo::lzmainfo_main;
pub use operations::{check_compression_settings, compress_file, decompress_file};
pub use process::{process_file, run_cli, run_cli_with_listed_files, run_cli_with_stdout};
pub use signals::{
    caught_signal, exit_if_signaled, inherit_ignored_sigpipe, install_signal_handlers,
    restore_default_sigpipe, script_write_error_status, shell_exit_status, terminate_on_sigpipe,
    trap_signals, write_as_subshell, AbortOnSignal,
};
pub use terminal::check_compressed_output;
pub use utils::argfiles;
pub use utils::nonprint::init_locale;
pub use utils::progname::{progname, script_name, script_path};
pub use utils::script_command::{script_exec_failed, script_spawn_failed, ScriptCommand};
pub use utils::std_streams::exit_success;
pub use utils::xz_program::{xz_command, xz_program};
pub use xz_args::Invocation;
pub use xz_main::xz_main;
pub use xzdec_args::{parse_xzdec_args, XzdecArgs, XzdecCommand};
