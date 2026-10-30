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
    about: "Small .xz decompressor",
    long_about: "xzdec is a liblzma-based decompression-only tool for .xz (and only .xz) files. \
                 xzdec is intended to work as a drop-in replacement for xz(1) in the most common \
                 situations where a script has been written to use xz --decompress --stdout.",
};

fn main() {
    run::run(&XZDEC);
}
