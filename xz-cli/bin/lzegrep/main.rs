//! Compressed file grep utility using `grep -E`
//!
//! Upstream installs `lzegrep` as a link to `xzgrep`, which selects the `grep` program by the
//! name it is invoked with. Like such a link, this is `xzgrep`, which runs `grep -E` when
//! invoked as `lzegrep`.

#[path = "../xzgrep/main.rs"]
mod xzgrep;

fn main() {
    xzgrep::main();
}
