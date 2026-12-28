#[cfg(unix)]
mod closed_fds;
pub mod common;
#[cfg(unix)]
mod diagnostics;
mod lzcat;
mod lzma;
mod lzmadec;
mod lzmainfo;
mod man_pages;
#[cfg(unix)]
mod signals;
#[cfg(unix)]
mod terminal;
mod unlzma;
mod unxz;
mod xz;
mod xzcat;
mod xzcmp;
mod xzdec;
mod xzdiff;
mod xzgrep;
mod xzless;
mod xzmore;

const KB: usize = 1024;
const MB: usize = 1024 * KB;

const MAX_DURATION: std::time::Duration = std::time::Duration::from_secs(30);

/// Defines an async test that fails if it runs longer than [`MAX_DURATION`].
#[macro_export]
macro_rules! add_test {
    ($name:ident, $test:expr) => {
        #[tokio::test(flavor = "current_thread")]
        async fn $name() {
            tokio::time::timeout($crate::MAX_DURATION, $test)
                .await
                .expect("timeout expired");
        }
    };
}
