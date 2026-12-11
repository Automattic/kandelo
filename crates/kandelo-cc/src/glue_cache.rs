//! Reuse compiled SDK glue across executable links.
//!
//! Every executable link compiles the SDK's glue (see
//! `driver::compile_executable_glue`) with the SDK's fixed flags, so most
//! links run the same compile command on the same sources. Inside Kandelo
//! that compile is most of a small link, and a configure script links
//! hundreds of test programs.
//!
//! An entry is keyed on everything that decides the compile's output: the SDK
//! identity (glue sources and headers, libc, the startup object, the ABI
//! contract, the LLVM location and this driver), the compiler and plugin
//! files, the exact compile arguments and the environment clang reads header
//! paths from. A key that differs in any of these is a different entry, so a
//! changed SDK or command compiles again rather than reusing old objects.
//!
//! Entries live in `$XDG_CACHE_HOME/kandelo/sdk-glue`, or
//! `$HOME/.cache/kandelo/sdk-glue`. A link delegated from a Kandelo guest
//! (`crate::delegate`) uses the cache directory of the host service that
//! ran it instead, which its supervisor names. Each entry is published whole
//! by renaming a finished staging directory, so a reader never sees a
//! partial entry. The cache only saves time: any failure to read or write it
//! compiles the glue as before.

use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Bumped when the entry layout or the key's composition changes.
const FORMAT: &str = "kandelo-sdk-glue-v1";

/// Environment clang reads include directories (and `__DATE__`) from. The
/// glue compile inherits it, so it is part of the key.
const COMPILER_ENV: &[&str] = &[
    "CPATH",
    "C_INCLUDE_PATH",
    "CPLUS_INCLUDE_PATH",
    "OBJC_INCLUDE_PATH",
    "OBJCPLUS_INCLUDE_PATH",
    "SOURCE_DATE_EPOCH",
];

pub struct GlueCache {
    root: PathBuf,
}

fn absolute_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

impl GlueCache {
    /// The delegation service's cache for a delegated link, otherwise the
    /// user's cache directory, or `None` when neither `XDG_CACHE_HOME` nor
    /// `HOME` names one.
    pub fn from_environment() -> Option<GlueCache> {
        #[cfg(not(target_os = "kandelo"))]
        if let Some(root) = absolute_env(crate::delegate::supervisor::GLUE_CACHE_ENV) {
            return Some(GlueCache::at(root));
        }
        let base = absolute_env("XDG_CACHE_HOME")
            .or_else(|| absolute_env("HOME").map(|home| home.join(".cache")))?;
        Some(GlueCache::at(base.join("kandelo").join("sdk-glue")))
    }

    pub fn at(root: PathBuf) -> GlueCache {
        GlueCache { root }
    }

    /// Copy the entry's `objects` into `dir`. False when there is no complete
    /// entry for `key`.
    pub fn restore(&self, key: &str, objects: &[String], dir: &Path) -> bool {
        let entry = self.root.join(key);
        objects
            .iter()
            .all(|name| fs::copy(entry.join(name), dir.join(name)).is_ok())
    }

    /// Publish `objects` from `dir` as the entry for `key`. An existing entry
    /// for the key (another link that compiled the same glue) is kept.
    pub fn store(&self, key: &str, objects: &[String], dir: &Path) {
        let entry = self.root.join(key);
        if entry.exists() || fs::create_dir_all(&self.root).is_err() {
            return;
        }
        let Some(staging) = self.staging_dir() else {
            return;
        };
        let staged = objects
            .iter()
            .all(|name| fs::copy(dir.join(name), staging.join(name)).is_ok());
        if !staged || fs::rename(&staging, &entry).is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
    }

    fn staging_dir(&self) -> Option<PathBuf> {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        (0u32..100).find_map(|attempt| {
            let path = self.root.join(format!(
                ".staging-{:x}-{seed:x}-{attempt}",
                std::process::id()
            ));
            fs::create_dir(&path).ok().map(|()| path)
        })
    }
}

/// Size and modification time: enough to tell a rebuilt compiler or plugin
/// from the one an entry was compiled with, without reading it.
fn file_stamp(path: &str) -> Option<Vec<u8>> {
    let metadata = fs::metadata(fs::canonicalize(path).ok()?).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let mut stamp = metadata.len().to_le_bytes().to_vec();
    stamp.extend(modified.as_nanos().to_le_bytes());
    Some(stamp)
}

fn update_field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

/// The entry key for compiling glue with `compiler args`, or `None` when the
/// compiler or plugin file cannot be identified (the glue is then compiled
/// without the cache).
pub fn compile_key(
    sdk_identity: &[u8; 32],
    compiler: &str,
    plugin_library: Option<&str>,
    args: &[String],
) -> Option<String> {
    let mut hash = Sha256::new();
    update_field(&mut hash, FORMAT.as_bytes());
    hash.update(sdk_identity);
    update_field(&mut hash, compiler.as_bytes());
    update_field(&mut hash, &file_stamp(compiler)?);
    match plugin_library {
        Some(plugin) => {
            update_field(&mut hash, plugin.as_bytes());
            update_field(&mut hash, &file_stamp(plugin)?);
        }
        None => update_field(&mut hash, b""),
    }
    for name in COMPILER_ENV {
        match std::env::var_os(name) {
            Some(value) => update_field(&mut hash, value.as_encoded_bytes()),
            None => update_field(&mut hash, b"\0unset"),
        }
    }
    hash.update((args.len() as u64).to_le_bytes());
    for arg in args {
        update_field(&mut hash, arg.as_bytes());
    }
    Some(hex(&hash.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
