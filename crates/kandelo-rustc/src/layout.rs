//! Where the SDK's pieces are. This is the one place the build machine and
//! Kandelo differ. Inside Kandelo the SDK is installed at fixed paths under
//! `/usr`. On the build machine it is the dev shell's Rust toolchain plus the
//! private sysroot that `sysroot::ensure` assembles in `~/.kandelo/rust` (or
//! `KANDELO_RUST_DIR`), described by `kandelo-rust.json` beside the copy of
//! this program installed there as its `rustc`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The Kandelo Rust target.
pub const TARGET: &str = "wasm32-unknown-kandelo-std";
/// The build machine's description of its SDK, beside the installed program.
pub const DESCRIPTION: &str = "kandelo-rust.json";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    /// The upstream tools this program fronts.
    pub rustc: PathBuf,
    pub rustdoc: PathBuf,
    pub clippy_driver: PathBuf,
    pub cargo: PathBuf,
    /// The sysroot that holds the prebuilt std for [`TARGET`].
    pub sysroot: PathBuf,
    /// This program as the SDK's rustc: what Cargo runs.
    pub compiler: PathBuf,
    /// Where the Cargo entry point keeps identity-named links to `compiler`.
    pub compiler_cache: Option<PathBuf>,
    /// The Kandelo libc crate, and the directory of `<crate>-<version>.patch`
    /// ports applied to registry sources.
    pub libc_port: PathBuf,
    pub crate_patches: PathBuf,
    /// The command that runs wasm-fork-instrument.
    pub instrumenter: Vec<String>,
    /// How Cargo runs a Kandelo program here, when this machine is not
    /// Kandelo.
    pub runner: Option<Vec<String>>,
    /// Whether this machine is Kandelo, so that the build host is the target.
    pub native: bool,
    /// Test harnesses abort on panic (`-Zpanic-abort-tests`).
    pub panic_abort: bool,
    /// The SDK identity Cargo fingerprints through `rustc -vV`. Kandelo reads
    /// it from the installed SDK manifest instead.
    pub identity: Option<String>,
}

impl Layout {
    /// The SDK this program belongs to, as the compiler entry point sees it.
    pub fn current() -> crate::Result<Self> {
        #[cfg(target_os = "kandelo")]
        {
            Ok(Self::installed())
        }
        #[cfg(not(target_os = "kandelo"))]
        {
            // The program runs as its installed copy, possibly through an
            // identity-named link to it.
            let program = std::env::current_exe()
                .and_then(std::fs::canonicalize)
                .map_err(|error| format!("locating the SDK compiler: {error}"))?;
            let directory = program.parent().ok_or("the SDK compiler has no directory")?;
            Self::read(directory)
        }
    }

    /// The SDK as the Cargo entry point needs it: on the build machine this
    /// first brings the private sysroot up to date.
    pub fn for_cargo() -> crate::Result<Self> {
        #[cfg(target_os = "kandelo")]
        {
            Ok(Self::installed())
        }
        #[cfg(not(target_os = "kandelo"))]
        {
            crate::sysroot::ensure(&crate::sysroot::directory()?)
        }
    }

    /// The SDK the kandelo-rust-sdk bundle installs inside Kandelo.
    #[cfg(any(target_os = "kandelo", test))]
    pub fn installed() -> Self {
        let ports = Path::new("/usr/share/kandelo/rust-sdk/crates");
        Self {
            rustc: "/usr/libexec/rustc".into(),
            rustdoc: "/usr/libexec/rustdoc".into(),
            clippy_driver: "/usr/libexec/clippy-driver".into(),
            cargo: "/usr/libexec/cargo".into(),
            sysroot: "/usr".into(),
            compiler: "/usr/bin/rustc".into(),
            compiler_cache: None,
            libc_port: ports.join("libc"),
            crate_patches: ports.join("patches"),
            instrumenter: vec!["wasm-fork-instrument".into()],
            runner: None,
            native: true,
            panic_abort: true,
            identity: None,
        }
    }

    /// The build machine's SDK described in `directory`.
    pub fn read(directory: &Path) -> crate::Result<Self> {
        let path = directory.join(DESCRIPTION);
        let text = std::fs::read_to_string(&path).map_err(|error| {
            format!(
                "reading {}: {error}; run wasm32-kandelo-cargo or scripts/build-rust-sysroot.sh to assemble the Rust SDK",
                path.display()
            )
        })?;
        serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// The SDK identity Cargo fingerprints.
    pub fn identity(&self) -> crate::Result<String> {
        if let Some(identity) = &self.identity {
            return Ok(identity.clone());
        }
        crate::sdk_identity::read(Path::new(crate::sdk_identity::INSTALLED_MANIFEST))
    }

    /// Where Cargo's identity-named compiler links live: the build machine
    /// keeps them with its SDK, Kandelo under the user's Cargo home, since
    /// `/usr` is not the user's to write.
    pub fn compiler_cache(&self) -> crate::Result<PathBuf> {
        if let Some(cache) = &self.compiler_cache {
            return Ok(cache.clone());
        }
        let home = match std::env::var_os("CARGO_HOME").filter(|value| !value.is_empty()) {
            Some(home) => PathBuf::from(home),
            None => PathBuf::from(
                std::env::var_os("HOME")
                    .ok_or("Cargo SDK entry point requires HOME or CARGO_HOME")?,
            )
            .join(".cargo"),
        };
        Ok(home.join("kandelo/compilers"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_round_trip_and_refuse_unknown_fields() {
        let mut layout = Layout::installed();
        layout.identity = Some("12".repeat(32));
        layout.runner = Some(vec!["node".into()]);
        let directory = std::env::temp_dir().join(format!("kandelo-layout-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(DESCRIPTION), serde_json::to_string(&layout).unwrap())
            .unwrap();
        assert_eq!(Layout::read(&directory).unwrap(), layout);
        let mut value = serde_json::to_value(&layout).unwrap();
        value["unexpected"] = true.into();
        std::fs::write(directory.join(DESCRIPTION), value.to_string()).unwrap();
        assert!(Layout::read(&directory).unwrap_err().contains("unknown field"));
        std::fs::remove_dir_all(directory).unwrap();
    }
}
