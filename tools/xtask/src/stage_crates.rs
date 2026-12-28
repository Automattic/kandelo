//! `xtask stage-crates <repository> <crate> <directory> [--default-profile]`: copy
//! a crate and the workspace crates that it is built from into a workspace of their own.
//!
//! A package recipe that compiles one of our crates for Kandelo builds it there,
//! because the other members of the repository's workspace are for other
//! platforms. The recipe names no other crate: the list comes from Cargo's
//! metadata, as the inputs do that `cargo:<crate>` stands for in its
//! `build.toml`. Written by hand, four such lists missed a new dependency, and
//! the packages stopped building.
//!
//! The workspace has the repository's lock file, the package fields that its
//! members inherit, and its release profile unless `--default-profile` is given.
//! Dev-dependencies stay behind: they are for the crates' tests, and can name
//! crates that are not copied.

use std::fs;
use std::path::Path;

use crate::cargo_closure::cargo_closure_crates;

pub fn run(args: &[String]) -> Result<(), String> {
    let (paths, options): (Vec<&String>, Vec<&String>) = args.iter().partition(|arg| !arg.starts_with("--"));
    match (&paths[..], &options[..]) {
        ([root, name, target], options) if options.iter().all(|option| *option == "--default-profile") => {
            stage(Path::new(root), name, Path::new(target), options.is_empty())
        }
        _ => Err("usage: xtask stage-crates <repository> <crate> <directory> [--default-profile]".into()),
    }
}

fn stage(root: &Path, name: &str, target: &Path, release_profile: bool) -> Result<(), String> {
    let crates = cargo_closure_crates(root, name)?;
    for directory in &crates {
        let to = target.join(directory);
        copy(&root.join(directory), &to)?;
        let manifest = to.join("Cargo.toml");
        write(&manifest, &without_dev_dependencies(&read(&manifest)?))?;
    }
    let lock = root.join("Cargo.lock");
    fs::copy(&lock, target.join("Cargo.lock")).map_err(|error| format!("copy {}: {error}", lock.display()))?;
    let workspace = read(&root.join("Cargo.toml"))?;
    let mut manifest = String::from(
        "[workspace]\nresolver = \"2\"\n\
         # What the build environment of a package puts here.\n\
         exclude = [\".kandelo-rust\", \".kandelo-patched-crates\", \".kandelo-vendor\"]\nmembers = [\n",
    );
    for directory in &crates {
        manifest.push_str(&format!("    \"{directory}\",\n"));
    }
    manifest.push_str("]\n\n");
    manifest.push_str(&table(&workspace, "workspace.package")?);
    if release_profile {
        manifest.push_str(&table(&workspace, "profile.release")?);
    }
    write(&target.join("Cargo.toml"), &manifest)
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("read {}: {error}", path.display()))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(|error| format!("write {}: {error}", path.display()))
}

/// Copy a crate, without what Cargo built in it.
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    let fail = |error: std::io::Error| format!("copy {}: {error}", from.display());
    fs::create_dir_all(to).map_err(fail)?;
    for entry in fs::read_dir(from).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() {
            if entry.file_name() != "target" {
                copy(&path, &target)?;
            }
        } else {
            fs::copy(&path, &target).map_err(fail)?;
        }
    }
    Ok(())
}

/// The lines of a manifest in tables that `keep`, by their names.
fn tables(manifest: &str, keep: impl Fn(&str) -> bool) -> String {
    let mut kept = keep("");
    let mut out = String::new();
    for line in manifest.lines() {
        if let Some(name) = line.strip_prefix('[') {
            kept = keep(name.split(']').next().unwrap_or_default());
        }
        if kept {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn without_dev_dependencies(manifest: &str) -> String {
    // `[dev-dependencies]`, `[dev-dependencies.name]` and
    // `[target.'cfg(…)'.dev-dependencies]`.
    tables(manifest, |name| !name.split('.').any(|part| part == "dev-dependencies"))
}

fn table(manifest: &str, name: &str) -> Result<String, String> {
    let table = tables(manifest, |table| table == name);
    if table.is_empty() { Err(format!("Cargo.toml has no table [{name}]")) } else { Ok(table) }
}

// In a file of its own, which is no input of the packages.
#[cfg(test)]
mod tests;
