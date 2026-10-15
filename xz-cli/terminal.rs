//! Refusing to write compressed data to a terminal or to read it from one, like upstream `xz`.

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use crate::config::{CliConfig, OperationMode};
use crate::error::{DiagnosticCause, Error, Result};

/// Checks, before any file is processed, that compressed data is not going to be written to
/// standard output if it is a terminal.
///
/// Like upstream `xz`, this applies when compressing with `--stdout`, or when `-` (standard
/// input) is the only input file named on the command line, which is implied if no input files
/// are named and none are read with `--files` or `--files0`. `--force` does not override this.
/// Upstream reports the error together with a hint to try `--help` and exits right away.
/// Nothing is checked unless [`CliConfig::refuse_terminal`] is set.
///
/// # Parameters
///
/// * `config` - CLI configuration
/// * `files` - Input files named on the command line
/// * `files_from_list` - Whether input files are also read from a file (`--files` or
///   `--files0`)
///
/// # Errors
///
/// Returns [`Error::CompressedOutputToTerminal`] if compressed data would be written to
/// standard output and it is a terminal.
pub fn check_compressed_output(
    config: &CliConfig,
    files: &[PathBuf],
    files_from_list: bool,
) -> Result<()> {
    if writes_compressed_output(config, files, files_from_list) && io::stdout().is_terminal() {
        return Err(DiagnosticCause::from(Error::CompressedOutputToTerminal));
    }
    Ok(())
}

/// Returns `true` if [`check_compressed_output`] has to refuse a terminal as standard output.
fn writes_compressed_output(config: &CliConfig, files: &[PathBuf], files_from_list: bool) -> bool {
    config.refuse_terminal
        && config.mode == OperationMode::Compress
        && (config.stdout
            || match files {
                [] => !files_from_list,
                [file] => file.as_path() == Path::new("-"),
                _ => false,
            })
}

/// Checks that standard input can be processed without reading compressed data from a
/// terminal or writing it to one.
///
/// Like upstream `xz`, standard output must not be a terminal when compressing, and otherwise
/// (also when testing or listing) standard input must not be a terminal. Nothing is checked
/// unless [`CliConfig::refuse_terminal`] is set.
///
/// # Errors
///
/// Returns [`Error::CompressedOutputToTerminal`] or [`Error::CompressedInputFromTerminal`] if
/// the stream that would carry compressed data is a terminal.
pub(crate) fn check_stdin_processing(config: &CliConfig) -> Result<()> {
    match terminal_error(
        config,
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
    ) {
        Some(error) => Err(DiagnosticCause::from(error)),
        None => Ok(()),
    }
}

/// Returns the error with which processing standard input is refused, given whether standard
/// input and standard output are terminals.
fn terminal_error(
    config: &CliConfig,
    stdin_is_terminal: bool,
    stdout_is_terminal: bool,
) -> Option<Error> {
    if !config.refuse_terminal {
        return None;
    }
    match config.mode {
        OperationMode::Compress => stdout_is_terminal.then_some(Error::CompressedOutputToTerminal),
        OperationMode::Decompress
        | OperationMode::Cat
        | OperationMode::Test
        | OperationMode::List => stdin_is_terminal.then_some(Error::CompressedInputFromTerminal),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{terminal_error, writes_compressed_output};
    use crate::config::{CliConfig, OperationMode};
    use crate::error::Error;

    const ALL_MODES: [OperationMode; 5] = [
        OperationMode::Cat,
        OperationMode::Compress,
        OperationMode::Decompress,
        OperationMode::List,
        OperationMode::Test,
    ];

    fn config(mode: OperationMode, stdout: bool) -> CliConfig {
        CliConfig {
            mode,
            stdout,
            ..CliConfig::default()
        }
    }

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    /// Like upstream, a terminal as standard output is refused before processing any file
    /// only when compressing with `--stdout` or when standard input is the only input.
    #[test]
    fn compressed_output_is_checked_like_upstream() {
        let compress = config(OperationMode::Compress, false);
        let compress_stdout = config(OperationMode::Compress, true);

        assert!(writes_compressed_output(&compress, &[], false));
        assert!(writes_compressed_output(&compress, &paths(&["-"]), false));
        assert!(writes_compressed_output(&compress, &paths(&["-"]), true));
        assert!(!writes_compressed_output(&compress, &[], true));
        assert!(!writes_compressed_output(&compress, &paths(&["a"]), false));
        assert!(!writes_compressed_output(
            &compress,
            &paths(&["a", "-"]),
            false
        ));
        assert!(!writes_compressed_output(
            &compress,
            &paths(&["-", "-"]),
            false
        ));

        assert!(writes_compressed_output(&compress_stdout, &[], true));
        assert!(writes_compressed_output(
            &compress_stdout,
            &paths(&["a"]),
            false
        ));
        assert!(writes_compressed_output(
            &compress_stdout,
            &paths(&["a", "-"]),
            true
        ));

        for mode in ALL_MODES {
            if mode == OperationMode::Compress {
                continue;
            }
            for stdout in [false, true] {
                let config = config(mode, stdout);
                assert!(!writes_compressed_output(&config, &[], false), "{mode:?}");
                assert!(!writes_compressed_output(&config, &paths(&["-"]), false));
            }
        }
    }

    /// Standard input is refused if standard output is a terminal when compressing, and if
    /// standard input is a terminal in all other modes.
    #[test]
    fn stdin_processing_refuses_terminal_like_upstream() {
        for mode in ALL_MODES {
            let config = config(mode, false);
            assert!(terminal_error(&config, false, false).is_none(), "{mode:?}");
            let (input, output) = (
                terminal_error(&config, true, false),
                terminal_error(&config, false, true),
            );
            if mode == OperationMode::Compress {
                assert!(input.is_none());
                assert!(matches!(output, Some(Error::CompressedOutputToTerminal)));
            } else {
                assert!(
                    matches!(input, Some(Error::CompressedInputFromTerminal)),
                    "{mode:?}"
                );
                assert!(output.is_none(), "{mode:?}");
            }
            assert!(terminal_error(&config, true, true).is_some(), "{mode:?}");
        }
    }

    /// Nothing is refused if the check is disabled, as for xzdec.
    #[test]
    fn terminal_is_not_refused_if_disabled() {
        for mode in ALL_MODES {
            let config = CliConfig {
                refuse_terminal: false,
                ..config(mode, true)
            };
            assert!(terminal_error(&config, true, true).is_none(), "{mode:?}");
            assert!(!writes_compressed_output(&config, &[], false), "{mode:?}");
        }
    }
}
