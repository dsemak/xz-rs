# xz-pipeline

Compress and decompress `.xz` from any reader to any writer, blocking or with Tokio. This is the
crate to start with if you want XZ support in a Rust program.

It's part of [xz-rs](https://github.com/dsemak/xz-rs) and uses liblzma from
[XZ Utils](https://tukaani.org/xz/) ([official repository](https://github.com/tukaani-project/xz))
through the [`lzma-safe`](https://crates.io/crates/lzma-safe) bindings.

## Adding it

```toml
[dependencies]
xz-pipeline = "0.1"
```

If you don't need the async functions, add `default-features = false` to leave out Tokio. You'll
need a C compiler, but not liblzma itself: it's compiled from bundled sources and linked statically.

## Compressing and decompressing

```rust
use xz_pipeline::{
    options::{CompressionOptions, DecompressionOptions},
    pipeline::{compress, decompress},
};

fn main() -> xz_pipeline::Result<()> {
    let input = b"The quick brown fox jumps over the lazy dog";

    let mut packed = Vec::new();
    compress(&input[..], &mut packed, &CompressionOptions::default())?;

    let mut unpacked = Vec::new();
    let summary = decompress(&packed[..], &mut unpacked, &DecompressionOptions::default())?;

    assert_eq!(unpacked, input);
    println!("read {} bytes, wrote {}", summary.bytes_read, summary.bytes_written);
    Ok(())
}
```

`compress_async` and `decompress_async` do the same with Tokio's `AsyncRead` and `AsyncWrite`:

```rust
use tokio::fs::File;
use xz_pipeline::{options::DecompressionOptions, pipeline::decompress_async};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = File::open("backup.tar.xz").await?;
    let output = File::create("backup.tar").await?;

    decompress_async(input, output, &DecompressionOptions::default()).await?;
    Ok(())
}
```

Each async operation runs liblzma on its own thread, so it doesn't block the executor or use up
Tokio's blocking pool. The number of those threads isn't limited. If you start many operations at
once, put a semaphore in front of them. Dropping the future cancels the operation, but whatever
has been written stays written.

## Options

```rust
use std::num::NonZeroU64;

use xz_pipeline::{
    options::{Compression, CompressionOptions, DecompressionOptions, IntegrityCheck},
    Threading,
};

let compression = CompressionOptions::default()
    .with_level(Compression::Level9)
    .with_check(IntegrityCheck::Sha256)
    .with_threads(Threading::Exact(8));

let decompression = DecompressionOptions::default()
    .with_memlimit(NonZeroU64::new(64 * 1024 * 1024).unwrap());
```

There are also options for block sizes, filter chains, timeouts and buffer sizes; they're described
in the [API docs](https://docs.rs/xz-pipeline).

If the input isn't yours, note what the memory limit does. It bounds the memory liblzma uses while
decompressing (256 MiB by default), not the size of the output, and a tiny file can expand to
gigabytes. Limit the output in your writer if that matters.

## Other formats

Decompression recognises `.xz`, `.lzma` and `.lz` by their first bytes; `DecodeMode` restricts it to
one of them. To write the old `.lzma` format, use `EncodeFormat::Lzma`. It uses a single thread, and
the format has no integrity check, so prefer `.xz` unless something old needs to read the file.

## Tests

```bash
cargo test -p xz-pipeline
```

## License

[MIT](LICENSE). liblzma itself is under the BSD Zero Clause License.
