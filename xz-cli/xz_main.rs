//! The `xz` program and its aliases such as `unxz`.

use std::process;

use crate::config::{CliConfig, OperationMode};
use crate::error::{
    format_diagnostic_for_stderr, format_option_error, print_usage_error, Diagnostic,
    DiagnosticCause, Error, IoErrorNoCode,
};
use crate::io::write_stdout;
use crate::operations::check_compression_settings;
use crate::process::run_cli_printing;
use crate::signals::{
    create_abort_pipe, exit_if_signaled, install_progress_signal_handlers, install_signal_handlers,
    install_stop_handler, restore_default_sigpipe,
};
use crate::terminal::check_compressed_output;
use crate::utils::nonprint::init_locale;
use crate::utils::numeric::use_c_numeric_locale;
use crate::utils::progname::progname;
use crate::xz_args::{parse_args, Exit, Invocation, XzArgs};

/// Runs `xz` with this process's arguments and environment, exiting with a non-zero status
/// on failure.
///
/// Behavior follows the invoked name (see [`Invocation::from_name`]), so a link named `unxz`
/// decompresses. `invocation` supplies the name when `argv[0]` is missing.
pub fn xz_main(invocation: Invocation) {
    // The locale decides what gets masked in messages, so set it first.
    init_locale();
    let name = progname(invocation.program_name());
    let program = name.as_str();

    // Set up the self-pipe and progress signals before parsing, so a progress signal during
    // parsing doesn't kill the process.
    if let Err(source) = create_abort_pipe() {
        eprintln!(
            "{program}: Error creating a pipe: {}",
            IoErrorNoCode::new(source)
        );
        process::exit(1);
    }
    if install_progress_signal_handlers().is_err() {
        exit_without_signal_handlers(program, 0);
    }

    let invocation = Invocation::from_name(program);
    let args = std::env::args_os().skip(1).collect();
    let XzArgs {
        config,
        files,
        file_list,
    } = match parse_args(invocation, program, args, |name| std::env::var_os(name)) {
        Ok(args) => args,
        Err(exit) => exit_early(program, exit),
    };

    // `--robot` output must not depend on the locale.
    if config.robot {
        use_c_numeric_locale();
    }

    // Fail on settings that exceed the memory limit before touching any file.
    if let Err(err) = check_compression_settings(&config, program) {
        exit_with_error(&config, &Diagnostic::new(err, program, None));
    }

    if config.robot && config.mode != OperationMode::List {
        let err = DiagnosticCause::from(Error::RobotModeUnsupported);
        exit_with_error(&config, &Diagnostic::new(err, program, None));
    }

    // Check before reading the file list, which may be typed on the terminal.
    if let Err(err) = check_compressed_output(&config, &files, file_list.is_some()) {
        print_usage_error(config.quiet, &Diagnostic::new(err, program, None));
        process::exit(1);
    }

    // `--list` creates no files, so it needs no abort handling; a closed stdout pipe simply
    // terminates it.
    if config.mode == OperationMode::List {
        restore_default_sigpipe();
    } else if install_signal_handlers()
        .and_then(|()| install_stop_handler())
        .is_err()
    {
        exit_without_signal_handlers(program, config.quiet);
    }

    // Diagnostics are printed as files are processed, and list names are read lazily, so a
    // list read error is reported after the files before it.
    let report = run_cli_printing(&files, file_list, &config, program);
    // Cleanup and diagnostics are done; now die from the caught signal, if any.
    exit_if_signaled();
    let code = report.status.code();
    if code != 0 {
        process::exit(code);
    }
}

/// Exits when command line parsing finishes before any file is processed (see [`Exit`]).
///
/// Abort handlers aren't installed yet, so a closed stdout pipe terminates the process.
/// Errors are reported unless quiet suppresses them; `getopt_long()` errors always are.
fn exit_early(program: &str, exit: Exit) -> ! {
    let (error, quiet): (Box<dyn std::error::Error>, u8) = match exit {
        Exit::Print { text, quiet } => {
            restore_default_sigpipe();
            let Err(source) = write_stdout(text.as_bytes()) else {
                process::exit(0);
            };
            let error = Error::WriteOutput {
                source: IoErrorNoCode::new(source),
            };
            (Box::new(error), quiet)
        }
        Exit::Usage { error, quiet } => {
            if let Some(error) = error {
                error.report(program);
            }
            if quiet == 0 {
                eprintln!("{program}: Try '{program} --help' for more information.");
            }
            process::exit(1);
        }
        Exit::Invalid { error, quiet } => (error, quiet),
    };
    if quiet < 2 {
        eprintln!("{}", format_option_error(program, &*error));
    }
    process::exit(1);
}

/// Reports that signal handlers can't be installed (unless quiet) and exits with status 1.
fn exit_without_signal_handlers(program: &str, quiet: u8) -> ! {
    if quiet < 2 {
        eprintln!("{program}: Cannot establish signal handlers");
    }
    process::exit(1);
}

/// Prints a fatal `diagnostic` and exits with status 1.
fn exit_with_error(config: &CliConfig, diagnostic: &Diagnostic) -> ! {
    if let Some(msg) = format_diagnostic_for_stderr(config.quiet, diagnostic) {
        eprintln!("{msg}");
    }
    process::exit(1);
}
