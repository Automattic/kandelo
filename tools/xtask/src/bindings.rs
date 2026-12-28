//! `xtask bindings`: write what other languages need of Kandelo's Rust
//! definitions: the host's TypeScript constants and the C headers of libc, the
//! SDK glue, the GPU stream and the shared-memory helpers.
//!
//! They are build outputs, not tracked files (`.gitignore`).
//! `host/scripts/ensure-bindings.mjs` runs this for the host's JavaScript tools
//! and the libc build when the Rust sources change, and every package build
//! runs it first, because packages take the files as inputs. The ABI record a
//! reviewer reads is `abi/snapshot.json` and `abi/program-extensions.json`,
//! which stay committed and checked.

use std::path::Path;

/// Each file, by its path in the repository, and what belongs in it.
fn outputs() -> Vec<(&'static str, String)> {
    let mut files = vec![
        ("host/src/generated/abi.ts", crate::dump_abi::render_ts_module()),
        ("host/src/generated/program-extensions.ts", crate::program_extensions::render_ts_module()),
    ];
    files.extend(crate::dump_abi::render_headers());
    files.extend(crate::program_extensions::render_headers());
    files
}

/// Write the files, then print their paths for `ensure-bindings.mjs`.
pub(crate) fn run(args: Vec<String>) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: xtask bindings".into());
    }
    generate(&crate::repo_root())?;
    for (name, _) in outputs() {
        println!("{name}");
    }
    Ok(())
}

/// Write each file whose content changed, so an up-to-date checkout's files
/// keep their modification times.
pub(crate) fn generate(repo: &Path) -> Result<(), String> {
    for (name, contents) in outputs() {
        let path = repo.join(name);
        if std::fs::read(&path).is_ok_and(|current| current == contents.as_bytes()) {
            continue;
        }
        let parent = path.parent().expect("a file in the repository");
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
        crate::vfs_products::product_manifest::atomic_write_regular(&path, contents.as_bytes())?;
        eprintln!("wrote {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// A tracked copy would come back with the next `git add` and go stale.
    #[test]
    fn git_ignores_every_generated_file() {
        for (name, _) in super::outputs() {
            let ignored = std::process::Command::new("git")
                .arg("-C")
                .arg(crate::repo_root())
                .args(["check-ignore", "--quiet", name])
                .status()
                .expect("run git");
            assert!(ignored.success(), "{name} is tracked or not in .gitignore");
        }
    }
}
