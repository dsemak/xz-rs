//! XZ compression utility
//!
//! Compresses or decompresses `.xz` and `.lzma` files like upstream `xz`.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Xz);
}
