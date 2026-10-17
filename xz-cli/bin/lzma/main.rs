//! LZMA compression and decompression utility
//!
//! Like upstream `lzma`, this is `xz --format=lzma`, and it accepts all the options of `xz`.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Lzma);
}
