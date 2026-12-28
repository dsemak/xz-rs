//! The `xz` program that the wrapper scripts run.

use std::env;
use std::path::PathBuf;
use std::process::Command;

/// Returns the `xz` the wrappers run: the one installed next to the running program, so the
/// wrappers don't depend on `PATH` order, or plain `xz` (looked up in `PATH`) if absent.
pub fn xz_program() -> PathBuf {
    let name = format!("xz{}", env::consts::EXE_SUFFIX);
    env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("xz"))
}

/// Returns a command running [`xz_program`] with `argv[0]` set to `xz`, so its messages are
/// prefixed with `xz` whatever its path.
pub fn xz_command() -> Command {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut command = Command::new(xz_program());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::arg0(&mut command, "xz");
    command
}
