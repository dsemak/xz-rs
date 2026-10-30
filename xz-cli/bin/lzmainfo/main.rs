//! LZMA file header information utility
//!
//! Like upstream `lzmainfo`, this shows the uncompressed size and the LZMA1 options stored in
//! the headers of `.lzma` files.

fn main() {
    xz_cli::lzmainfo_main();
}
