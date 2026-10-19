//! Program of `xz` and of the programs that are `xz` under another name, like `unxz`.

use std::io::{self, Write};
use std::path::Path;
use std::process;

use crate::config::{CliConfig, OperationMode};
use crate::error::{
    format_diagnostic_for_stderr, format_option_error, print_usage_error, Diagnostic,
    DiagnosticCause, Error, IoErrorNoCode,
};
use crate::io::write_stdout;
use crate::operations::check_compression_settings;
use crate::process::{run_cli_printing, ListedFiles};
use crate::signals::{
    create_abort_pipe, exit_if_signaled, install_progress_signal_handlers, install_signal_handlers,
    install_stop_handler, restore_default_sigpipe,
};
use crate::terminal::check_compressed_output;
use crate::utils::argfiles::{NameList, Names};
use crate::utils::getopt;
use crate::utils::nonprint::init_locale;
use crate::utils::progname::progname;
use crate::xz_args::{parse_args, Exit, Invocation, XzArgs};

/// Runs `xz` with the command line arguments and the environment of this process, like
/// upstream `xz` invoked with the same name, and exits with the status of upstream if it
/// isn't zero.
///
/// Like upstream, the program that `xz` runs as is selected by the name it is invoked with
/// (see [`Invocation::from_name`]), which prefixes its messages (see [`crate::progname`]),
/// so that a link named `unxz` decompresses. `invocation` is the program of this binary,
/// whose name is used if the arguments of this process lack the program name.
pub fn xz_main(invocation: Invocation) {
    // Like upstream, the locale is selected first, which decides what is masked in messages.
    init_locale();
    let name = progname(invocation.program_name());
    let program = name.as_str();

    // Like upstream, the pipe that the signal handlers write to is created, and the signals
    // that request the progress are handled, before the command line is parsed.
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

    // Like upstream, the compression settings are checked against the memory usage limit
    // before anything else is done.
    if let Err(err) = check_compression_settings(&config, program) {
        exit_with_error(&config, &Diagnostic::new(err, program, None));
    }

    if config.robot && config.mode != OperationMode::List {
        let err = DiagnosticCause::from(Error::RobotModeUnsupported);
        exit_with_error(&config, &Diagnostic::new(err, program, None));
    }

    // Like upstream, this is checked before reading any name from the list, which may be
    // typed on the terminal.
    if let Err(err) = check_compressed_output(&config, &files, file_list.is_some()) {
        print_usage_error(config.quiet, &Diagnostic::new(err, program, None));
        process::exit(1);
    }

    let listed = file_list.map(|list| match read_name_list(program, list) {
        Ok(listed) => listed,
        Err(diagnostic) => exit_with_error(&config, &diagnostic),
    });

    // Like upstream, signals that abort the operation and `SIGTSTP` are not handled in --list
    // mode, which creates no files, so a closed pipe on stdout terminates xz.
    if config.mode == OperationMode::List {
        restore_default_sigpipe();
    } else if install_signal_handlers()
        .and_then(|()| install_stop_handler())
        .is_err()
    {
        exit_without_signal_handlers(program, config.quiet);
    }

    // Like upstream, the diagnostics are printed while the files are processed.
    let report = run_cli_printing(&files, listed, &config, program);
    // If a signal aborted the operation, terminate with it now that the output file has been
    // removed and the diagnostics have been printed.
    exit_if_signaled();
    let code = report.status.code();
    if code != 0 {
        process::exit(code);
    }
}

/// Ends `program` the way upstream `xz` does when parsing its command line ends before any
/// file is processed (see [`Exit`]).
///
/// A text is printed to stdout, and like upstream, which hasn't established its signal
/// handlers yet, a closed pipe on stdout terminates `program`. Errors are reported unless
/// the quiet level suppresses them, except for those of `getopt_long()`.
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
                // Like `getopt_long()`, the names in the message are printed as given, even if
                // they aren't valid UTF-8, after the name it uses for the program. A failure to
                // report the error can't be reported.
                let message = [
                    &getopt::program_name(program),
                    b": ".as_slice(),
                    &error.message(),
                    b"\n",
                ]
                .concat();
                let _ = io::stderr().write_all(&message);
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

/// Reports that the signal handlers of `program` cannot be established, unless the quiet
/// level `quiet` suppresses errors, and exits with status 1, like upstream
/// `message_signal_handler()`.
fn exit_without_signal_handlers(program: &str, quiet: u8) -> ! {
    if quiet < 2 {
        eprintln!("{program}: Cannot establish signal handlers");
    }
    process::exit(1);
}

/// Prints `diagnostic` like upstream `xz` reports a fatal error and exits with status 1.
fn exit_with_error(config: &CliConfig, diagnostic: &Diagnostic) -> ! {
    if let Some(msg) = format_diagnostic_for_stderr(config.quiet, diagnostic) {
        eprintln!("{msg}");
    }
    process::exit(1);
}

/// Reads the names in the list of input file names `name_list` given to `program` with
/// `--files` or `--files0`.
fn read_name_list(program: &str, name_list: NameList) -> Result<ListedFiles, Diagnostic> {
    let path = name_list.path().map(Path::to_path_buf);
    match name_list.read() {
        Ok(Names { names, error }) => Ok(ListedFiles { names, path, error }),
        Err(source) => Err(Diagnostic::new(
            DiagnosticCause::Error(Error::ReadFileList {
                source: IoErrorNoCode::new(source),
            }),
            program,
            path.as_deref(),
        )),
    }
}
