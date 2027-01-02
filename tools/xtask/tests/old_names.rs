//! Kandelo's own names say Kandelo. Programs, the SDK, its variables and the
//! crates had others until program ABI 57, and there are no aliases: a place that
//! still uses an old name would look for something that nothing has. The resolver
//! refuses recipes from elsewhere that do (`src/old_names.rs`).
//!
//! Records keep the names of their time. So do the paths of old plans.
use std::path::Path;
use std::process::Command;

use regex::Regex;

/// Written in parts, so that this file passes.
const SHORT: &str = concat!("w", "pk");
const VARIABLE: &str = concat!("wasm", "_posix_");
const TARGET: &str = concat!("wasm(32|64)-?", "posix");
const CRATE: &str = concat!("wasm-", "posix-(kernel|shared|program-abi|thread-slots)");
/// What Kandelo runs is a computer. Some names called it a machine before
/// host adapter 215, and one before program ABI 57.
const COMPUTER: &str = concat!("(Node|Browser|goto)", "Machine|kernel_", "machine_|host_", "machine_usage|kandelo ", "machine|memgroups/", "machine");

const RECORDS: &[&str] = &[
    "abi/",
    "changelog.d/",
    "CHANGELOG",
    "docs/abi-versioning.md",
    "docs/graphics/",
    "docs/history/",
    "docs/measurements/",
    "docs/plans/",
    "docs/superpowers/",
    // Checksums and certificates can contain any letters.
    "images/rootfs/etc/ssl/",
    "package-lock.json",
];

#[test]
fn no_file_uses_the_names_from_before_program_abi_57() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let listed = Command::new("git").args(["ls-files", "-z"]).current_dir(&root).output().unwrap();
    assert!(listed.status.success(), "git ls-files failed");
    let old = Regex::new(&format!("(?i)(^|[^a-z0-9]|[^a-z0-9](lib|has|d|i)){SHORT}|{VARIABLE}|{TARGET}|{CRATE}")).unwrap();
    let plan = Regex::new(r"docs/plans/[\w.-]+").unwrap();
    let machine = Regex::new(&format!("(?i){COMPUTER}")).unwrap();
    let mut found = Vec::new();
    for path in String::from_utf8(listed.stdout).unwrap().split('\0').filter(|path| !path.is_empty()) {
        if RECORDS.iter().any(|record| path.starts_with(record)) || path.ends_with("/package-lock.json") {
            continue;
        }
        if old.is_match(path) {
            found.push(path.to_owned());
        }
        // Files that are no text, and submodules, cannot be read so.
        let Ok(text) = std::fs::read_to_string(root.join(path)) else { continue };
        for (index, line) in text.lines().enumerate() {
            // The notes there on each host adapter version are records, too.
            let record = path == "crates/shared/src/lib.rs" && line.trim_start().starts_with("///");
            if old.is_match(&plan.replace_all(line, "")) || (machine.is_match(line) && !record) {
                found.push(format!("{path}:{}: {}", index + 1, line.trim().chars().take(120).collect::<String>()));
            }
        }
    }
    assert!(found.is_empty(), "old names, which say `kandelo` or `computer` now:\n{}", found.join("\n"));
}
