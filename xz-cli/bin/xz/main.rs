//! XZ compression utility
//!
//! Compresses or decompresses `.xz` and `.lzma` files like upstream `xz`.
//!
//! Like upstream, it runs as the program selected by the name it is invoked with (see
//! [`xz_cli::xz_main`]), so a link to it named `unxz` runs as `unxz`. The program of its own
//! name is only the fallback for when the arguments of the process lack the program name.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Xz);
}
