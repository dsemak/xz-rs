//! Compressed file pager utility using `more`
//!
//! Upstream installs `lzmore` as a link to `xzmore`. Like such a link, this is `xzmore`,
//! which prints its usage and messages with the name it was invoked as.

#[path = "../xzmore/main.rs"]
mod xzmore;

fn main() {
    xzmore::main();
}
