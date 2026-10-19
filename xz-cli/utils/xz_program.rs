//! The `xz` program that the wrapper scripts run.

use std::env;
use std::path::PathBuf;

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
