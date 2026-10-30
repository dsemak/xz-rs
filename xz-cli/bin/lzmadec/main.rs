//! Small LZMA decompression utility
//!
//! Like upstream, which builds it from the source of `xzdec`, this is `xzdec` decompressing
//! the `.lzma` format instead of `.xz`. The format is chosen when the program is built, so a
//! link to `xzdec` named `lzmadec` still decompresses `.xz`, as with upstream.

#[path = "../xzdec/opts.rs"]
mod opts;
#[path = "../xzdec/run.rs"]
mod run;

use opts::Tool;
use xz_core::config::DecodeMode;

/// This program, which decompresses only the `.lzma` format.
const LZMADEC: Tool = Tool {
    name: "lzmadec",
    format: DecodeMode::Lzma,
    about: "Small .lzma decompressor",
    long_about: "lzmadec is identical to xzdec except that lzmadec supports .lzma files instead \
                 of .xz files.",
};

fn main() {
    run::run(&LZMADEC);
}
