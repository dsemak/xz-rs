//! XZ decompression and concatenation utility
//!
//! Like upstream `xzcat`, this is `xz --decompress --stdout`, and it accepts all the options of
//! `xz`.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Xzcat);
}
