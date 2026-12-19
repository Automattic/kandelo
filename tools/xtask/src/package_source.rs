//! `xtask package-source <package> [--prefer <dir>]`: print an extracted copy
//! of a package's pinned upstream source.
//!
//! Image builders, test harnesses and benchmarks read files that ship in an
//! upstream source tree but not in the package's build outputs: PHP's PHPT
//! suite, MariaDB's mysql-test tree, WordPress itself. The package's
//! `[source]` block (`packages/registry/<package>/package.toml`) pins the
//! archive. This command fetches and verifies it, extracts it once under
//! `<cache>/kandelo/vfs-build-sources/<package>-<sha8>`
//! and prints that directory. A single top-level directory in the archive is
//! flattened, so the tree's root is the source root.
//!
//! `--prefer <dir>` names a local checkout to use when it exists, such as the
//! tree a local package build leaves at `packages/registry/<package>/<x>-src`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::pkg_manifest::{DepsManifest, SourceProvider};

const USAGE: &str = "usage: xtask package-source <package> [--prefer <dir>]";

pub fn run(args: Vec<String>) -> Result<(), String> {
    let mut package = None;
    let mut prefer = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--prefer" => {
                let value = it.next().ok_or(USAGE)?;
                if prefer.replace(PathBuf::from(value)).is_some() {
                    return Err("--prefer given more than once".into());
                }
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ if arg.starts_with('-') => return Err(format!("unknown option {arg}\n{USAGE}")),
            _ if package.is_none() => package = Some(arg),
            _ => return Err(USAGE.into()),
        }
    }
    let package = package.ok_or(USAGE)?;
    println!("{}", tree(&package, prefer.as_deref())?.display());
    Ok(())
}

/// The source tree of `packages/registry/<package>`: `prefer` when it is an
/// existing directory, else the extracted copy of the pinned archive.
pub(crate) fn tree(package: &str, prefer: Option<&Path>) -> Result<PathBuf, String> {
    source_tree(&crate::repo_root(), package, prefer, &cache_home()?)
}

/// `$XDG_CACHE_HOME/kandelo`, else `$HOME/.cache/kandelo`.
fn cache_home() -> Result<PathBuf, String> {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(xdg).join("kandelo"));
    }
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(PathBuf::from(home).join(".cache/kandelo"))
}

fn source_tree(
    repo: &Path,
    package: &str,
    prefer: Option<&Path>,
    cache_home: &Path,
) -> Result<PathBuf, String> {
    if let Some(prefer) = prefer {
        if prefer.is_dir() {
            return Ok(prefer.to_path_buf());
        }
    }
    if package.is_empty() || !package.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(format!("invalid package name {package:?}"));
    }
    let manifest = DepsManifest::load(&repo.join("packages/registry").join(package).join("package.toml"))?;
    let source = &manifest.source;
    if source.provider != SourceProvider::Archive {
        return Err(format!(
            "{package}: [source] provider is {}, not an archive",
            source.provider.as_str()
        ));
    }
    let digest = &source.sha256;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{package}: [source].sha256 must be 64 hex digits"));
    }
    let sources = cache_home.join("vfs-build-sources");
    let tree = sources.join(format!("{package}-{}", &digest[..8]));
    if tree.is_dir() {
        return Ok(tree);
    }
    let archives = sources.join("_archives");
    fs::create_dir_all(&archives).map_err(|e| format!("create {}: {e}", archives.display()))?;
    // Archives stay inside this cache too: package recipes call this command,
    // and this directory is the one shared location they may write
    // (docs/package-management.md, "Recipes build only in their work root").
    let archive = crate::source_archive_cache::fetch_verified_archive(
        &archives,
        &source.url,
        digest,
    )?;
    // Extract beside the destination and rename, so a concurrent reader never
    // sees a partial tree. When another process wins the rename, use its tree.
    let staging = sources.join(format!(".{package}-{}.tmp-{}", &digest[..8], std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|e| format!("remove {}: {e}", staging.display()))?;
    }
    eprintln!("==> Extracting {} -> {}", source.url, tree.display());
    let extracted = crate::source_extract::extract_verified_archive_with_excluded_members(
        &archive,
        &source.url,
        &staging,
        &source.extract_exclude_members,
    )
    .and_then(|()| {
        // The extractor makes the root private to its writer and keeps each
        // member's archive mode. Give the tree the modes an unprivileged
        // `tar -x` gives it under the usual 022 umask, which is what this
        // cache always held: image builders copy these modes into images.
        set_mode(&staging, 0o755)?;
        clear_group_other_write(&staging)?;
        match fs::rename(&staging, &tree) {
            Ok(()) => Ok(()),
            Err(_) if tree.is_dir() => {
                fs::remove_dir_all(&staging).map_err(|e| format!("remove {}: {e}", staging.display()))
            }
            Err(error) => Err(format!("rename {} to {}: {error}", staging.display(), tree.display())),
        }
    });
    if extracted.is_err() && staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    extracted.map(|()| tree)
}

/// Clear the group and other write bits below `root`, leaving symlinks alone.
fn clear_group_other_write(root: &Path) -> Result<(), String> {
    for entry in fs::read_dir(root).map_err(|e| format!("read {}: {e}", root.display()))? {
        let path = entry.map_err(|e| format!("read {}: {e}", root.display()))?.path();
        let metadata = fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = metadata.permissions().mode() & 0o7777;
            if mode & 0o022 != 0 {
                set_mode(&path, mode & !0o022)?;
            }
        }
        if metadata.is_dir() {
            clear_group_other_write(&path)?;
        }
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_package(repo: &Path, name: &str, url: &str, sha256: &str) {
        let dir = repo.join("packages/registry").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.toml"),
            format!(
                "kind = \"source\"\nname = \"{name}\"\nversion = \"1.0\"\n\n\
                 [source]\nurl = \"{url}\"\nsha256 = \"{sha256}\"\nprovider = \"archive\"\n\n\
                 [license]\nspdx = \"MIT\"\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn prefers_an_existing_local_tree() {
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("php-src");
        fs::create_dir(&local).unwrap();
        let found = source_tree(temp.path(), "does-not-exist", Some(&local), temp.path()).unwrap();
        assert_eq!(found, local);
    }

    #[test]
    fn reuses_an_extracted_tree_without_fetching() {
        let temp = tempfile::tempdir().unwrap();
        let sha = "ab".repeat(32);
        // An unreachable URL proves no fetch happens on a cache hit.
        write_package(temp.path(), "demo", "https://invalid.invalid/demo-1.0.tar.gz", &sha);
        let cached = temp.path().join("cache/vfs-build-sources/demo-abababab");
        fs::create_dir_all(&cached).unwrap();
        let found = source_tree(temp.path(), "demo", None, &temp.path().join("cache")).unwrap();
        assert_eq!(found, cached);
    }

    #[test]
    fn a_missing_preferred_tree_falls_back_to_the_cache() {
        let temp = tempfile::tempdir().unwrap();
        let sha = "cd".repeat(32);
        write_package(temp.path(), "demo", "https://invalid.invalid/demo-1.0.tar.gz", &sha);
        let cached = temp.path().join("cache/vfs-build-sources/demo-cdcdcdcd");
        fs::create_dir_all(&cached).unwrap();
        let found = source_tree(
            temp.path(),
            "demo",
            Some(&temp.path().join("absent")),
            &temp.path().join("cache"),
        )
        .unwrap();
        assert_eq!(found, cached);
    }

    #[test]
    fn rejects_package_names_that_are_not_registry_directories() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["", "../php", "php/src", "-x"] {
            assert!(source_tree(temp.path(), name, None, temp.path()).is_err(), "{name}");
        }
    }
}
