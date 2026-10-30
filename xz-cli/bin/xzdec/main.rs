//! Small XZ decompression utility
//!
//! A minimal decompression-only utility for XZ files that serves as a drop-in
//! replacement for xz --decompress --stdout in common scenarios.

mod opts;
mod run;

use opts::Tool;
use xz_core::config::DecodeMode;

/// This program, which decompresses only the `.xz` format.
const XZDEC: Tool = Tool {
    name: "xzdec",
    format: DecodeMode::Xz,
    format_name: "xz",
};

fn main() {
    run::run(&XZDEC);
}
