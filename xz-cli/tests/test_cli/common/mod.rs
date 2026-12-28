use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError};

use tokio::io::AsyncWriteExt;

mod data;
mod pager;
mod upstream;
mod vectors;

pub use data::{generate_random_data, BINARY_DATA, REPETITIVE_DATA, SAMPLE_TEXT};
#[cfg(unix)]
pub use pager::write_fake_less;
pub use pager::{bad_files_fixture, path_with_first, xz_dir};
pub use upstream::{assert_generated_roundtrip, generated_abc, generated_random, generated_text};
pub use vectors::Vector;

/// Kind of the link that [`Fixture::run_link`] runs a binary through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// A symbolic link to the binary
    Symbolic,
    /// A hard link to the binary, or a copy if the file system cannot link it; the program
    /// cannot tell the difference
    Hard,
}

/// Type of binary to execute
#[derive(Debug, Clone)]
pub enum BinaryType {
    /// Our own binary built by cargo
    Cargo(String),
    /// System binary available in PATH
    System(String),
}

impl BinaryType {
    /// Create a new cargo binary type
    pub fn cargo(name: impl Into<String>) -> Self {
        Self::Cargo(name.into())
    }

    /// Create a new system binary type
    pub fn system(name: impl Into<String>) -> Self {
        Self::System(name.into())
    }

    /// Returns the path to the binary for this variant.
    ///
    /// # Panics
    ///
    /// Panics if the binary cannot be found.
    pub fn get_path(&self) -> String {
        match self {
            BinaryType::Cargo(name) => {
                let bin_env = format!("CARGO_BIN_EXE_{name}");
                let path = Self::locate_cargo_binary(name, &bin_env).unwrap_or_else(|| {
                    panic!(
                        "Binary '{name}' not found. Set '{bin_env}' or build the project binaries.",
                    )
                });
                path.to_string_lossy().into_owned()
            }
            BinaryType::System(name) => find_system_binary(name)
                .unwrap_or_else(|| panic!("Binary {name} not found in PATH")),
        }
    }

    /// Returns a command that runs the binary.
    ///
    /// Our binaries get their plain name as `argv[0]`, as if found in `PATH`: they select
    /// their mode by it and prefix their messages with it. The environment is isolated by
    /// [`isolate_environment`].
    ///
    /// # Panics
    ///
    /// Panics if the binary cannot be found.
    pub fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(self.get_path());
        #[cfg(unix)]
        if let BinaryType::Cargo(name) = self {
            std::os::unix::process::CommandExt::arg0(&mut command, name);
        }
        isolate_environment(&mut command);
        command
    }

    fn locate_cargo_binary(name: &str, bin_env: &str) -> Option<PathBuf> {
        if let Some(path) = std::env::var_os(bin_env) {
            let path = PathBuf::from(path);
            if Self::is_valid_binary(&path) {
                return Some(path);
            }
        }

        let exe_suffix = std::env::consts::EXE_SUFFIX;
        let exe_name = if exe_suffix.is_empty() || name.ends_with(exe_suffix) {
            name.to_string()
        } else {
            format!("{name}{exe_suffix}")
        };

        let profiles = Self::candidate_profiles();
        for target_dir in Self::candidate_target_dirs() {
            if let Some(path) = Self::search_target_dir(&target_dir, name, &exe_name, &profiles) {
                return Some(path);
            }
        }
        None
    }

    fn candidate_profiles() -> Vec<String> {
        let mut profiles = Vec::new();
        if let Ok(profile) = std::env::var("CARGO_PROFILE") {
            profiles.push(profile);
        }
        if let Ok(profile) = std::env::var("PROFILE") {
            profiles.push(profile);
        }
        if cfg!(debug_assertions) {
            profiles.push("debug".to_string());
            profiles.push("test".to_string());
        } else {
            profiles.push("release".to_string());
        }
        profiles.push("release".to_string());
        profiles.push("debug".to_string());

        profiles
            .into_iter()
            .filter(|profile| !profile.is_empty())
            .fold(Vec::new(), |mut acc, profile| {
                if !acc.contains(&profile) {
                    acc.push(profile);
                }
                acc
            })
    }

    fn candidate_target_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR") {
            Self::push_dir(&mut dirs, PathBuf::from(dir));
        }
        if let Some(dir) = std::env::var_os("CARGO_WORKSPACE_DIR") {
            Self::push_dir(&mut dirs, PathBuf::from(dir).join("target"));
        }
        if let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
            let manifest = PathBuf::from(dir);
            for ancestor in manifest.ancestors() {
                Self::push_dir(&mut dirs, ancestor.join("target"));
            }
        }
        if let Ok(current_dir) = std::env::current_dir() {
            if let Some(parent) = current_dir.parent() {
                Self::push_dir(&mut dirs, parent.join("target"));
            }
        }
        Self::push_dir(&mut dirs, PathBuf::from("target"));
        dirs
    }

    fn search_target_dir(
        target_dir: &Path,
        name: &str,
        exe_name: &str,
        profiles: &[String],
    ) -> Option<PathBuf> {
        if !target_dir.is_dir() {
            return None;
        }

        let mut dirs = Vec::new();
        Self::push_dir(&mut dirs, target_dir.to_path_buf());
        for profile in profiles {
            Self::push_dir(&mut dirs, target_dir.join(profile));
        }

        if let Ok(entries) = target_dir.read_dir() {
            for entry in entries.flatten() {
                if !entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    continue;
                }
                let subdir = entry.path();
                Self::push_dir(&mut dirs, subdir.clone());
                for profile in profiles {
                    Self::push_dir(&mut dirs, subdir.join(profile));
                }
            }
        }

        for dir in dirs {
            if let Some(found) = Self::check_dir_for_binary(&dir, name, exe_name) {
                return Some(found);
            }
        }
        None
    }

    fn check_dir_for_binary(dir: &Path, name: &str, exe_name: &str) -> Option<PathBuf> {
        for candidate in [name, exe_name] {
            if candidate.is_empty() {
                continue;
            }
            let path = dir.join(candidate);
            if Self::is_valid_binary(&path) {
                return Some(path);
            }
        }

        let deps_dir = dir.join("deps");
        if deps_dir.is_dir() {
            if let Ok(entries) = deps_dir.read_dir() {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !Self::is_valid_binary(&path) {
                        continue;
                    }
                    let file_name = entry.file_name();
                    let file_name = file_name.to_string_lossy();
                    if Self::binary_name_matches(&file_name, name, exe_name) {
                        return Some(path);
                    }
                }
            }
        }
        None
    }

    fn binary_name_matches(file_name: &str, name: &str, exe_name: &str) -> bool {
        if file_name == name || file_name == exe_name {
            return true;
        }
        if let Some((prefix, _)) = file_name.split_once('-') {
            if prefix == name || prefix == exe_name {
                return true;
            }
        }
        false
    }

    fn is_valid_binary(path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }
        !matches!(path.extension().and_then(|ext| ext.to_str()), Some("d"))
    }

    fn push_dir(candidates: &mut Vec<PathBuf>, dir: PathBuf) {
        if dir.is_dir() && !candidates.contains(&dir) {
            candidates.push(dir);
        }
    }
}

/// Finds a system binary in `PATH`, falling back to the usual system directories.
fn find_system_binary(name: &str) -> Option<String> {
    if let Ok(path) = which::which(name) {
        return Some(path.to_string_lossy().to_string());
    }

    let common_paths = ["/usr/bin", "/usr/local/bin", "/bin", "/sbin", "/usr/sbin"];

    for base_path in &common_paths {
        let full_path = Path::new(base_path).join(name);
        if full_path.exists() && full_path.is_file() {
            return Some(full_path.to_string_lossy().to_string());
        }
    }

    None
}

/// XZ Utils release that the comparisons with installed system binaries expect.
pub const UPSTREAM_VERSION: &str = "5.8.5";

/// Removes the inherited environment variables that would change the results of the tests;
/// a test may still set them on the command explicitly.
///
/// The locale variables (`LANG`, `LC_*`) are removed so that number formatting and message
/// escaping follow the C locale. `XZ_DEFAULTS` and `XZ_OPT` would add options, and
/// `POSIXLY_CORRECT` makes option parsing stop at the first file name.
fn isolate_environment(command: &mut std::process::Command) {
    for (name, _) in std::env::vars_os() {
        if name == "LANG" || name.as_encoded_bytes().starts_with(b"LC_") {
            command.env_remove(name);
        }
    }
    command
        .env_remove("XZ_DEFAULTS")
        .env_remove("XZ_OPT")
        .env_remove("POSIXLY_CORRECT");
}

/// Results of [`find_upstream_binary`], by binary name.
static UPSTREAM_BINARIES: Mutex<BTreeMap<String, Option<String>>> = Mutex::new(BTreeMap::new());

/// Returns the XZ Utils version of the binary at `path`, such as `5.8.5`.
///
/// Returns `None` if the binary cannot be run or is not XZ Utils, such as a BusyBox applet or
/// one of our own installed binaries.
fn xz_utils_version(path: &str) -> Option<String> {
    let output = std::process::Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let (_, version) = stdout.lines().next()?.split_once("(XZ Utils) ")?;
    Some(version.trim().to_string())
}

/// Finds the system XZ Utils binary `name` to compare our behaviour with, if it is release
/// [`UPSTREAM_VERSION`].
///
/// Each binary is checked once. Any other release is skipped with a note on the harness's
/// stderr, so that upgrading the system XZ Utils skips the comparisons instead of failing them.
pub fn find_upstream_binary(name: &str) -> Option<String> {
    let cached = UPSTREAM_BINARIES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(name)
        .cloned();
    if let Some(binary) = cached {
        return binary;
    }

    // Probe without the lock so a slow binary doesn't block lookups of others. Racing first
    // lookups may probe twice; the first result wins.
    let binary = probe_upstream_binary(name);
    UPSTREAM_BINARIES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(name.to_string())
        .or_insert(binary)
        .clone()
}

/// Returns the path of the system binary `name` if it is XZ Utils [`UPSTREAM_VERSION`].
fn probe_upstream_binary(name: &str) -> Option<String> {
    let path = find_system_binary(name)?;
    let found = match xz_utils_version(&path) {
        Some(version) if version == UPSTREAM_VERSION => return Some(path),
        Some(version) => format!("XZ Utils {version}"),
        None => "not XZ Utils".to_string(),
    };
    // The note is informational; failing to print it doesn't matter.
    let _ = writeln!(
        std::io::stderr(),
        "note: skipping comparisons with {path}: it is {found}, but the reference is XZ Utils \
         {UPSTREAM_VERSION}"
    );
    None
}

/// Removes the `program: ` prefix from each line of `stderr`, where `program` is one of
/// `programs`.
///
/// Lines without such a prefix are kept unchanged.
pub fn strip_program_names(stderr: &str, programs: &[&str]) -> String {
    stderr
        .lines()
        .map(|line| {
            programs
                .iter()
                .find_map(|program| line.strip_prefix(program)?.strip_prefix(": "))
                .unwrap_or(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Replaces `\` with `/` on Windows, where output paths may have either separator.
pub fn with_forward_slashes(text: &str) -> String {
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.to_owned()
    }
}

/// Creates the executable file `path` that runs `script` with `sh`.
///
/// A `sh` child writes the file, so this process never holds it open for writing. Otherwise
/// a child forked concurrently by another test could inherit the descriptor until its `exec`,
/// and running the script meanwhile would fail with `ETXTBSY` on Linux.
///
/// # Panics
///
/// Panics if the file cannot be created.
#[cfg(unix)]
pub fn write_script(path: &Path, script: &str) {
    let mut child = std::process::Command::new("sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(format!("#!/bin/sh\n{script}").as_bytes())
        .unwrap();
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "{}: {status}", path.display());
}

/// Output of a finished command.
#[derive(Eq, PartialEq)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout_raw: Vec<u8>,
    pub stdout: String,
    pub stderr: String,
}

/// Checks that two command outputs are identical.
///
/// # Panics
///
/// Panics if the outputs differ.
pub fn compare_outputs(output_1: &Output, output_2: &Output) {
    assert_eq!(output_1.status.success(), output_2.status.success());
    assert!(output_1.stdout_raw == output_2.stdout_raw);
    assert!(output_1.stdout == output_2.stdout);
    assert!(output_1.stderr == output_2.stderr);
}

/// Temporary directory that the tests create their files in and run binaries against.
pub struct Fixture {
    root_dir: tempfile::TempDir,
}

impl Fixture {
    /// Create fixture with vectors
    ///
    /// # Panics
    ///
    /// Panics if the temporary directory cannot be created or if any vector cannot be written.
    pub fn with_vectors(vectors: &[Vector]) -> Self {
        let root_dir = tempfile::TempDir::new().unwrap();
        for vector in vectors {
            vector.copy_to(root_dir.path());
        }
        Self { root_dir }
    }

    /// Create fixture with a single vector
    ///
    /// # Panics
    ///
    /// Panics if the temporary directory cannot be created or if the vector cannot be written.
    pub fn with_vector(vector: &Vector) -> Self {
        let root_dir = tempfile::TempDir::new().unwrap();
        vector.copy_to(root_dir.path());
        Self { root_dir }
    }

    /// Create fixture with multiple files
    ///
    /// # Panics
    ///
    /// Panics if the temporary directory cannot be created or if any fixture file
    /// cannot be written.
    pub fn with_files(names: &[&str], contents: &[&[u8]]) -> Self {
        let root_dir = tempfile::TempDir::new().unwrap();
        let file_paths: Vec<PathBuf> = names
            .iter()
            .map(|name| root_dir.path().join(name))
            .collect();
        for (path, contents) in file_paths.iter().zip(contents) {
            fs::write(path, contents).unwrap();
        }

        Self { root_dir }
    }

    /// Create fixture with single file
    ///
    /// # Panics
    ///
    /// Panics if the temporary directory cannot be created or if the fixture file
    /// cannot be written.
    pub fn with_file(name: &str, contents: &[u8]) -> Self {
        let root_dir = tempfile::TempDir::new().unwrap();
        let path = root_dir.path().join(name);
        fs::write(&path, contents).unwrap();

        Self { root_dir }
    }

    /// Get full path for a file in the fixture
    pub fn path(&self, name: &str) -> String {
        format!("{}/{}", self.root_dir.path().display(), name)
    }

    /// Get compressed path (adds .xz extension)
    pub fn compressed_path(&self, name: &str) -> String {
        format!("{}.xz", self.path(name))
    }

    /// Get compressed path using the legacy `.lzma` extension.
    pub fn lzma_path(&self, name: &str) -> String {
        format!("{}.lzma", self.path(name))
    }

    /// Remove a file from the fixture
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be removed.
    pub fn remove_file(&self, name: &str) {
        let path = self.root_dir.path().join(name);
        fs::remove_file(path).unwrap();
    }

    /// Check if a file exists in the fixture
    pub fn file_exists(&self, name: &str) -> bool {
        self.root_dir.path().join(name).exists()
    }

    /// Run a cargo binary with the specified arguments
    pub async fn run_cargo(&mut self, name: &str, args: &[&str]) -> Output {
        self.run(BinaryType::cargo(name), args).await
    }

    /// Run a system binary with the specified arguments if available
    pub async fn run_system(&mut self, name: &str, args: &[&str]) -> Option<Output> {
        if find_system_binary(name).is_some() {
            Some(self.run(BinaryType::system(name), args).await)
        } else {
            None
        }
    }

    /// Runs the system XZ Utils binary `name` if [`find_upstream_binary`] finds it.
    pub async fn run_upstream(&mut self, name: &str, args: &[&str]) -> Option<Output> {
        find_upstream_binary(name)?;
        Some(self.run(BinaryType::system(name), args).await)
    }

    /// Assert that files have expected contents
    ///
    /// # Panics
    ///
    /// Panics if the contents of a file don't match. A missing file counts as empty.
    pub fn assert_files(&self, names: &[&str], contents: &[&[u8]]) {
        for (name, expected_contents) in names.iter().zip(contents) {
            let path = self.root_dir.path().join(name);
            let actual_contents = fs::read(path).unwrap_or_default();
            assert!(
                actual_contents == *expected_contents,
                "unexpected contents of {name}"
            );
        }
    }

    /// Returns the fixture directory.
    pub fn root_dir_path(&self) -> &Path {
        self.root_dir.path()
    }

    /// Runs a binary to completion, feeding it `stdin_bytes` and collecting its output.
    async fn run_process(
        &mut self,
        binary_type: &BinaryType,
        args: &[&str],
        env_vars: &[(&str, &str)],
        stdin_bytes: Option<Vec<u8>>,
    ) -> Output {
        let mut command = tokio::process::Command::from(binary_type.command());
        command
            .args(args)
            .envs(env_vars.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();

        // Write stdin from a separate task while the output is read: a child that writes
        // before it has read all its input (such as single-threaded `xz`) would otherwise
        // block on a full stdout pipe while we block on a full stdin pipe. Dropping stdin
        // sends EOF.
        let stdin = child.stdin.take();
        let stdin_len = stdin_bytes.as_ref().map_or(0, Vec::len);
        let stdin_writer = stdin_bytes.zip(stdin).map(|(stdin_bytes, mut stdin)| {
            tokio::spawn(async move { stdin.write_all(&stdin_bytes).await })
        });

        let raw_output = child.wait_with_output().await.unwrap();
        if let Some(stdin_writer) = stdin_writer {
            // The child has exited, so a writer that is still running can only be blocked
            // on a pipe kept open by some other process that never reads it.
            if !stdin_writer.is_finished() {
                stdin_writer.abort();
            }
            match stdin_writer.await {
                // The child may exit without reading all its input.
                Ok(Err(err)) if err.kind() == std::io::ErrorKind::BrokenPipe => {}
                Ok(Err(err)) => panic!("failed write to stdin ({stdin_len} bytes): {err}"),
                Ok(Ok(())) => {}
                Err(err) if err.is_cancelled() => {}
                Err(err) => panic!("stdin writer task failed: {err}"),
            }
        }
        Output {
            status: raw_output.status,
            stdout: String::from_utf8_lossy(&raw_output.stdout).into_owned(),
            stdout_raw: raw_output.stdout,
            stderr: String::from_utf8_lossy(&raw_output.stderr).into_owned(),
        }
    }

    /// Run a binary with the specified arguments and optional stdin input
    ///
    /// # Panics
    ///
    /// Panics if the process cannot be spawned, if writing to stdin fails, or if
    /// awaiting process output fails.
    pub async fn run_with_stdin(
        &mut self,
        binary_type: BinaryType,
        args: &[&str],
        args_to_stdin: Option<Vec<&str>>,
    ) -> Output {
        let stdin_bytes = args_to_stdin.map(|stdin_args| {
            let mut converted_args = Vec::new();
            for arg in stdin_args {
                converted_args.extend_from_slice(arg.as_bytes());
            }
            converted_args
        });

        self.run_process(&binary_type, args, &[], stdin_bytes).await
    }

    /// Run a binary with raw stdin bytes.
    ///
    /// # Panics
    ///
    /// Panics if the process cannot be spawned, if writing to stdin fails, or if
    /// awaiting process output fails.
    pub async fn run_with_stdin_raw(
        &mut self,
        binary_type: BinaryType,
        args: &[&str],
        stdin: &[u8],
    ) -> Output {
        self.run_process(&binary_type, args, &[], Some(stdin.to_vec()))
            .await
    }

    /// Run a binary with raw stdin bytes and environment variables.
    pub async fn run_with_stdin_raw_env(
        &mut self,
        binary_type: BinaryType,
        args: &[&str],
        stdin: &[u8],
        env_vars: &[(&str, &str)],
    ) -> Output {
        self.run_process(&binary_type, args, env_vars, Some(stdin.to_vec()))
            .await
    }

    /// Runs `binary` through a new link of kind `kind` named `link`, with `argv0` as
    /// `argv[0]`, the arguments `args` and `stdin` as standard input, in the directory of the
    /// fixture.
    ///
    /// Installed tools are often links to one binary, and the C library may take the program
    /// name from the link rather than from `argv[0]`.
    ///
    /// # Panics
    ///
    /// Panics if the link cannot be created or the binary cannot be run.
    #[cfg(unix)]
    pub async fn run_link(
        &mut self,
        binary: &BinaryType,
        kind: LinkKind,
        link: &str,
        argv0: &str,
        args: &[&str],
        stdin: &[u8],
    ) -> Output {
        use std::os::unix::process::CommandExt;

        let links = tempfile::tempdir_in(self.root_dir_path()).unwrap();
        let path = links.path().join(link);
        match kind {
            LinkKind::Symbolic => std::os::unix::fs::symlink(binary.get_path(), &path).unwrap(),
            LinkKind::Hard => {
                // The binary may be a symbolic link itself, such as in a package manager.
                let target = fs::canonicalize(binary.get_path()).unwrap();
                if fs::hard_link(&target, &path).is_err() {
                    fs::copy(&target, &path).unwrap();
                }
            }
        }
        let mut command = std::process::Command::new(&path);
        isolate_environment(&mut command);
        command
            .arg0(argv0)
            .args(args)
            .current_dir(self.root_dir_path())
            .stdin(if stdin.is_empty() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        if let Some(mut pipe) = child.stdin.take() {
            // The program may exit without reading its input.
            match pipe.write_all(stdin).await {
                Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {}
                result => result.unwrap(),
            }
        }
        let output = child.wait_with_output().await.unwrap();
        Output {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stdout_raw: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Runs our binary `name` and, if [`find_upstream_binary`] finds the system one, runs it
    /// too and checks that both behave identically. Returns the output of our binary.
    ///
    /// Diagnostics are compared without the program-name prefix, which depends on the path.
    ///
    /// # Panics
    ///
    /// Panics if a binary cannot be run, or if the exit status, standard output or
    /// diagnostics of our binary differ from upstream.
    pub async fn run_cargo_like_upstream(
        &mut self,
        name: &str,
        args: &[&str],
        stdin: &[u8],
    ) -> Output {
        self.run_cargo_like_upstream_with_env(name, args, stdin, &[])
            .await
    }

    /// Like [`Fixture::run_cargo_like_upstream`], but runs both binaries with the
    /// environment variables `env_vars` added.
    ///
    /// # Panics
    ///
    /// Panics if a binary cannot be run, or if the exit status, standard output or
    /// diagnostics of our binary differ from upstream.
    pub async fn run_cargo_like_upstream_with_env(
        &mut self,
        name: &str,
        args: &[&str],
        stdin: &[u8],
        env_vars: &[(&str, &str)],
    ) -> Output {
        let ours = self
            .run_with_stdin_raw_env(BinaryType::cargo(name), args, stdin, env_vars)
            .await;

        if let Some(upstream_path) = find_upstream_binary(name) {
            let upstream = self
                .run_with_stdin_raw_env(BinaryType::system(name), args, stdin, env_vars)
                .await;
            let programs = [name, upstream_path.as_str()];
            assert_eq!(
                ours.status.code(),
                upstream.status.code(),
                "exit status of {name} {args:?} differs from upstream"
            );
            assert!(
                ours.stdout_raw == upstream.stdout_raw,
                "stdout of {name} {args:?} differs from upstream"
            );
            assert_eq!(
                strip_program_names(&ours.stderr, &programs),
                strip_program_names(&upstream.stderr, &programs),
                "diagnostics of {name} {args:?} differ from upstream"
            );
        }

        ours
    }

    /// Run a cargo binary with command-specific environment variables.
    pub async fn run_cargo_with_env(
        &mut self,
        name: &str,
        args: &[&str],
        env_vars: &[(&str, &str)],
    ) -> Output {
        self.run_with_env(BinaryType::cargo(name), args, env_vars)
            .await
    }

    /// Runs our binary `name` with `argv0` as `argv[0]`, the arguments `args`, the environment
    /// variables `env_vars` added and empty standard input.
    ///
    /// The wrappers prefix messages with `argv[0]` as given, like `$0` in the original
    /// scripts.
    ///
    /// # Panics
    ///
    /// Panics if the binary cannot be run.
    #[cfg(unix)]
    pub async fn run_cargo_as(
        &mut self,
        name: &str,
        argv0: &str,
        args: &[&str],
        env_vars: &[(&str, &str)],
    ) -> Output {
        use std::os::unix::process::CommandExt;

        let mut command = BinaryType::cargo(name).command();
        command
            .arg0(argv0)
            .args(args)
            .envs(env_vars.iter().copied())
            .stdin(Stdio::null());
        let output = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        Output {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stdout_raw: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Run a binary with the specified arguments
    async fn run(&mut self, binary_type: BinaryType, args: &[&str]) -> Output {
        self.run_with_stdin(binary_type, args, None).await
    }

    /// Run a binary with the specified arguments and environment variables.
    async fn run_with_env(
        &mut self,
        binary_type: BinaryType,
        args: &[&str],
        env_vars: &[(&str, &str)],
    ) -> Output {
        self.run_process(&binary_type, args, env_vars, None).await
    }
}

/// Checks that commands drop the user's xz options and `POSIXLY_CORRECT`, but a test may still
/// set them.
#[test]
fn command_removes_options_of_user() {
    const NAMES: [&str; 3] = ["XZ_DEFAULTS", "XZ_OPT", "POSIXLY_CORRECT"];

    let command = BinaryType::cargo("xz").command();
    let envs: BTreeMap<_, _> = command.get_envs().collect();
    for name in NAMES {
        assert_eq!(envs.get(std::ffi::OsStr::new(name)), Some(&None), "{name}");
    }

    let mut command = BinaryType::cargo("xz").command();
    command.env("XZ_OPT", "-v");
    let envs: BTreeMap<_, _> = command.get_envs().collect();
    assert_eq!(
        envs.get(std::ffi::OsStr::new("XZ_OPT")),
        Some(&Some(std::ffi::OsStr::new("-v")))
    );
}

/// Checks that a script from `write_script` is executable right away and gets its arguments.
#[cfg(unix)]
#[test]
fn written_script_runs() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("script");
    write_script(&script, "echo \"$#:$*\"\n");
    let mode = fs::metadata(&script).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);

    let output = std::process::Command::new(&script)
        .args(["a", "b c"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", output.status);
    assert_eq!(output.stdout, b"2:a b c\n");
}
