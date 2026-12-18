//! `xtask vfs-image stage-node-archives`: stage the trees of the Node bundle's
//! two lazy ZIPs (packages/registry/node-browser-bundle). The recipe zips each
//! tree with images/vfs/scripts/create-deterministic-zip.sh.
//!
//! * `native/` holds the native Node helpers. Each library package derives
//!   the grouped variant of its side module as a declared output beside it
//!   (`lib/libfoo-shared.wasm`, tools/xtask/src/shared_memory_side_modules.rs).
//!   The loader addresses that variant by the SHA-256 of the ordinary library
//!   bytes, so it is installed at
//!   `libexec/kandelo/memory-group/<sha256>/program.wasm`.
//! * `npm/` holds upstream npm without its manual pages, which the separate
//!   npm-docs archive owns.

use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::Path;

const USAGE: &str = "usage: xtask vfs-image stage-node-archives <npm-source> <out-dir> \
<amaro> <amaro-grouped> <undici> <undici-grouped>\n\
Stages <out-dir>/native (the native helpers and their grouped variants) and\n\
<out-dir>/npm (upstream npm without man/ and docs/). <out-dir> must not exist.";

/// The npm release bundled with the pinned Node source.
const NPM_VERSION: &str = "11.20.0";

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let [npm_source, out, amaro, amaro_grouped, undici, undici_grouped] = args else {
        return Err(USAGE.into());
    };
    stage(
        Path::new(npm_source),
        Path::new(out),
        &[(Path::new(amaro), Path::new(amaro_grouped)), (Path::new(undici), Path::new(undici_grouped))],
    )
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

fn stage(npm_source: &Path, out: &Path, libraries: &[(&Path, &Path)]) -> Result<(), String> {
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(npm_source.join("package.json")).map_err(io(npm_source))?,
    )
    .map_err(|error| format!("{}: {error}", npm_source.join("package.json").display()))?;
    if manifest["name"] != "npm" || manifest["version"] != NPM_VERSION {
        return Err(format!("expected npm {NPM_VERSION} bundled with the pinned Node source"));
    }
    if fs::symlink_metadata(out).is_ok() {
        return Err(format!("{} already exists", out.display()));
    }

    let native = out.join("native");
    make_dir(&native.join("bin"))?;
    make_dir(&native.join("lib"))?;
    // The image writer installs this link eagerly from the ZIP index.
    // Following it can fetch the standalone interpreter before either ZIP
    // is downloaded.
    symlink("spidermonkey-node", native.join("bin/node")).map_err(io(&native))?;
    for (ordinary, grouped) in libraries {
        let name = ordinary.file_name().ok_or_else(|| format!("{}: no file name", ordinary.display()))?;
        copy_executable(ordinary, &native.join("lib").join(name))?;
        // The resolver validated that the variant's layout names these
        // library bytes; the kernel admits it again at dlopen.
        if !grouped.is_file() {
            return Err(format!(
                "grouped variant of {} is missing at {}",
                ordinary.display(),
                grouped.display()
            ));
        }
        let digest = Sha256::digest(fs::read(ordinary).map_err(io(ordinary))?);
        let destination = native.join(format!("libexec/kandelo/memory-group/{digest:x}"));
        make_dir(&destination)?;
        copy_executable(grouped, &destination.join("program.wasm"))?;
    }

    let npm = out.join("npm");
    make_dir(&npm.join("bin"))?;
    make_dir(&npm.join("lib"))?;
    copy_tree(npm_source, &npm.join("lib/npm"), true)?;
    symlink("../lib/npm/bin/npm-cli.js", npm.join("bin/npm")).map_err(io(&npm))?;
    symlink("../lib/npm/bin/npx-cli.js", npm.join("bin/npx")).map_err(io(&npm))?;
    Ok(())
}

/// Create `path` and its missing parents, mode 0755 (less the umask, as
/// for any new directory).
fn make_dir(path: &Path) -> Result<(), String> {
    fs::DirBuilder::new().recursive(true).mode(0o755).create(path).map_err(io(path))
}

fn copy_executable(from: &Path, to: &Path) -> Result<(), String> {
    fs::copy(from, to).map_err(io(from))?;
    fs::set_permissions(to, fs::Permissions::from_mode(0o755)).map_err(io(to))
}

/// Copy a tree keeping file modes and symlink targets verbatim. Directories
/// are made 0755: the resolver seals source trees read-only, and the copy is
/// private. At the top level, `man/` and `docs/` are left out.
fn copy_tree(from: &Path, to: &Path, top: bool) -> Result<(), String> {
    fs::create_dir(to).map_err(io(to))?;
    fs::set_permissions(to, fs::Permissions::from_mode(0o755)).map_err(io(to))?;
    let mut entries = fs::read_dir(from)
        .map_err(io(from))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io(from))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name();
        if top && (name == "man" || name == "docs") {
            continue;
        }
        let source = entry.path();
        let target = to.join(&name);
        let kind = entry.file_type().map_err(io(&source))?;
        if kind.is_symlink() {
            symlink(fs::read_link(&source).map_err(io(&source))?, &target).map_err(io(&target))?;
        } else if kind.is_dir() {
            copy_tree(&source, &target, false)?;
        } else if kind.is_file() {
            fs::copy(&source, &target).map_err(io(&source))?;
        } else {
            return Err(format!("{}: not a file, directory or symlink", source.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: &[u8], mode: u32) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn stages_the_native_helpers_and_npm_trees() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        let npm = root.join("npm-source");
        write(&npm.join("package.json"), br#"{"name":"npm","version":"11.20.0"}"#, 0o444);
        write(&npm.join("bin/npm-cli.js"), b"cli", 0o555);
        write(&npm.join("lib/cli.js"), b"lib", 0o444);
        write(&npm.join("man/man1/npm.1"), b"page", 0o444);
        write(&npm.join("docs/index.md"), b"docs", 0o444);
        write(&npm.join("node_modules/x/man/kept.1"), b"nested man stays", 0o444);
        symlink("../lib/cli.js", npm.join("bin/alias")).unwrap();
        // Sealed like a resolver source tree.
        fs::set_permissions(npm.join("lib"), fs::Permissions::from_mode(0o555)).unwrap();
        let amaro = root.join("libnode-amaro.so");
        write(&amaro, b"amaro", 0o644);
        write(&root.join("amaro-shared.wasm"), b"amaro grouped", 0o644);
        let undici = root.join("libnode-undici-llhttp.so");
        write(&undici, b"undici", 0o644);
        write(&root.join("undici-shared.wasm"), b"undici grouped", 0o644);

        let out = root.join("out");
        stage(
            &npm,
            &out,
            &[
                (&amaro, &root.join("amaro-shared.wasm")),
                (&undici, &root.join("undici-shared.wasm")),
            ],
        )
        .unwrap();

        let mode = |path: &str| fs::symlink_metadata(out.join(path)).unwrap().permissions().mode() & 0o7777;
        assert_eq!(fs::read_link(out.join("native/bin/node")).unwrap(), Path::new("spidermonkey-node"));
        assert_eq!(fs::read(out.join("native/lib/libnode-amaro.so")).unwrap(), b"amaro");
        assert_eq!(mode("native/lib/libnode-amaro.so"), 0o755);
        let grouped = format!("native/libexec/kandelo/memory-group/{:x}/program.wasm", Sha256::digest(b"undici"));
        assert_eq!(fs::read(out.join(&grouped)).unwrap(), b"undici grouped");
        assert_eq!(mode(&grouped), 0o755);

        assert_eq!(fs::read(out.join("npm/lib/npm/bin/npm-cli.js")).unwrap(), b"cli");
        assert_eq!(mode("npm/lib/npm/bin/npm-cli.js"), 0o555, "file modes are kept");
        assert_eq!(mode("npm/lib/npm/lib"), 0o755, "copied directories are writable");
        assert_eq!(fs::read_link(out.join("npm/lib/npm/bin/alias")).unwrap(), Path::new("../lib/cli.js"));
        assert!(!out.join("npm/lib/npm/man").exists() && !out.join("npm/lib/npm/docs").exists());
        assert!(out.join("npm/lib/npm/node_modules/x/man/kept.1").exists());
        assert_eq!(fs::read_link(out.join("npm/bin/npm")).unwrap(), Path::new("../lib/npm/bin/npm-cli.js"));
        assert_eq!(fs::read_link(out.join("npm/bin/npx")).unwrap(), Path::new("../lib/npm/bin/npx-cli.js"));

        assert!(stage(&npm, &out, &[]).unwrap_err().contains("already exists"));
        fs::set_permissions(npm.join("lib"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn refuses_another_npm_release_and_a_missing_grouped_variant() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        let npm = root.join("npm-source");
        write(&npm.join("package.json"), br#"{"name":"npm","version":"11.19.0"}"#, 0o644);
        assert!(stage(&npm, &root.join("a"), &[]).unwrap_err().contains("expected npm 11.20.0"));
        write(&npm.join("package.json"), br#"{"name":"npm","version":"11.20.0"}"#, 0o644);
        let library = root.join("libx.so");
        write(&library, b"x", 0o644);
        assert!(
            stage(&npm, &root.join("b"), &[(&library, &root.join("missing.wasm"))])
                .unwrap_err()
                .contains("grouped variant")
        );
    }
}
