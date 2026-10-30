mod basic;
mod cli_options;
mod edge_cases;

use crate::common::{path_with_first, xz_dir, BinaryType, Fixture, Output};

/// The environment variables of `less` that could change what it shows, which the tests set
/// to nothing, which `less` takes for unset.
const LESS_ENV_VARS: [(&str, &str); 3] = [("LESS", ""), ("LESSKEY", ""), ("LESSSECURE", "")];

/// Runs our `xzless` with `args` and `stdin` like upstream does with `xzless`, with our `xz`
/// first in `PATH` (see [`xz_dir`]).
///
/// The tests that use it need `less`, whose output is the input as it is when standard
/// output is not a terminal. Returns `None` if `less` is not installed.
async fn run_xzless(fixture: &mut Fixture, args: &[&str], stdin: &[u8]) -> Option<Output> {
    which::which("less").ok()?;
    let path = path_with_first(&xz_dir());
    let mut env_vars = LESS_ENV_VARS.to_vec();
    env_vars.push(("PATH", &path));
    let out = fixture
        .run_cargo_like_upstream_with_env("xzless", args, stdin, &env_vars)
        .await;
    Some(out)
}

/// Like [`run_xzless`], but runs only our `xzless`, with the environment variables
/// `env_vars` added.
async fn run_xzless_with_env(
    fixture: &mut Fixture,
    args: &[&str],
    stdin: &[u8],
    env_vars: &[(&str, &str)],
) -> Option<Output> {
    run_program_with_env(fixture, "xzless", args, stdin, env_vars).await
}

/// Like [`run_xzless_with_env`], but runs our `program`, which is `xzless` or a name of it.
async fn run_program_with_env(
    fixture: &mut Fixture,
    program: &str,
    args: &[&str],
    stdin: &[u8],
    env_vars: &[(&str, &str)],
) -> Option<Output> {
    which::which("less").ok()?;
    let path = path_with_first(&xz_dir());
    let mut env_vars = [&LESS_ENV_VARS[..], env_vars].concat();
    env_vars.push(("PATH", &path));
    let out = fixture
        .run_with_stdin_raw_env(BinaryType::cargo(program), args, stdin, &env_vars)
        .await;
    Some(out)
}

/// Like [`run_xzless`], but runs only our `lzless` without standard input.
async fn run_lzless(fixture: &mut Fixture, args: &[&str]) -> Option<Output> {
    run_program_with_env(fixture, "lzless", args, b"", &[]).await
}
