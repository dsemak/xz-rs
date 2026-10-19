//! The `xz` program that the wrapper scripts run.

use std::env;
use std::path::PathBuf;
use std::process::Command;

/// Returns the `xz` program that the wrapper scripts run where upstream runs `xz`.
///
/// This is the `xz` of this project installed next to the running program, so that the
/// wrappers don't depend on which `xz` comes first in `PATH`. If there is none, it is `xz`,
/// which is searched for in `PATH` like upstream does.
pub fn xz_program() -> PathBuf {
    let name = format!("xz{}", env::consts::EXE_SUFFIX);
    env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("xz"))
}

/// Returns a command that runs [`xz_program`] like the wrapper scripts run `xz`.
///
/// Like the `xz` that upstream finds in `PATH`, it is invoked as `xz`, so that it prefixes its
/// messages with that name.
pub fn xz_command() -> Command {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut command = Command::new(xz_program());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::arg0(&mut command, "xz");
    command
}
