//! Compressed file pager utility using `more`
//!
//! Upstream installs `lzmore` as a link to `xzmore`. Like such a link, this is `xzmore`.

#[path = "../xzmore/main.rs"]
mod xzmore;

fn main() {
    xzmore::main();
}
