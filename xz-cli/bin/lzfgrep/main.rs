//! Compressed file grep utility using `grep -F`
//!
//! Upstream installs `lzfgrep` as a link to `xzgrep`, which selects the `grep` program by the
//! name it is invoked with. Like such a link, this is `xzgrep`, which runs `grep -F` when
//! invoked as `lzfgrep`.

#[path = "../xzgrep/main.rs"]
mod xzgrep;

fn main() {
    xzgrep::main();
}
