//! docs/sdk-workarounds.md lists every workaround the SDK provides. This
//! test compares the page with the tags in the SDK's sources, so neither a
//! new workaround nor a removed one can leave the list wrong.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Where the SDK's own sources live. Package recipes and hosts have
/// workarounds too, which the page leaves to them.
const SDK_SOURCES: &[&str] = &[
    "sdk",
    "libc/glue",
    "libc/musl-overlay",
    "crates/kandelo-cc/src",
    "crates/kandelo-rustc/src",
    "crates/fork-instrument/src",
    "scripts/build-musl.sh",
];

/// Installed or built files, not sources.
const SKIPPED: &[&str] = &["node_modules", ".build", "target"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn tags(path: &Path, prefix: &str, found: &mut BTreeSet<String>) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if SKIPPED.contains(&name.as_ref()) || path.is_symlink() {
        return;
    }
    if path.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            tags(&entry.unwrap().path(), prefix, found);
        }
        return;
    }
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    for rest in String::from_utf8_lossy(&bytes).split(prefix).skip(1) {
        found.insert(rest.split(']').next().unwrap().to_string());
    }
}

/// The names in `[<kind>-WORKAROUND: <name>]` tags. The registry's own check
/// reads this file too, so the tag is not written out here.
fn tagged(kind: &str) -> BTreeSet<String> {
    let prefix = format!("[{kind}-WORKAROUND: ");
    let mut found = BTreeSet::new();
    for source in SDK_SOURCES {
        tags(&repo().join(source), &prefix, &mut found);
    }
    found
}

fn page() -> String {
    std::fs::read_to_string(repo().join("docs/sdk-workarounds.md")).unwrap()
}

/// The names between `before` and `after` on the lines that start with
/// `before`.
fn listed(page: &str, before: &str, after: &str) -> BTreeSet<String> {
    page.lines()
        .filter_map(|line| line.strip_prefix(before)?.split_once(after))
        .map(|(name, _)| name.to_string())
        .collect()
}

#[test]
fn the_page_lists_every_sdk_workaround() {
    let tags = tagged("SDK");
    assert!(!tags.is_empty());
    let page = page();
    assert_eq!(listed(&page, "### `", "`"), tags, "sections and tags");
    assert_eq!(listed(&page, "| [`", "`](#"), tags, "table and tags");
}

#[test]
fn the_page_lists_every_compiler_and_engine_bug_the_sdk_avoids() {
    let tags = tagged("RUNTIME");
    assert!(!tags.is_empty());
    assert_eq!(
        listed(&page(), "| [`", "`](../tests/runtime-workarounds/"),
        tags
    );
}
