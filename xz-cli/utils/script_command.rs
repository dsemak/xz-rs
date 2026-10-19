//! Commands that the wrapper scripts run and that the user may replace.

use std::ffi::{OsStr, OsString};
use std::process::Command;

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
    /// `"$@"`. On other platforms, it is split into words at whitespace, the first of which is
    /// the program.
    pub fn command(&self) -> Command {
        match self {
            Self::Default(words) => {
                let mut command = Command::new(words.first().copied().unwrap_or_default());
                command.args(words.iter().skip(1));
                command
            }
            Self::Shell(value) => shell_command(value),
        }
    }
}

/// Returns a command that runs the shell command `value` followed by the arguments that are
/// added to the returned command.
#[cfg(unix)]
fn shell_command(value: &OsStr) -> Command {
    let mut script = value.to_os_string();
    script.push(" \"$@\"");
    let mut command = Command::new("sh");
    // The word after the script is `$0` of the shell, which names it in its messages.
    command.arg("-c").arg(script).arg("sh");
    command
}

/// Returns a command that runs the program named by the first word of `value`, with the
/// other words and then the arguments that are added to the returned command as arguments.
#[cfg(windows)]
fn shell_command(value: &OsStr) -> Command {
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
            let command = command.command();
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
        let output = command.command().args(["e f", "$VAR"]).output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"a b|c d|e f|$VAR|");
    }
}
