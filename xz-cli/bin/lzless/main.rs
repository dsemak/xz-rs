//! Compressed file pager utility using `less`
//!
//! Upstream installs `lzless` as a link to `xzless`. Like such a link, this is `xzless`,
//! which prints its usage and messages with the name it was invoked as.

#[path = "../xzless/main.rs"]
mod xzless;

fn main() {
    xzless::main();
}
