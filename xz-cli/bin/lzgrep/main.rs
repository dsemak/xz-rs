//! Compressed file grep utility using `grep`.
//!
//! This is `xzgrep`, which picks the grep variant from the name it is invoked as, the same
//! way a `lzgrep` symlink to `xzgrep` works.

#[path = "../xzgrep/main.rs"]
mod xzgrep;

fn main() {
    xzgrep::main();
}
