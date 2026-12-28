//! XZ-compressed file comparison utility using `cmp`.
//!
//! This is `xzdiff`, which acts as `cmp` when its invocation name contains `cmp`.

#[path = "../xzdiff/main.rs"]
mod xzdiff;

fn main() {
    xzdiff::main();
}
