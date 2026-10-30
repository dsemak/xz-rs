//! Compressed file comparison utility using `diff`
//!
//! Upstream installs `lzdiff` as a link to `xzdiff`. Like such a link, this is `xzdiff`.

#[path = "../xzdiff/main.rs"]
mod xzdiff;

fn main() {
    xzdiff::main();
}
