//! Compressed file pager utility using `less`.
//!
//! This is `xzless`; usage and messages use the name it is invoked as.

#[path = "../xzless/main.rs"]
mod xzless;

fn main() {
    xzless::main();
}
