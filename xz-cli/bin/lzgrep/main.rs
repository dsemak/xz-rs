//! Compressed file grep utility
//!
//! Upstream installs `lzgrep` as a link to `xzgrep`, which selects the `grep` program by the
//! name it is invoked with. Like such a link, this is `xzgrep`, which runs `grep` when
//! invoked as `lzgrep`.

#[path = "../xzgrep/main.rs"]
mod xzgrep;

fn main() {
    xzgrep::main();
}
