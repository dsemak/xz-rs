//! Small LZMA decompression utility.
//!
//! Built from the `xzdec` sources with the `.lzma` format fixed at build time, so a link to
//! `xzdec` named `lzmadec` still decodes `.xz`, as upstream does.

#[path = "../xzdec/opts.rs"]
mod opts;
#[path = "../xzdec/run.rs"]
mod run;

use opts::Tool;
use xz_pipeline::config::DecodeMode;

/// `lzmadec` decodes only the `.lzma` format.
const LZMADEC: Tool = Tool {
    name: "lzmadec",
    format: DecodeMode::Lzma,
    format_name: "lzma",
};

fn main() {
    run::run(&LZMADEC);
}
