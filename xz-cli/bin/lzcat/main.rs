//! LZMA decompression and concatenation utility
//!
//! Like upstream `lzcat`, this is `xz --format=lzma --decompress --stdout`, and it accepts all
//! the options of `xz`.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Lzcat);
}
