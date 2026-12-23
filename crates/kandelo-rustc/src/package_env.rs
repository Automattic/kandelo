//! The build environment of package recipes that compile Rust for Kandelo
//! (`scripts/package-rust-build-env.sh` sources the result):
//!
//!   kandelo-rust-package-env guest-env REPO WORK
//!   kandelo-rust-package-env build-env REPO SRC WORK PATCHES
//!
//! Each prints the shell `export` statements its caller evaluates. PATCHES
//! holds package-local `<crate>-<version>.patch` files; the SDK's crate ports
//! in REPO/sdk/rust/crate-patches apply to every package too
//! ([SDK-WORKAROUND: psm-stack-switch], docs/sdk-workarounds.md). Progress
//! goes to stderr.

use crate::sdk_crates::toml_string;
use crate::sysroot::{copy_tree, remove};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The helper's directories inside the application's source tree. Path
/// dependencies stay below its workspace for reproducible crate identities,
/// and must not become workspace members.
const PRIVATE: [&str; 3] = [".kandelo-rust", ".kandelo-patched-crates", ".kandelo-vendor"];

pub fn main(args: &[String]) -> crate::Result<i32> {
    let mut exports = Exports::default();
    match args {
        [command, repo, work] if command == "guest-env" => {
            guest_env(&mut exports, repo, Path::new(work))?;
        }
        [command, repo, src, work, patches] if command == "build-env" => {
            build_env(&mut exports, repo, Path::new(src), Path::new(work), Path::new(patches))?;
        }
        _ => {
            return Err("usage: kandelo-rust-package-env guest-env REPO WORK\n       \
                        kandelo-rust-package-env build-env REPO SRC WORK PATCHES"
                .into());
        }
    }
    print!("{}", exports.shell());
    Ok(0)
}

/// Variables for the caller, also set here for the commands that follow.
#[derive(Default)]
struct Exports(Vec<(&'static str, String)>);

impl Exports {
    fn set(&mut self, name: &'static str, value: String) {
        // SAFETY: this program runs no other threads.
        unsafe { std::env::set_var(name, &value) };
        self.0.retain(|(existing, _)| *existing != name);
        self.0.push((name, value));
    }

    fn shell(&self) -> String {
        self.0
            .iter()
            .map(|(name, value)| format!("export {name}='{}'\n", value.replace('\'', r"'\''")))
            .collect()
    }
}

/// The compiler flags and private Cargo home of every guest Rust build. A
/// package that builds a second Kandelo std (rustc ships one) runs this
/// alone, before `build-env` writes the Cargo config.
fn guest_env(exports: &mut Exports, repo: &str, work: &Path) -> crate::Result<()> {
    // Apply to std as well as the application. Panic locations and crate
    // metadata otherwise embed the resolver's random work directory, making
    // two builds of one cache key disagree. Encoded flags preserve spaces.
    let mut flags = std::env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    for flag in [
        "--cap-lints=warn".to_owned(),
        format!("--remap-path-prefix={repo}=/kandelo/source"),
        format!("--remap-path-prefix={}=/kandelo/build", work.display()),
    ] {
        if !flags.is_empty() {
            flags.push('\u{1f}');
        }
        flags.push_str(&flag);
    }
    exports.set("CARGO_ENCODED_RUSTFLAGS", flags);
    let home = work.join("guest-cargo-home");
    std::fs::create_dir_all(&home).map_err(|error| format!("creating {}: {error}", home.display()))?;
    exports.set("CARGO_HOME", home.display().to_string());
    Ok(())
}

fn build_env(
    exports: &mut Exports,
    repo: &str,
    src: &Path,
    work: &Path,
    patches: &Path,
) -> crate::Result<()> {
    guest_env(exports, repo, work)?;
    prepare_workspace(&src.join("Cargo.toml"))?;
    let layout = crate::sysroot::ensure(&src.join(".kandelo-rust"))?;
    let fork = &layout.libc_port;
    let version = crate::sdk_crates::crate_version(&fork.join("Cargo.toml"))?;
    exports.set("RUSTC", layout.compiler.display().to_string());
    exports.set("RUST_LIBC_UNSTABLE_MUSL_V1_2_3", "1".into());
    // install_local_binary prepares linked programs under the package's own
    // fork policy, which may need the raw executable; the SDK compiler must
    // not prepare them at link time first.
    exports.set("KANDELO_RUSTC_PREPARE", "0".into());

    let config = Path::new(&std::env::var("CARGO_HOME").unwrap()).join("config.toml");
    let mut text = format!("[patch.crates-io]\nlibc = {{ path = {} }}\n", toml_string(fork));
    write(&config, &text)?;
    cargo(src, &["update", "-p", "libc", "--precise", &version])?;
    // Cargo authenticates every registry crate against the lockfile checksum.
    let vendor = src.join(".kandelo-vendor");
    let vendor_config = Command::new(&layout.cargo)
        .current_dir(src)
        .args(["vendor", "--locked", "--versioned-dirs"])
        .arg(&vendor)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("running cargo vendor: {error}"))?;
    if !vendor_config.status.success() {
        return Err(format!("cargo vendor failed ({})", vendor_config.status));
    }
    exports.set("CARGO_NET_OFFLINE", "true".into());

    let updates = apply_crate_patches(src, &vendor, &layout, patches, &mut text)?;
    text.push_str(&String::from_utf8_lossy(&vendor_config.stdout));
    // Registry dependencies normally receive Cargo's lint cap. A [patch]
    // path override loses it; the --cap-lints flag above keeps newer
    // compiler warnings from failing an old dependency's deny(warnings).
    write(&config, &text)?;
    if !updates.is_empty() {
        let mut args = vec!["update".to_owned(), "--offline".to_owned()];
        args.extend(updates);
        cargo(src, &args.iter().map(String::as_str).collect::<Vec<_>>())?;
    }
    Ok(())
}

fn apply_crate_patches(
    src: &Path,
    vendor: &Path,
    layout: &crate::layout::Layout,
    patches: &Path,
    text: &mut String,
) -> crate::Result<Vec<String>> {
    // SDK-owned crate ports apply to every package whose Cargo.lock selects
    // that exact version. A crate the SDK ports at one version is ported at
    // every locked version: an unported one fails here, not at run time.
    let sdk_patches = patch_files(&layout.crate_patches)?;
    let package_patches = patch_files(patches)?;
    let vendored = vendored_crates(&vendor)?;
    for (crate_name, _) in sdk_patches.iter().map(|(entry, _)| split(entry)) {
        for locked in &vendored {
            let ported = locked
                .strip_prefix(crate_name)
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
            if ported && !sdk_patches.iter().any(|(entry, _)| entry == locked) {
                return Err(format!(
                    "Cargo.lock selects {locked}, which has no Kandelo port in sdk/rust/crate-patches"
                ));
            }
        }
    }
    let patched = src.join(".kandelo-patched-crates");
    std::fs::create_dir_all(&patched).map_err(|error| error.to_string())?;
    let mut applied = Vec::new();
    let mut updates = Vec::new();
    for (sdk, (entry, patch)) in sdk_patches
        .iter()
        .map(|patch| (true, patch))
        .chain(package_patches.iter().map(|patch| (false, patch)))
    {
        if !vendored.contains(entry) {
            if sdk {
                continue;
            }
            return Err(format!("patch {entry} is absent from Cargo.lock"));
        }
        if applied.contains(entry) {
            return Err(format!(
                "{entry} is patched by sdk/rust/crate-patches; remove the package copy"
            ));
        }
        applied.push(entry.clone());
        let destination = patched.join(entry);
        remove(&destination)?;
        copy_tree(&vendor.join(entry), &destination, false)?;
        remove(&destination.join(".cargo-checksum.json"))?;
        let patch_input = std::fs::File::open(patch)
            .map_err(|error| format!("reading {}: {error}", patch.display()))?;
        let status = Command::new("patch")
            .arg("-d")
            .arg(&destination)
            .arg("-p1")
            .stdin(patch_input)
            .stdout(Stdio::null())
            .status()
            .map_err(|error| format!("running patch: {error}"))?;
        if !status.success() {
            return Err(format!("{} does not apply to {entry}", patch.display()));
        }
        // The [patch] key only has to be unique and a valid bare TOML key.
        // Semver build metadata (libgit2-sys 0.18.3+1.9.2) contains '+'.
        let (name, version) = split(entry);
        let key = format!(
            "{}_{}",
            name.replace('-', "_"),
            version.replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "_")
        );
        text.push_str(&format!(
            "{key} = {{ path = {}, package = {} }}\n",
            toml_string(&destination),
            toml_string(Path::new(name))
        ));
        updates.extend(["-p".to_owned(), format!("{name}@{version}")]);
    }
    Ok(updates)
}

/// The `<crate>-<version>` directories `cargo vendor` wrote. A graph with no
/// registry crates (its only one, `libc`, patched to the fork) vendors
/// nothing, and `cargo vendor` then creates no directory.
fn vendored_crates(vendor: &Path) -> crate::Result<Vec<String>> {
    Ok(match std::fs::read_dir(vendor) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result.map_err(|error| format!("reading {}: {error}", vendor.display()))?,
    }
    .flatten()
    .map(|entry| entry.file_name().to_string_lossy().into_owned())
    .collect())
}

/// `<crate>-<version>.patch` files in `directory`, by name: (entry, path).
fn patch_files(directory: &Path) -> crate::Result<Vec<(String, PathBuf)>> {
    let mut patches = match std::fs::read_dir(directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result.map_err(|error| format!("reading {}: {error}", directory.display()))?,
    }
    .flatten()
    .filter_map(|entry| {
        let path = entry.path();
        let name = path.file_name()?.to_str()?.strip_suffix(".patch")?.to_owned();
        Some((name, path))
    })
    .collect::<Vec<_>>();
    patches.sort();
    Ok(patches)
}

/// `<crate>-<version>`: the version follows the last '-'.
fn split(entry: &str) -> (&str, &str) {
    entry.rsplit_once('-').unwrap_or((entry, ""))
}

fn cargo(directory: &Path, args: &[&str]) -> crate::Result<()> {
    let status = Command::new("cargo")
        .current_dir(directory)
        .args(args)
        .status()
        .map_err(|error| format!("running cargo: {error}"))?;
    if !status.success() {
        return Err(format!("cargo {} failed ({status})", args.join(" ")));
    }
    Ok(())
}

fn write(path: &Path, text: &str) -> crate::Result<()> {
    std::fs::write(path, text).map_err(|error| format!("writing {}: {error}", path.display()))
}

/// Keep the helper's directories out of the application's Cargo workspace,
/// preserving every upstream member, exclusion and setting. Excluding only
/// their `/**` contents does not reliably exclude nested path dependencies.
/// An unsupported representation is refused rather than partly rewritten.
fn prepare_workspace(manifest: &Path) -> crate::Result<()> {
    let source = std::fs::read_to_string(manifest)
        .map_err(|error| format!("reading {}: {error}", manifest.display()))?;
    if let Some(updated) = workspace_exclusions(&source)? {
        write(manifest, &updated)?;
    }
    Ok(())
}

fn workspace_exclusions(source: &str) -> crate::Result<Option<String>> {
    let parse = |text: &str| -> crate::Result<toml::Table> {
        text.parse().map_err(|error| format!("Cargo.toml: {error}"))
    };
    let data = parse(source)?;
    let workspace = match data.get("workspace") {
        None => toml::Table::new(),
        Some(toml::Value::Table(table)) => table.clone(),
        Some(_) => return Err("Cargo workspace must be a table".into()),
    };
    let existing = match workspace.get("exclude") {
        None => Vec::new(),
        Some(toml::Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or("Cargo workspace.exclude must be an array of strings")?,
        Some(_) => return Err("Cargo workspace.exclude must be an array of strings".into()),
    };
    let missing = PRIVATE
        .iter()
        .filter(|path| !existing.iter().any(|existing| existing == *path))
        .map(|path| (*path).to_owned())
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(None);
    }
    let quoted = |paths: &[String]| {
        paths
            .iter()
            .map(|path| serde_json::to_string(path).unwrap())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let all = missing.iter().chain(&existing).cloned().collect::<Vec<_>>();
    // Line starts, so a section is the text up to the next table header.
    let lines = line_spans(source);
    let header = lines.iter().position(|&(start, end)| {
        let line = source[start..end].trim_start_matches([' ', '\t']);
        line.strip_prefix("[workspace]")
            .is_some_and(|rest| matches!(rest.trim_start_matches([' ', '\t']).chars().next(), None | Some('#')))
    });
    let updated = match header {
        None => format!("{source}\n[workspace]\nexclude = [{}]\n", quoted(&all)),
        Some(header) => {
            let start = lines[header].1;
            let section = &lines[header + 1..];
            let end = section
                .iter()
                .find(|&&(line_start, line_end)| {
                    source[line_start..line_end].trim_start_matches([' ', '\t']).starts_with('[')
                })
                .map_or(source.len(), |&(line_start, _)| line_start);
            if workspace.contains_key("exclude") {
                let array = section
                    .iter()
                    .take_while(|&&(line_start, _)| line_start < end)
                    .find_map(|&(line_start, line_end)| {
                        let line = &source[line_start..line_end];
                        let trimmed = line.trim_start_matches([' ', '\t']);
                        let rest = ["exclude", "\"exclude\"", "'exclude'"]
                            .iter()
                            .find_map(|key| trimmed.strip_prefix(key))?;
                        let rest = rest.trim_start_matches([' ', '\t']).strip_prefix('=')?;
                        let rest = rest.trim_start_matches([' ', '\t']).strip_prefix('[')?;
                        Some(line_end - rest.len())
                    })
                    .ok_or("Cannot locate Cargo workspace.exclude array")?;
                format!("{}{}, {}", &source[..array], quoted(&missing), &source[array..])
            } else {
                format!("{}\nexclude = [{}]{}", &source[..start], quoted(&missing), &source[start..])
            }
        }
    };
    // Validate before writing: every upstream workspace setting survives.
    let mut expected = workspace;
    expected.insert(
        "exclude".into(),
        toml::Value::Array(all.into_iter().map(toml::Value::String).collect()),
    );
    if parse(&updated)?.get("workspace") != Some(&toml::Value::Table(expected)) {
        return Err("Cargo workspace settings changed while adding private exclusions".into());
    }
    Ok(Some(updated))
}

/// (start, end) of each line's text, without its newline.
fn line_spans(source: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    for (index, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            spans.push((start, index));
            start = index + 1;
        }
    }
    if start < source.len() {
        spans.push((start, source.len()));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let index = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "kandelo-package-env-{}-{index}",
                    std::process::id()
                ));
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("creating {}: {error}", path.display()),
                }
            }
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn workspace_exclusions_keep_upstream_settings() {
        let private = r#"".kandelo-rust", ".kandelo-patched-crates", ".kandelo-vendor""#;
        assert_eq!(
            workspace_exclusions("[package]\nname = \"a\"\n").unwrap().unwrap(),
            format!("[package]\nname = \"a\"\n\n[workspace]\nexclude = [{private}]\n")
        );
        assert_eq!(
            workspace_exclusions("[workspace] # top\nmembers = [\"x\"]\n[profile.release]\nlto = true\n")
                .unwrap()
                .unwrap(),
            format!("[workspace] # top\nexclude = [{private}]\nmembers = [\"x\"]\n[profile.release]\nlto = true\n")
        );
        assert_eq!(
            workspace_exclusions("[workspace]\n  exclude = [ \"old\"]\n").unwrap().unwrap(),
            format!("[workspace]\n  exclude = [{private},  \"old\"]\n")
        );
        let done = format!("[workspace]\nexclude = [{private}]\n");
        assert_eq!(workspace_exclusions(&done).unwrap(), None);
        assert!(workspace_exclusions("workspace = 1\n").is_err());
        assert!(workspace_exclusions("[workspace]\nexclude = [1]\n").is_err());
        // A representation the line scan cannot edit is refused.
        assert!(workspace_exclusions("[workspace.metadata]\nx = 1\n[workspace]\nexclude = []\n").is_ok());
        assert!(workspace_exclusions("workspace.exclude = [\"old\"]\n").is_err());
    }

    fn assert_private_dependencies_stay_outside_workspace(workspace: &str, members: &[&str]) {
        let fixture = Fixture::new();
        let root = fixture.path();
        let packages = [
            ("", "main"),
            ("public", "public"),
            (".kandelo-rust/sysroot/libc-kandelo", "private-libc"),
            (".kandelo-patched-crates/hidden", "private-patch"),
            (".kandelo-vendor/hidden", "private-vendor"),
        ];
        for (relative, name) in packages {
            let directory = root.join(relative);
            std::fs::create_dir_all(directory.join("src")).unwrap();
            std::fs::write(directory.join("src/lib.rs"), "").unwrap();
            let mut manifest =
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
            if relative.is_empty() {
                manifest.push_str(concat!(
                    "[dependencies]\n",
                    "private-libc = { path = \".kandelo-rust/sysroot/libc-kandelo\" }\n",
                    "private-patch = { path = \".kandelo-patched-crates/hidden\" }\n",
                    "private-vendor = { path = \".kandelo-vendor/hidden\" }\n",
                ));
                manifest.push_str(workspace);
            }
            std::fs::write(directory.join("Cargo.toml"), manifest).unwrap();
        }
        let manifest = root.join("Cargo.toml");
        prepare_workspace(&manifest).unwrap();
        let first = std::fs::read_to_string(&manifest).unwrap();
        prepare_workspace(&manifest).unwrap();
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), first);
        if workspace.contains("# Keep this existing glob") {
            assert!(first.contains("# Keep this existing glob"));
        }

        // Cargo decides membership. Private crates must still resolve as dependencies.
        let metadata = Command::new(env!("CARGO"))
            .args(["metadata", "--offline", "--format-version", "1"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            metadata.status.success(),
            "{}",
            String::from_utf8_lossy(&metadata.stderr)
        );
        let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
        let resolved = metadata["packages"].as_array().unwrap();
        let workspace_ids = metadata["workspace_members"].as_array().unwrap();
        let workspace_members: BTreeSet<_> = resolved
            .iter()
            .filter(|package| workspace_ids.contains(&package["id"]))
            .map(|package| package["name"].as_str().unwrap())
            .collect();
        assert_eq!(workspace_members, members.iter().copied().collect());
        let private: BTreeSet<_> = resolved
            .iter()
            .map(|package| package["name"].as_str().unwrap())
            .filter(|name| name.starts_with("private-"))
            .collect();
        assert_eq!(
            private,
            BTreeSet::from(["private-libc", "private-patch", "private-vendor"])
        );
    }

    #[test]
    fn standalone_package_excludes_private_dependencies() {
        assert_private_dependencies_stay_outside_workspace("", &["main"]);
    }

    #[test]
    fn workspace_preserves_members_and_multiline_exclusions() {
        assert_private_dependencies_stay_outside_workspace(
            "[workspace]\nmembers = [\"public\"]\nexclude = [\n # Keep this existing glob\n \"vendor/[abc]/**\",\n]\nresolver = \"2\"\n",
            &["main", "public"],
        );
    }

    #[test]
    fn inherited_workspace_excludes_private_dependencies() {
        assert_private_dependencies_stay_outside_workspace(
            "[workspace.package]\nlicense = \"MIT\"\n",
            &["main"],
        );
    }

    fn apply_fixture_patches(
        root: &Path,
        vendored: &[&str],
        package_patches: &[&str],
        sdk_patches: &[&str],
    ) -> crate::Result<(toml::Table, Vec<String>)> {
        let vendor = root.join(".kandelo-vendor");
        let sdk = root.join("sdk-patches");
        let package = root.join("package-patches");
        for entry in vendored {
            let source = vendor.join(entry).join("src");
            std::fs::create_dir_all(&source).unwrap();
            std::fs::write(source.join("lib.rs"), "original\n").unwrap();
        }
        for (directory, entries) in [(&sdk, sdk_patches), (&package, package_patches)] {
            std::fs::create_dir_all(directory).unwrap();
            for entry in entries {
                std::fs::write(
                    directory.join(format!("{entry}.patch")),
                    "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-original\n+patched\n",
                )
                .unwrap();
            }
        }
        let mut config = String::from("[patch.crates-io]\nlibc = { path = \"libc-kandelo\" }\n");
        let layout = crate::layout::Layout {
            crate_patches: sdk,
            ..crate::layout::Layout::installed()
        };
        let updates = apply_crate_patches(root, &vendor, &layout, &package, &mut config)?;
        Ok((config.parse().unwrap(), updates))
    }

    #[test]
    fn patch_keys_are_bare_toml_keys_and_updates_use_exact_versions() {
        let fixture = Fixture::new();
        let root = fixture.path();
        let entries = ["tar-0.4.45", "libgit2-sys-0.18.3+1.9.2"];
        let (config, updates) = apply_fixture_patches(root, &entries, &entries, &[]).unwrap();
        let patches = config["patch"]["crates-io"].as_table().unwrap();
        assert_eq!(
            patches.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            BTreeSet::from(["libc", "libgit2_sys_0_18_3_1_9_2", "tar_0_4_45",])
        );
        for (key, name, entry) in [
            ("tar_0_4_45", "tar", "tar-0.4.45"),
            (
                "libgit2_sys_0_18_3_1_9_2",
                "libgit2-sys",
                "libgit2-sys-0.18.3+1.9.2",
            ),
        ] {
            let patch = patches[key].as_table().unwrap();
            assert_eq!(patch["package"].as_str(), Some(name));
            let path = root.join(".kandelo-patched-crates").join(entry);
            assert_eq!(patch["path"].as_str(), path.to_str());
        }
        assert_eq!(
            updates,
            ["-p", "libgit2-sys@0.18.3+1.9.2", "-p", "tar@0.4.45"]
        );
    }

    #[test]
    fn sdk_ports_only_the_locked_version() {
        let fixture = Fixture::new();
        let root = fixture.path();
        let (config, _) = apply_fixture_patches(
            root,
            &["psm-0.1.32", "psm-sys-9.0.0", "tar-0.4.45"],
            &["tar-0.4.45"],
            &["psm-0.1.26", "psm-0.1.32"],
        )
        .unwrap();
        let patches = config["patch"]["crates-io"].as_table().unwrap();
        assert_eq!(
            patches.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            BTreeSet::from(["libc", "psm_0_1_32", "tar_0_4_45",])
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".kandelo-patched-crates/psm-0.1.32/src/lib.rs"))
                .unwrap(),
            "patched\n"
        );
    }

    #[test]
    fn rejects_unported_locked_version_of_sdk_crate() {
        let fixture = Fixture::new();
        let error = apply_fixture_patches(
            fixture.path(),
            &["psm-0.1.32", "psm-0.1.40"],
            &[],
            &["psm-0.1.32"],
        )
        .unwrap_err();
        assert!(error.contains("Cargo.lock selects psm-0.1.40, which has no Kandelo port"));
    }

    #[test]
    fn rejects_package_patch_that_duplicates_sdk_port() {
        let fixture = Fixture::new();
        let psm = ["psm-0.1.32"];
        let error = apply_fixture_patches(fixture.path(), &psm, &psm, &psm).unwrap_err();
        assert!(error.contains("psm-0.1.32 is patched by sdk/rust/crate-patches"));
    }

    #[test]
    fn a_graph_with_no_registry_crates_vendors_none() {
        let dir = std::env::temp_dir().join(format!("kandelo-vendor-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(vendored_crates(&dir.join(".kandelo-vendor")).unwrap(), Vec::<String>::new());
        std::fs::create_dir_all(dir.join(".kandelo-vendor/memchr-2.7.4")).unwrap();
        assert_eq!(vendored_crates(&dir.join(".kandelo-vendor")).unwrap(), vec!["memchr-2.7.4".to_owned()]);
        std::fs::write(dir.join("file"), "").unwrap();
        assert!(vendored_crates(&dir.join("file")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exports_quote_for_the_shell() {
        let mut exports = Exports::default();
        exports.0.push(("A", "it's a b".into()));
        assert_eq!(exports.shell(), "export A='it'\\''s a b'\n");
    }
}
