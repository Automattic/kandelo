//! `xtask check-rust-development <node|browser> SDK.zip NATIVE-FIXTURES.zip
//! CRATE-PORT-FIXTURES.zip`: the guest Rust development lane
//! (`.github/workflows/rust-development.yml`). It refuses an incomplete SDK
//! bundle, records the identity of the three inputs, then runs the guest Rust
//! acceptance files on Node or in Chromium, Firefox and WebKit. The inputs
//! are explicit so the lane cannot silently select an older bundle.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

/// What a Rust development SDK bundle must hold.
const REQUIRED: &[&str] = &[
    "bin/cargo",
    "bin/rustfmt",
    "bin/cargo-fmt",
    "bin/cargo-clippy",
    "bin/llvm-cov",
    "bin/llvm-profdata",
    "libexec/rustc",
    "libexec/rustdoc",
    "libexec/clippy-driver",
    "lib/rustlib/wasm32-unknown-kandelo-std/lib/libprofiler_builtins.rlib",
];
const LIBTEST: (&str, &str) = ("lib/rustlib/wasm32-unknown-kandelo-std/lib/libtest-", ".rlib");

const NODE_FILES: &[&str] = &[
    "node/test/rustc-in-guest.test.ts",
    "node/test/cargo-in-guest.test.ts",
    "node/test/rust-devtools-in-guest.test.ts",
    "node/test/rust-compatibility-in-guest.test.ts",
    "node/test/rust-native-dependencies-in-guest.test.ts",
    "node/test/rust-crate-ports-in-guest.test.ts",
    "test/rust-backtrace.test.ts",
    "node/test/rust-debugger.test.ts",
    "node/test/rust-coverage-in-guest.test.ts",
    "node/test/rust-man-pages.test.ts",
];
const BROWSER_FILES: &[&str] = &[
    "test/rustc-in-guest.spec.ts",
    "test/cargo-in-guest.spec.ts",
    "test/rust-devtools-in-guest.spec.ts",
    "test/rust-compatibility-in-guest.spec.ts",
    "test/rust-native-dependencies-in-guest.spec.ts",
    "test/rust-crate-ports-in-guest.spec.ts",
    "test/rust-backtrace.spec.ts",
    "test/rust-coverage-in-guest.spec.ts",
    "test/rust-man-pages.spec.ts",
];

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let usage = || {
        "usage: xtask check-rust-development <node|browser> SDK.zip NATIVE-FIXTURES.zip CRATE-PORT-FIXTURES.zip"
            .to_owned()
    };
    let [mode, sdk, native, ports] = args else { return Err(usage()) };
    if mode != "node" && mode != "browser" {
        return Err(usage());
    }
    let repo = crate::repo_root();
    // Resolve paths before the test runners change directory.
    let inputs = [("sdk", sdk), ("native_fixtures", native), ("crate_port_fixtures", ports)]
        .map(|(name, path)| {
            std::fs::canonicalize(path)
                .map(|path| (name, path))
                .map_err(|_| format!("Rust development checks require an existing artifact: {path}"))
        });
    let [sdk, native, ports] = inputs;
    let inputs = [sdk?, native?, ports?];
    check_sdk(&inputs[0].1)?;

    let report = std::env::var_os("KANDELO_TEST_REPORT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join(".context/rust-development-reports"));
    std::fs::create_dir_all(&report).map_err(|error| format!("creating {}: {error}", report.display()))?;
    let mut identity = serde_json::Map::new();
    for (name, path) in &inputs {
        let bytes = std::fs::read(path).map_err(|error| format!("reading {}: {error}", path.display()))?;
        identity.insert(
            (*name).into(),
            serde_json::json!({
                "path": path.display().to_string(),
                "bytes": bytes.len(),
                "sha256": format!("{:x}", Sha256::digest(&bytes)),
            }),
        );
    }
    std::fs::write(
        report.join("inputs.json"),
        serde_json::to_string_pretty(&identity).map_err(|error| error.to_string())? + "\n",
    )
    .map_err(|error| format!("writing inputs.json: {error}"))?;

    let binaries = std::env::var_os("WASM_POSIX_SOURCE_ONLY_BINARY_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("local-binaries/source-only-v1"));
    let environment = [
        ("KANDELO_GUEST_RUST_SDK_BUNDLE", inputs[0].1.clone()),
        ("KANDELO_GUEST_RUST_NATIVE_FIXTURES", inputs[1].1.clone()),
        ("KANDELO_GUEST_RUST_CRATE_PORT_FIXTURES", inputs[2].1.clone()),
        ("KANDELO_REQUIRE_GUEST_CARGO", "1".into()),
        ("KANDELO_REQUIRE_GUEST_RUSTC", "1".into()),
        ("KANDELO_REQUIRE_RUST_MANUALS", "1".into()),
        ("WASM_POSIX_RESOLUTION_POLICY", "source-only-v1".into()),
        ("WASM_POSIX_SOURCE_ONLY_BINARY_ROOT", binaries),
        ("KANDELO_TEST_REPORT_DIR", report),
    ];
    let recorded = |directory: &str, kind: &str, command: &[&str]| -> Result<(), String> {
        let status = Command::new("bash")
            .arg(repo.join("scripts/record-test-report.sh"))
            .arg(kind)
            .args(command)
            .current_dir(repo.join(directory))
            .envs(environment.iter().map(|(name, value)| (*name, value)))
            .status()
            .map_err(|error| format!("starting {kind}: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{kind} in {directory} failed ({status})"))
        }
    };
    if mode == "node" {
        let mut command = vec!["npx", "vitest", "run", "--maxWorkers=1"];
        command.extend(NODE_FILES);
        recorded("host", "vitest", &command)
    } else {
        let mut command = vec!["npx", "playwright", "test", "--workers=1"];
        command.extend(BROWSER_FILES);
        command.extend(["--project=chromium", "--project=firefox", "--project=webkit"]);
        recorded("apps/browser-demos", "playwright", &command)?;
        // The interactive browser command is specifically a Chromium CDP
        // capability. Select its supported project rather than recording six
        // expected skips in the Firefox/WebKit matrix.
        recorded(
            "apps/browser-demos",
            "playwright",
            &["npx", "playwright", "test", "test/rust-debugger-command.spec.ts", "--project=chromium", "--workers=1"],
        )
    }
}

/// Refuse a bundle that lacks a tool or the matching libtest.
fn check_sdk(sdk: &Path) -> Result<(), String> {
    let file = std::fs::File::open(sdk).map_err(|error| format!("reading {}: {error}", sdk.display()))?;
    let archive = zip::ZipArchive::new(file).map_err(|error| format!("{}: {error}", sdk.display()))?;
    let names = archive.file_names().collect::<std::collections::BTreeSet<_>>();
    let missing = REQUIRED.iter().filter(|name| !names.contains(**name)).copied().collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(format!("Rust development SDK is incomplete: {}", missing.join(", ")));
    }
    if !names.iter().any(|name| name.starts_with(LIBTEST.0) && name.ends_with(LIBTEST.1)) {
        return Err("Rust development SDK lacks matching libtest".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn bundle(names: &[&str]) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut zip = zip::ZipWriter::new(file.reopen().unwrap());
        for name in names {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(b"x").unwrap();
        }
        zip.finish().unwrap();
        file
    }

    #[test]
    fn refuses_incomplete_bundles_and_accepts_complete_ones() {
        let libtest = "lib/rustlib/wasm32-unknown-kandelo-std/lib/libtest-0123.rlib";
        let mut complete = REQUIRED.to_vec();
        complete.push(libtest);
        assert!(check_sdk(bundle(&complete).path()).is_ok());
        let error = check_sdk(bundle(&REQUIRED[1..]).path()).unwrap_err();
        assert!(error.contains("incomplete: bin/cargo"), "{error}");
        let error = check_sdk(bundle(REQUIRED).path()).unwrap_err();
        assert!(error.contains("libtest"), "{error}");
    }
}
