//! Compressed file comparison utility using `cmp`
//!
//! Upstream installs `lzcmp` as a link to `xzdiff`, which compares the files like `cmp` when
//! the name it is invoked with contains `cmp`, like `xzcmp` does. This is `xzcmp`.

#[path = "../xzcmp/main.rs"]
mod xzcmp;

fn main() {
    xzcmp::main();
}
