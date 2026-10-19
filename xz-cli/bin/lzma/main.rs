//! LZMA compression and decompression utility
//!
//! Like upstream `lzma`, this is `xz --format=lzma`, and it accepts all the options of `xz`.
//!
//! Like upstream, it runs as the program selected by the name it is invoked with (see
//! [`xz_cli::xz_main`]), so a link to it named `xz` runs as `xz`. The program of its own
//! name is only the fallback for when the arguments of the process lack the program name.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Lzma);
}
