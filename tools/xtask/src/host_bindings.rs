//! `xtask host-bindings`: write the TypeScript constants the host imports.
//!
//! `host/src/generated/{abi,program-extensions}.ts` are build outputs, not
//! tracked files. `host/scripts/ensure-bindings.mjs` runs this for the host's
//! JavaScript tools when the Rust sources change, and every package build
//! runs it first, because some packages take the files as inputs. The ABI
//! record a reviewer reads is `abi/snapshot.json` and
//! `abi/program-extensions.json`, which stay committed and checked.

use std::path::Path;

pub(crate) fn run(args: Vec<String>) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: xtask host-bindings".into());
    }
    generate(&crate::repo_root())
}

/// Write each file whose content changed, so an up-to-date checkout's files
/// keep their modification times.
pub(crate) fn generate(repo: &Path) -> Result<(), String> {
    for (name, contents) in [
        ("abi.ts", crate::dump_abi::render_ts_module()),
        ("program-extensions.ts", crate::program_extensions::render_ts_module()),
    ] {
        let path = repo.join("host/src/generated").join(name);
        if std::fs::read(&path).is_ok_and(|current| current == contents.as_bytes()) {
            continue;
        }
        crate::vfs_products::product_manifest::atomic_write_regular(&path, contents.as_bytes())?;
        eprintln!("wrote {}", path.display());
    }
    Ok(())
}
