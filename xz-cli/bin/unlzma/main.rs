//! LZMA decompression utility
//!
//! Like upstream `unlzma`, this is `xz --format=lzma --decompress`, and it accepts all the
//! options of `xz`.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Unlzma);
}
