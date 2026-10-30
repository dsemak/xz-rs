//! XZ-compressed file grep utility using `grep -F`
//!
//! Upstream installs `xzfgrep` as a link to `xzgrep`, which selects the `grep` program by the
//! name it is invoked with. Like such a link, this is `xzgrep`, which runs `grep -F` when
//! invoked as `xzfgrep`.

#[path = "../xzgrep/main.rs"]
mod xzgrep;

fn main() {
    xzgrep::main();
}
