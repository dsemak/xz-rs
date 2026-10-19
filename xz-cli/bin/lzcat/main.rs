//! LZMA decompression and concatenation utility
//!
//! Like upstream `lzcat`, this is `xz --format=lzma --decompress --stdout`, and it accepts all
//! the options of `xz`.
//!
//! Like upstream, it runs as the program selected by the name it is invoked with (see
//! [`xz_cli::xz_main`]), so a link to it named `xz` runs as `xz`. The program of its own
//! name is only the fallback for when the arguments of the process lack the program name.

fn main() {
    xz_cli::xz_main(xz_cli::Invocation::Lzcat);
}
