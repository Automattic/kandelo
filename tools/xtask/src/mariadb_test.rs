//! `xtask mariadb-test`: prepare MariaDB's mysql-test suite for Kandelo.
//!
//! - `stage <dest> curated|all <bootstrap-dir>` stages the mysql-test tree
//!   `images/vfs/scripts/build-mariadb-test-vfs-image.sh` composes into
//!   `mariadb-test.kandelo-disk`: the curated or every `main/` test with the
//!   fixtures the image manifest mounts, and the bootstrap SQL fixtures.
//! - `curated-names` prints the curated test names, one per line, in the
//!   order the image manifest's `#curated` section lists them.
//! - `stage-stock <mysql-test-dir> <dest> [--patch <patch>]...` copies a
//!   mysql-test tree for the stock mysql-test-run runners with the portable
//!   assertions, applies the patches in order with `git apply`, then points
//!   mysqldump's unknown-host check at a reserved name.
//! - `stage-results <mysql-test-dir> <dest>` writes every `main/*.result`
//!   as the direct runners compare it to `<dest>/main/`.
//!
//! The stage reads the tree a local MariaDB build leaves at
//! `packages/registry/mariadb/mariadb-install/mysql-test` when it exists,
//! else the pinned source's `mysql-test`. The bootstrap fixtures always come
//! from the pinned source. Neither tree is modified.

mod fixtures;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use fixtures::{HOSTNAME_DEPENDENT_EXPLAIN_PLANS, read_portable_main_test_source, read_regular, read_test_result};

const USAGE: &str = "usage: xtask mariadb-test stage <dest> curated|all <bootstrap-dir>\n       \
                     xtask mariadb-test curated-names\n       \
                     xtask mariadb-test stage-stock <mysql-test-dir> <dest> [--patch <patch>]...\n       \
                     xtask mariadb-test stage-results <mysql-test-dir> <dest>";
const MANIFEST: &str = "images/vfs/manifests/products/mariadb-test.kandelo-manifest";
const BOOTSTRAP_FIXTURES: [&str; 2] = ["mysql_test_data_timezone.sql", "mysql_test_db.sql"];

pub fn run(args: Vec<String>) -> Result<(), String> {
    let mut args = args.into_iter();
    let command = args.next();
    let rest: Vec<String> = args.collect();
    match command.as_deref() {
        Some("stage") => {
            let [destination, mode, bootstrap] = rest.as_slice() else { return Err(USAGE.into()) };
            let include_all = match mode.as_str() {
                "curated" => false,
                "all" => true,
                _ => return Err(USAGE.into()),
            };
            run_stage(Path::new(destination), include_all, Path::new(bootstrap))
        }
        Some("curated-names") if rest.is_empty() => {
            let names = curated_test_names(&TestLayout::read()?)?;
            crate::vfs_image_describe::print_stdout(&names.iter().map(|name| format!("{name}\n")).collect::<String>())
        }
        Some("stage-stock") => {
            let mut paths = Vec::new();
            let mut patches = Vec::new();
            let mut it = rest.into_iter();
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--patch" => patches.push(PathBuf::from(it.next().ok_or(USAGE)?)),
                    _ if arg.starts_with('-') => return Err(format!("unknown option {arg}\n{USAGE}")),
                    _ => paths.push(PathBuf::from(arg)),
                }
            }
            let [source, destination] = paths.as_slice() else { return Err(USAGE.into()) };
            stage_stock_sources(source, destination, &patches)
        }
        Some("stage-results") => {
            let [source, destination] = rest.as_slice() else { return Err(USAGE.into()) };
            stage_test_results(Path::new(source), Path::new(destination))
        }
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn run_stage(destination: &Path, include_all: bool, bootstrap: &Path) -> Result<(), String> {
    let repo = crate::repo_root();
    let layout = TestLayout::read()?;
    let pinned = crate::package_source::tree("mariadb", None)?;
    let installed = repo.join("packages/registry/mariadb/mariadb-install/mysql-test");
    let suite = if installed.exists() { installed } else { pinned.join("mysql-test") };
    let selection = if include_all { Selection::All } else { Selection::Curated(curated_test_names(&layout)?) };
    let count = stage_test_sources(&layout, &suite, destination, &selection)?;
    create_dirs(bootstrap)?;
    for name in BOOTSTRAP_FIXTURES {
        write(&bootstrap.join(name), read_regular(&pinned.join("scripts").join(name))?)?;
    }
    println!("Staged {count} MariaDB .test fixtures");
    Ok(())
}

fn write(path: &Path, contents: impl AsRef<[u8]>) -> Result<(), String> {
    fs::write(path, contents).map_err(|e| format!("write {}: {e}", path.display()))
}

fn create_dirs(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create {}: {e}", path.display()))
}

/// The entry names of `dir`, sorted bytewise, so directory order never
/// affects the result.
fn sorted_names(dir: &Path) -> Result<Vec<OsString>, String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
        names.push(entry.map_err(|e| format!("read {}: {e}", dir.display()))?.file_name());
    }
    names.sort();
    Ok(names)
}

// ---------------------------------------------------------------------------
// The image manifest's test layout
// ---------------------------------------------------------------------------

/// A staged fixture the image manifest mounts from the mysql-test tree.
#[derive(Debug)]
struct Mount {
    /// The guest path.
    path: String,
    /// The path inside the mysql-test tree.
    source: String,
    is_dir: bool,
}

/// The mysql-test mounts of `mariadb-test.kandelo-manifest`: the test
/// directory (`id=tests` in `#all`) and the fixtures `#fixtures` adds.
#[derive(Debug)]
struct TestLayout {
    tests: Mount,
    fixtures: Vec<Mount>,
}

fn manifest_entries(section: &str) -> Result<Vec<Value>, String> {
    let manifest = crate::repo_root().join(MANIFEST);
    let manifest = manifest.to_str().ok_or_else(|| format!("{} is not UTF-8", manifest.display()))?;
    let mut report = crate::vfs_image_build::entries::report(manifest, Some(section))?;
    match report["entries"].take() {
        Value::Array(entries) => Ok(entries),
        _ => Err(format!("{manifest}#{section}: no entries")),
    }
}

fn text_field<'a>(entry: &'a Value, name: &str) -> Option<&'a str> {
    entry[name].as_str()
}

impl TestLayout {
    fn read() -> Result<Self, String> {
        let mut mounts = Vec::new();
        let mut tests = None;
        for entry in manifest_entries("all")?.into_iter().chain(manifest_entries("fixtures")?) {
            let node_type = text_field(&entry, "type");
            let source = text_field(&entry, "artifactSrc").filter(|source| !source.is_empty());
            let (true, Some("d" | "f"), Some(source)) = (text_field(&entry, "kind") == Some("node"), node_type, source)
            else {
                return Err("MariaDB test manifest needs staged fixture files or directories".into());
            };
            let mount = Mount {
                path: text_field(&entry, "path").unwrap_or_default().to_owned(),
                source: source.to_owned(),
                is_dir: node_type == Some("d"),
            };
            if tests.is_none() && mount.is_dir && text_field(&entry, "id") == Some("tests") {
                tests = Some(mount);
            } else {
                mounts.push(mount);
            }
        }
        let tests = tests.ok_or("MariaDB test manifest is missing the test mount")?;
        Ok(Self { tests, fixtures: mounts })
    }
}

/// The curated test names, in the order of the manifest's `#curated`
/// section. Each must be a `main/` test the image installs at its upstream
/// path with the default owner and mode.
fn curated_test_names(layout: &TestLayout) -> Result<Vec<String>, String> {
    let test_source = &layout.tests.source;
    let test_root = &layout.tests.path;
    let mut names = Vec::new();
    for entry in manifest_entries("curated")? {
        let path = text_field(&entry, "path").unwrap_or_default();
        let name = (text_field(&entry, "kind") == Some("node") && text_field(&entry, "type") == Some("f"))
            .then(|| text_field(&entry, "artifactSrc"))
            .flatten()
            .and_then(|source| source.strip_prefix(test_source.as_str())?.strip_prefix('/'))
            .ok_or("MariaDB curated test manifest needs staged test files")?;
        let stem = name.strip_suffix(".test").filter(|stem| {
            !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        });
        let owned = entry["mode"].as_u64() == Some(0o644) && entry["uid"].as_u64() == Some(0) && entry["gid"].as_u64() == Some(0);
        match stem {
            Some(stem) if path == format!("{test_root}/{name}") && owned => names.push(stem.to_owned()),
            _ => return Err(format!("Invalid MariaDB curated test declaration: {path}")),
        }
    }
    Ok(names)
}

// ---------------------------------------------------------------------------
// Image staging
// ---------------------------------------------------------------------------

/// Which `main/` tests the image carries.
#[derive(Debug)]
enum Selection {
    /// These tests, by name.
    Curated(Vec<String>),
    /// Every `main/*.test`, with the `.inc` and `.sql` files beside them that
    /// tests source by paths relative to their script.
    All,
}

/// Stage the declared MariaDB test closure without best-effort omissions.
/// Returns the number of tests staged.
///
/// The upstream source is pinned, so a missing curated test or fixture tree
/// is a broken build input rather than an optional feature. Any host read,
/// source type or write failure aborts the artifact build.
fn stage_test_sources(
    layout: &TestLayout,
    mysql_test: &Path,
    destination: &Path,
    selection: &Selection,
) -> Result<usize, String> {
    let main_dir = mysql_test.join(&layout.tests.source);
    let (tests, siblings): (Vec<OsString>, Vec<OsString>) = match selection {
        Selection::Curated(names) => (names.iter().map(|name| format!("{name}.test").into()).collect(), Vec::new()),
        Selection::All => {
            let names = sorted_names(&main_dir)?;
            let with_suffix = |suffixes: &[&str]| -> Vec<OsString> {
                names
                    .iter()
                    .filter(|name| suffixes.iter().any(|suffix| name.as_encoded_bytes().ends_with(suffix.as_bytes())))
                    .cloned()
                    .collect()
            };
            (with_suffix(&[".test"]), with_suffix(&[".inc", ".sql"]))
        }
    };
    if tests.is_empty() {
        return Err(format!("No MariaDB test sources were selected from {}", main_dir.display()));
    }
    if tests.iter().collect::<BTreeSet<_>>().len() != tests.len() {
        return Err("MariaDB test source selection contains duplicate entries".into());
    }

    let staged_tests = destination.join(&layout.tests.source);
    create_dirs(&staged_tests)?;
    for name in tests.iter().chain(&siblings) {
        let mut source = read_portable_main_test_source(&main_dir.join(name))?;
        if name == "bad_frm_crash_5029.test" {
            source = fixtures::adjust_legacy_innodb_fixture(&source)?;
        }
        write(&staged_tests.join(name), source)?;
    }

    for mount in &layout.fixtures {
        let source = mysql_test.join(&mount.source);
        let target = destination.join(&mount.source);
        if !mount.is_dir {
            create_dirs(target.parent().unwrap_or(destination))?;
            write(&target, read_regular(&source)?)?;
        } else if copy_fixture_tree(&source, &target)? == 0 {
            return Err(format!("Required MariaDB test fixture tree is empty: {}", source.display()));
        }
    }
    stage_stat_table_settings(mysql_test, destination)?;
    let include = destination.join("include");
    // Direct runners boot one supervised server. Delegate cases that use the
    // upstream restart protocol to the stock suite instead of killing that
    // server.
    for name in ["kill_mysqld.inc", "shutdown_mysqld.inc", "start_mysqld.inc"] {
        fixtures::prepend_line(&include.join(name), "--skip Requires mysql-test-run server supervision")?;
    }
    // Stock MTR recognizes have_debug.inc in suite.pm before running the
    // case. A direct mysqltest invocation needs the same guard inside the
    // fixture.
    fixtures::append_mysqltest_include(
        &include.join("have_debug.inc"),
        &[
            "if (`SELECT COUNT(*) = 0 FROM information_schema.GLOBAL_VARIABLES WHERE VARIABLE_NAME = 'DEBUG_DBUG'`)",
            "{",
            "  --skip Requires debug build",
            "}",
        ],
    )?;
    Ok(tests.len())
}

/// Copy a fixture tree of directories and regular files. Returns the number
/// of files copied.
fn copy_fixture_tree(source: &Path, destination: &Path) -> Result<usize, String> {
    let metadata = fs::symlink_metadata(source).map_err(|e| format!("stat {}: {e}", source.display()))?;
    if !metadata.is_dir() {
        return Err(format!("Invalid MariaDB test fixture tree: {}", source.display()));
    }
    create_dirs(destination)?;
    let mut files = 0;
    for name in sorted_names(source)? {
        let from = source.join(&name);
        let to = destination.join(&name);
        let file_type = fs::symlink_metadata(&from).map_err(|e| format!("stat {}: {e}", from.display()))?.file_type();
        if file_type.is_dir() {
            files += copy_fixture_tree(&from, &to)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to).map_err(|e| format!("copy {} to {}: {e}", from.display(), to.display()))?;
            files += 1;
        } else {
            return Err(format!("MariaDB test fixture entry is not a regular file: {}", from.display()));
        }
    }
    Ok(files)
}

/// MTR applies an include's companion .opt before launching the server. The
/// image runners reuse a server, so set the dynamic option on both the
/// server and the current mysqltest connection after the upstream capability
/// check, and give the runners' reset the configured default.
fn stage_stat_table_settings(mysql_test: &Path, destination: &Path) -> Result<(), String> {
    let include_source = mysql_test.join("include");
    let include_destination = destination.join("include");
    let read_text = |name: &str| {
        let path = include_source.join(name);
        fs::read(&path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .map_err(|e| format!("read {}: {e}", path.display()))
    };
    let options = read_text("have_stat_tables.opt")?;
    let test_mode = fixtures::stat_tables_option(&options)
        .ok_or("MariaDB have_stat_tables.opt needs a single use-stat-tables option")?;
    let server_config = read_text("default_mysqld.cnf")?;
    let [default_mode] = fixtures::configured_stat_tables_modes(&server_config)[..] else {
        return Err("MariaDB default_mysqld.cnf needs a single use_stat_tables setting".into());
    };

    let global = format!("SET GLOBAL use_stat_tables = '{test_mode}';");
    let session = format!("SET SESSION use_stat_tables = '{test_mode}';");
    fixtures::append_mysqltest_include(
        &include_destination.join("have_stat_tables.inc"),
        &[
            "--let $kandelo_stat_tables_query_log = $ENABLED_QUERY_LOG",
            "--disable_query_log",
            &global,
            &session,
            "if ($kandelo_stat_tables_query_log)",
            "{",
            "  --enable_query_log",
            "}",
        ],
    )?;
    write(
        &include_destination.join("kandelo-reset-stat-tables.inc"),
        format!("SET GLOBAL use_stat_tables = '{default_mode}';\n"),
    )
}

// ---------------------------------------------------------------------------
// Runner inputs
// ---------------------------------------------------------------------------

/// Copy `mysql_test` for the stock mysql-test-run runners. MTR supplies its
/// own service lifecycle, capabilities and server options, so overlay only
/// the portable assertions shared with the image runners. Then apply
/// `patches` in order and make mysqldump's unknown-host check deterministic.
fn stage_stock_sources(mysql_test: &Path, destination: &Path, patches: &[PathBuf]) -> Result<(), String> {
    copy_tree(mysql_test, destination)?;
    let names = ["mysql", "mysqldump-no-binlog"].into_iter().chain(HOSTNAME_DEPENDENT_EXPLAIN_PLANS.iter().map(|plan| plan.test));
    for name in names {
        let test = Path::new("main").join(format!("{name}.test"));
        let result = Path::new("main").join(format!("{name}.result"));
        write(&destination.join(&test), read_portable_main_test_source(&mysql_test.join(&test))?)?;
        write(&destination.join(&result), read_test_result(&mysql_test.join(&result))?)?;
    }
    if !patches.is_empty() {
        let patches = patches
            .iter()
            .map(|patch| std::path::absolute(patch).map_err(|e| format!("resolve {}: {e}", patch.display())))
            .collect::<Result<Vec<_>, _>>()?;
        let destination = std::path::absolute(destination).map_err(|e| format!("resolve {}: {e}", destination.display()))?;
        // The copy is not a repository: keep git from finding one above it.
        let ceiling = destination.parent().unwrap_or(&destination);
        let status = Command::new("git")
            .args(["apply", "--whitespace=nowarn"])
            .args(&patches)
            .current_dir(&destination)
            .env("GIT_CEILING_DIRECTORIES", ceiling)
            .status()
            .map_err(|e| format!("run git apply: {e}"))?;
        if !status.success() {
            return Err(format!("git apply of the MariaDB stock fixture patches failed ({status})"));
        }
    }
    let dump = destination.join("main/mysqldump.test");
    let source = fs::read(&dump).map_err(|e| format!("read {}: {e}", dump.display()))?;
    write(&dump, fixtures::use_deterministic_dump_dns_fixture(&source)?)
}

/// Copy a tree with its modes, recreating symlinks as they are. A symlinked
/// root is followed, so later writes never reach the source.
fn copy_tree(source: &Path, destination: &Path) -> Result<(), String> {
    let metadata = fs::metadata(source).map_err(|e| format!("stat {}: {e}", source.display()))?;
    if !metadata.is_dir() {
        return Err(format!("{} is not a directory", source.display()));
    }
    create_dirs(destination)?;
    copy_tree_contents(source, destination)?;
    set_mode(destination, &metadata)
}

fn copy_tree_contents(source: &Path, destination: &Path) -> Result<(), String> {
    for name in sorted_names(source)? {
        let from = source.join(&name);
        let to = destination.join(&name);
        let metadata = fs::symlink_metadata(&from).map_err(|e| format!("stat {}: {e}", from.display()))?;
        let file_type = metadata.file_type();
        if file_type.is_dir() {
            fs::create_dir(&to).map_err(|e| format!("create {}: {e}", to.display()))?;
            copy_tree_contents(&from, &to)?;
            set_mode(&to, &metadata)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to).map_err(|e| format!("copy {} to {}: {e}", from.display(), to.display()))?;
        } else if file_type.is_symlink() {
            let target = fs::read_link(&from).map_err(|e| format!("readlink {}: {e}", from.display()))?;
            std::os::unix::fs::symlink(&target, &to).map_err(|e| format!("symlink {}: {e}", to.display()))?;
        } else {
            return Err(format!("cannot copy {}: not a file, directory or symlink", from.display()));
        }
    }
    Ok(())
}

fn set_mode(path: &Path, metadata: &fs::Metadata) -> Result<(), String> {
    let mode = metadata.permissions().mode() & 0o7777;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| format!("chmod {}: {e}", path.display()))
}

/// Write each `main/*.result` of `mysql_test` as the direct runners compare
/// it ([`fixtures::read_test_result`]) to `<destination>/main/`.
fn stage_test_results(mysql_test: &Path, destination: &Path) -> Result<(), String> {
    let main_dir = mysql_test.join("main");
    let staged = destination.join("main");
    create_dirs(&staged)?;
    for name in sorted_names(&main_dir)? {
        if name.as_encoded_bytes().ends_with(b".result") {
            write(&staged.join(&name), read_test_result(&main_dir.join(&name))?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
