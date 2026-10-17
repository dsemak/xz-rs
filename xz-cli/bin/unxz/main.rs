//! XZ decompression utility
//!
//! Like upstream `unxz`, this is `xz --decompress`, and it accepts all the options of `xz`.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Unxz);
}
