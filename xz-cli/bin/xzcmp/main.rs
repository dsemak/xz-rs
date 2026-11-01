//! XZ-compressed file comparison utility
//!
//! Upstream installs `xzcmp` as a link to `xzdiff`, which compares the files like `cmp` when
//! the name it is invoked with contains `cmp`. Like such a link, this is `xzdiff`.

#[path = "../xzdiff/main.rs"]
mod xzdiff;

fn main() {
    xzdiff::main();
}
