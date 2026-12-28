//! Compressed file comparison utility using `diff`.
//!
//! This is `xzdiff` under another name.

#[path = "../xzdiff/main.rs"]
mod xzdiff;

fn main() {
    xzdiff::main();
}
