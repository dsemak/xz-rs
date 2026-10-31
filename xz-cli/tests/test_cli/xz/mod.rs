mod attributes;
mod basic;
mod blocks;
mod cli_options;
mod edge_cases;
mod filters;
mod formats;
mod interop;
#[cfg(unix)]
mod invocation;
mod list;
mod memlimit;
#[cfg(unix)]
mod numbers;
pub(crate) mod options;
mod progress;
#[cfg(unix)]
mod sparse_stdout;
mod vectors;
