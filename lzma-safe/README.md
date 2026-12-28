# lzma-safe

Safe Rust bindings to liblzma, the compression library of [XZ Utils](https://tukaani.org/xz/)
([official repository](https://github.com/tukaani-project/xz)). You get liblzma's streaming
encoders and decoders as ordinary Rust types that clean up after themselves and return `Result`.

You feed it buffers and it hands buffers back, which gives you full control but takes some care.
If you just want to compress a file or a stream, [`xz-pipeline`](https://crates.io/crates/xz-pipeline) is easier.

It covers:

- `.xz` compression and decompression, with one or many threads
- the older `.lzma` format, raw streams, and reading `.lz`
- presets, custom filter chains and memory limits
- reading the index of an `.xz` file
- custom allocators

## Adding it

```toml
[dependencies]
lzma-safe = "0.1"
```

There's no need to install liblzma, only a C compiler. The
[`liblzma-sys`](https://crates.io/crates/liblzma-sys) crate brings the XZ Utils 5.8.5 sources with it,
and they're compiled and linked statically.

## Quick start

```rust
use lzma_safe::{Action, Stream};
use lzma_safe::encoder::options::{Compression, IntegrityCheck};

fn roundtrip(data: &[u8]) -> Result<Vec<u8>, lzma_safe::Error> {
    // Compress
    let stream = Stream::default();
    let mut encoder = stream.easy_encoder(Compression::Level6, IntegrityCheck::Crc64)?;
    let mut buffer = vec![0_u8; 256];
    let (_, len) = encoder.process(data, &mut buffer, Action::Finish)?;
    buffer.truncate(len);

    // Decompress
    let stream = Stream::default();
    let mut decoder = stream.auto_decoder(u64::MAX, Default::default())?;
    let mut out = vec![0_u8; data.len()];
    let (_, len) = decoder.process(&buffer, &mut out, Action::Finish)?;
    out.truncate(len);
    Ok(out)
}
```

The output buffer above is big enough for a small input. For real data, call `process` in a loop
and keep going while it still has output for you.

## Going further

- `Stream::multithreaded_encoder` and `Stream::mt_decoder` use several threads.
- `encoder::options` has the presets, filters and integrity checks; `decoder::options` has the
  decoder flags and memory limits.
- To supply your own allocator, implement `stream::Allocator` and pass it to
  `Stream::with_allocator`. The trait is `unsafe` because liblzma relies on it behaving like
  `malloc` and `free`.

The [API docs](https://docs.rs/lzma-safe) describe everything else.

## License

[MIT](LICENSE). liblzma itself is under the BSD Zero Clause License.
