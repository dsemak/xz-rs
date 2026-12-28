//! Compressed file pager utility using `more`.
//!
//! This is `xzmore`; usage and messages use the name it is invoked as.

#[path = "../xzmore/main.rs"]
mod xzmore;

fn main() {
    xzmore::main();
}
