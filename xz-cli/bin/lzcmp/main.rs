//! Compressed file comparison utility using `cmp`
//!
//! Upstream installs `lzcmp` as a link to `xzdiff`, which compares the files like `cmp` when
//! the name it is invoked with contains `cmp`. Like such a link, this is `xzdiff`.

#[path = "../xzdiff/main.rs"]
mod xzdiff;

fn main() {
    xzdiff::main();
}
