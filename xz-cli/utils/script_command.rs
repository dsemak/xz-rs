//! Commands that the wrapper scripts run and that the user may replace.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io;
use std::process::Command;

use crate::error::IoErrorNoCode;
use crate::io::print_message;

/// A command that the wrapper scripts run, which the user may replace with an environment
/// variable, like `${GREP:-grep}` in upstream `xzgrep` or `${DIFF:-diff}` in `xzdiff`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptCommand {
    /// The default command: a program and the arguments that precede the others.
    Default(&'static [&'static str]),
    /// The value of the environment variable, which is a shell command.
    Shell(OsString),
}

impl ScriptCommand {
    /// Returns the command that the environment variable whose value is `value` selects, or
    /// `default` (a program and its first arguments) if it is unset or empty, like
    /// `${VAR:-default}`.
    pub fn from_env(value: Option<OsString>, default: &'static [&'static str]) -> Self {
        match value {
            Some(value) if !value.is_empty() => Self::Shell(value),
            _ => Self::Default(default),
        }
    }

    /// Returns the command as upstream shows it in its usage text.
    pub fn text(&self) -> OsString {
        match self {
            Self::Default(words) => OsString::from(words.join(" ")),
            Self::Shell(command) => command.clone(),
        }
    }

    /// Returns a [`Command`] that runs this command with the arguments that are added to it.
    ///
    /// The default command is run directly. Like upstream, which runs the value of the
    /// environment variable with `eval`, the shell parses it on Unix, so that it may hold
    /// quoted arguments, variable assignments or several commands; the arguments follow it as
    /// `"$@"`. The shell's `$0` is `script_path`, the path of the wrapper, so that its
    /// messages are prefixed with it like those of the shell running the upstream script,
    /// e.g. `/usr/bin/xzgrep: nogrep: command not found`. On other platforms, the value is
    /// split into words at whitespace, the first of which is the program.
    pub fn command(&self, script_path: &OsStr) -> Command {
        match self {
            Self::Default(words) => {
                let mut command = Command::new(words.first().copied().unwrap_or_default());
                command.args(words.iter().skip(1));
                command
            }
            Self::Shell(value) => shell_command(value, script_path),
        }
    }
}

/// Returns a command that runs the shell command `value` followed by the arguments that are
/// added to the returned command, with `script_path` as `$0` of the shell.
#[cfg(unix)]
fn shell_command(value: &OsStr, script_path: &OsStr) -> Command {
    let mut script = value.to_os_string();
    script.push(" \"$@\"");
    let mut command = Command::new("sh");
    // The word after the script is `$0` of the shell, which names it in its messages.
    command.arg("-c").arg(script).arg(script_path);
    command
}

/// Returns a command that runs the program named by the first word of `value`, with the
/// other words and then the arguments that are added to the returned command as arguments.
#[cfg(windows)]
fn shell_command(value: &OsStr, _script_path: &OsStr) -> Command {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let units: Vec<u16> = value.encode_wide().collect();
    let mut words = units
        .split(|&unit| matches!(unit, 0x20 | 0x09 | 0x0a))
        .filter(|word| !word.is_empty())
        .map(OsString::from_wide);
    let mut command = Command::new(words.next().unwrap_or_default());
    command.args(words);
    command
}

/// Reports that `program`, a command of the upstream script at `script_path` (`$0`), could
/// not be started because of `err`, like the shell running the script does, without the line
/// number that bash puts after `$0`: `$0: lzop: command not found` if a program without a
/// `/` in its name was not found in `PATH`, and `$0: PROGRAM: ERROR` otherwise.
///
/// Returns the exit status that the shell uses for such a command: `127` if the program was
/// not found and `126` otherwise.
pub fn script_spawn_failed(script_path: &OsStr, program: &OsStr, err: io::Error) -> i32 {
    let not_found_text =
        (!program.as_encoded_bytes().contains(&b'/')).then_some("command not found");
    report_run_failure(script_path, "", program, err, not_found_text)
}

/// Reports that `program`, which the upstream script at `script_path` (`$0`) runs with the
/// shell's `exec` builtin, could not be run because of `err`, like `exec` does, without the
/// line number that the shell puts after `$0`: `$0: exec: PROGRAM: not found` if the program
/// was not found in `PATH`, as in both bash and dash, and `$0: exec: PROGRAM: ERROR`
/// otherwise, as in dash, where bash instead names the path of the program that it found in
/// `PATH`, which isn't known here.
///
/// Returns the exit status that the shell uses then: `127` if the program was not found and
/// `126` otherwise.
pub fn script_exec_failed(script_path: &OsStr, program: &OsStr, err: io::Error) -> i32 {
    report_run_failure(script_path, "exec: ", program, err, Some("not found"))
}

/// Prints `$0: CONTEXTPROGRAM: TEXT` for a `program` that could not be run because of `err`,
/// where `TEXT` is `not_found_text` if the program was not found and that is given, and the
/// text of `err` otherwise.
///
/// Returns `127` if the program was not found and `126` otherwise.
fn report_run_failure(
    script_path: &OsStr,
    context: &str,
    program: &OsStr,
    err: io::Error,
    not_found_text: Option<&str>,
) -> i32 {
    let not_found = err.kind() == io::ErrorKind::NotFound;
    let text = match not_found_text.filter(|_| not_found) {
        Some(text) => Cow::Borrowed(text),
        None => Cow::Owned(IoErrorNoCode::new(err).to_string()),
    };
    print_message(&format!(
        "{}: {context}{}: {text}",
        script_path.to_string_lossy(),
        program.to_string_lossy()
    ));
    if not_found {
        127
    } else {
        126
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An unset or empty variable selects the default command.
    #[test]
    fn from_env_uses_default_for_unset_or_empty_value() {
        const DEFAULT: &[&str] = &["grep", "-E"];

        for value in [None, Some(OsString::new())] {
            let command = ScriptCommand::from_env(value, DEFAULT);
            assert_eq!(command, ScriptCommand::Default(DEFAULT));
            assert_eq!(command.text(), "grep -E");
            let command = command.command(OsStr::new("xzgrep"));
            assert_eq!(command.get_program(), "grep");
            assert_eq!(command.get_args().collect::<Vec<_>>(), ["-E"]);
        }

        let command = ScriptCommand::from_env(Some(OsString::from(" ")), DEFAULT);
        assert_eq!(command, ScriptCommand::Shell(OsString::from(" ")));
        assert_eq!(command.text(), " ");
    }

    /// Like `eval` in upstream, the shell parses the value of the variable, and the arguments
    /// follow it as separate words.
    #[cfg(unix)]
    #[test]
    fn shell_command_is_parsed_by_the_shell() {
        let command =
            ScriptCommand::Shell(OsString::from("VAR='a b' && printf '%s|' \"$VAR\" 'c d'"));
        let output = command
            .command(OsStr::new("xzgrep"))
            .args(["e f", "$VAR"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"a b|c d|e f|$VAR|");
    }

    /// Like `$0` of the upstream script, the path of the wrapper is `$0` of the shell, which
    /// prefixes its messages.
    #[cfg(unix)]
    #[test]
    fn shell_command_has_script_path_as_dollar_zero() {
        let command = ScriptCommand::Shell(OsString::from("printf '%s|' \"$0\""));
        let output = command
            .command(OsStr::new("/usr/bin/xzgrep"))
            .arg("a")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"/usr/bin/xzgrep|a|");
    }

    /// Like the shell, a program that cannot be run gives `127` if it was not found and `126`
    /// otherwise, whether it was run as a command or with `exec`.
    #[test]
    fn run_failure_status_follows_the_shell() {
        let script = OsStr::new("xzless");
        for program in ["less", "/usr/bin/less"] {
            let program = OsStr::new(program);
            for (kind, status) in [
                (io::ErrorKind::NotFound, 127),
                (io::ErrorKind::PermissionDenied, 126),
            ] {
                assert_eq!(script_spawn_failed(script, program, kind.into()), status);
                assert_eq!(script_exec_failed(script, program, kind.into()), status);
            }
        }
    }
}
