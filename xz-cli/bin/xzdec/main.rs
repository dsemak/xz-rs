//! Small XZ decompression utility.
//!
//! A minimal decompressor for `.xz` files, a drop-in for `xz --decompress --stdout` in
//! common cases.

mod opts;
mod run;

use opts::Tool;
use xz_pipeline::config::DecodeMode;

/// `xzdec` decodes only the `.xz` format.
const XZDEC: Tool = Tool {
    name: "xzdec",
    format: DecodeMode::Xz,
    format_name: "xz",
};

fn main() {
    run::run(&XZDEC);
}
