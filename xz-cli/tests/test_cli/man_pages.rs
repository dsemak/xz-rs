//! Tests of the man pages in `man/man1` at the root of the workspace.
//!
//! The main pages are verbatim copies from the XZ Utils release that the submodule
//! `third_party/xz` is pinned to; [`RELEASE`] makes a submodule bump fail until they are
//! refreshed. Aliases that XZ Utils installs as symbolic links are `.so man1/<page>.1` files
//! instead, which `man` follows and which survive a checkout without symbolic links.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The upstream release that the pages are copies of, as major, minor and patch version.
const RELEASE: [u32; 3] = [5, 8, 5];

/// Each main page, its source file in the submodule and the aliases that link to it.
const PAGES: &[(&str, &str, &[&str])] = &[
    (
        "xz",
        "src/xz/xz.1",
        &["unxz", "xzcat", "lzma", "unlzma", "lzcat"],
    ),
    ("xzdec", "src/xzdec/xzdec.1", &["lzmadec"]),
    ("lzmainfo", "src/lzmainfo/lzmainfo.1", &[]),
    (
        "xzdiff",
        "src/scripts/xzdiff.1",
        &["xzcmp", "lzdiff", "lzcmp"],
    ),
    (
        "xzgrep",
        "src/scripts/xzgrep.1",
        &["xzegrep", "xzfgrep", "lzgrep", "lzegrep", "lzfgrep"],
    ),
    ("xzless", "src/scripts/xzless.1", &["lzless"]),
    ("xzmore", "src/scripts/xzmore.1", &["lzmore"]),
];

/// Returns the directory of the man pages.
fn man1_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../man/man1")
}

/// Returns the checkout of the upstream sources.
fn upstream_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../third_party/xz")
}

/// Returns the value of the macro `LZMA_VERSION_<part>` in the upstream `lzma/version.h`.
///
/// # Panics
///
/// Panics if the header cannot be read or does not define the macro.
fn upstream_version_macro(header: &str, part: &str) -> String {
    let prefix = format!("#define LZMA_VERSION_{part} ");
    header
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(|value| value.trim().to_owned())
        .unwrap_or_else(|| panic!("version.h lacks LZMA_VERSION_{part}"))
}

/// Returns the names of the programs of the `[[bin]]` targets in the manifest of this package.
///
/// # Panics
///
/// Panics if the manifest cannot be read.
fn shipped_programs() -> BTreeSet<String> {
    let manifest = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("read the manifest");
    let mut programs = BTreeSet::new();
    let mut in_bin = false;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_bin = line == "[[bin]]";
        } else if let Some(name) = line
            .strip_prefix("name = \"")
            .and_then(|rest| rest.strip_suffix('"'))
            .filter(|_| in_bin)
        {
            programs.insert(name.to_owned());
        }
    }
    programs
}

// Test that the submodule and `liblzma-sys` are the stable release that the pages are copies of.
#[test]
fn submodule_is_the_release_of_the_pages() {
    let header = fs::read_to_string(upstream_dir().join("src/liblzma/api/lzma/version.h"))
        .expect("read version.h");
    let version = ["MAJOR", "MINOR", "PATCH"].map(|part| {
        upstream_version_macro(&header, part)
            .parse::<u32>()
            .unwrap_or_else(|_| panic!("LZMA_VERSION_{part} is not a number"))
    });
    assert_eq!(
        version, RELEASE,
        "the submodule was bumped: refresh man/man1 from it and update RELEASE"
    );
    assert_eq!(
        upstream_version_macro(&header, "STABILITY"),
        "LZMA_VERSION_STABILITY_STABLE"
    );

    let [major, minor, patch] = RELEASE;
    assert_eq!(
        xz_pipeline::LiblzmaVersion::HEADER_NUMBER,
        major * 10_000_000 + minor * 10_000 + patch * 10 + 2,
        "`liblzma-sys` bundles another release: bump the submodule to it"
    );
}

// Test that each main page is byte for byte the file from the submodule.
//
// With `core.autocrlf` the submodule is checked out with CRLF while `/.gitattributes` keeps the
// shipped pages in LF, so only the submodule copy is normalized.
#[test]
fn main_pages_are_the_upstream_files() {
    for (page, source, _) in PAGES {
        let ours = fs::read(man1_dir().join(format!("{page}.1"))).expect(page);
        let theirs = fs::read_to_string(upstream_dir().join(source))
            .expect(source)
            .replace("\r\n", "\n");
        assert!(
            ours == theirs.as_bytes(),
            "{page}.1 differs from {source}: copy it from the submodule"
        );
    }
}

// Test that each alias page links to its main page, which lists the alias in bold.
#[test]
fn alias_pages_link_to_the_upstream_page() {
    for (page, _, aliases) in PAGES {
        let main = fs::read_to_string(man1_dir().join(format!("{page}.1"))).expect(page);
        for alias in *aliases {
            let link = fs::read_to_string(man1_dir().join(format!("{alias}.1"))).expect(alias);
            assert_eq!(link, format!(".so man1/{page}.1\n"), "{alias}.1");
            let bold = format!(".B {alias}");
            assert!(
                main.lines().any(|line| line == bold),
                "{page}.1 lacks {alias}"
            );
        }
    }
}

// Test that every shipped program has a page of its name and there are no other pages,
// ignoring hidden files such as those that file managers create.
#[test]
fn every_program_has_one_page() {
    let pages: BTreeSet<String> = PAGES
        .iter()
        .flat_map(|(page, _, aliases)| std::iter::once(page).chain(aliases.iter()))
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(pages, shipped_programs());

    let files: BTreeSet<String> = fs::read_dir(man1_dir())
        .expect("read the man page directory")
        .map(|entry| {
            let name = entry.expect("read a man page entry").file_name();
            name.into_string().expect("a man page name in UTF-8")
        })
        .filter(|name| !name.starts_with('.'))
        .collect();
    let expected: BTreeSet<String> = pages.iter().map(|name| format!("{name}.1")).collect();
    assert_eq!(files, expected);
}
