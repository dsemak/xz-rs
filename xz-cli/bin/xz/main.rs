//! XZ compression utility for `.xz` and `.lzma` files.
//!
//! The program is chosen by the name it is invoked as (see [`xz_cli::xz_main`]), so a link
//! to it named `unxz` runs as `unxz`; the built-in name is only a fallback for an empty `argv[0]`.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Xz);
}
