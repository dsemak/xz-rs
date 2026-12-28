//! LZMA file header information utility.
//!
//! Shows the uncompressed size and the LZMA1 options stored in `.lzma` file headers.

fn main() {
    xz_cli::lzmainfo_main();
}
