//! The build machine's Rust SDK: a private sysroot whose rust-src carries
//! Kandelo's `libc` fork and `std` port, with `std` and `libtest` prebuilt for
//! the Kandelo target, and this program installed beside it as its `rustc`.
//! Kandelo ships the same pieces prebuilt under `/usr` (`layout`).
//!
//! WHY this shape: the dev shell's Rust is a bare Nix toolchain (read-only
//! `/nix/store`, no rustup). `-Z build-std` reads rust-src from
//! `<sysroot>/lib/rustlib/src/rust/library`, and a project's
//! `[patch.crates-io]` cannot reach std's own `libc` (std resolves it in a
//! separate crate graph). So the private sysroot mirrors the real one through
//! symlinks but replaces `rust-src` with a writable, patched copy, and this
//! program, run as `rustc`, passes `--sysroot` (rustc honours it for
//! `--print sysroot`, which is how Cargo locates rust-src). With the prebuilt
//! std installed under `lib/rustlib/<target>/`, the target behaves like any
//! installed Rust target: no per-build `-Z build-std`.
//!
//! Outputs, under `~/.kandelo/rust` or `KANDELO_RUST_DIR`, outside the repo:
//!   sysroot/            the assembled sysroot, with the libc fork in
//!                       `sysroot/libc-kandelo` (and a `libc-kandelo` link
//!                       beside it for existing Cargo patch configurations)
//!   rustc-kandelo       this program, run as the SDK's rustc
//!   kandelo-rust.json   the layout this program reads as rustc
//!   compilers/          identity-named links Cargo runs rustc through

use crate::layout::{DESCRIPTION, Layout, TARGET};
use crate::sdk_crates::apply_patch;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

const PROGRAM: &str = "rustc-kandelo";
const STAMP: &str = ".inputs-sha256";

/// `kandelo-rust-sysroot`: bring the sysroot up to date and say where it is.
pub fn main(args: &[String]) -> crate::Result<i32> {
    if !args.is_empty() {
        return Err("usage: kandelo-rust-sysroot (KANDELO_RUST_DIR selects the directory)".into());
    }
    let layout = ensure(&directory()?)?;
    eprintln!("    RUSTC={}", layout.compiler.display());
    eprintln!("    sysroot={}", layout.sysroot.display());
    Ok(0)
}

/// `kandelo-rust-export-overlay`: capture edits made directly in the private
/// sysroot's rust-src `library/` into `sdk/rust/std-overlay/`. The std port is
/// developed by editing that writable tree; assembly copies the overlay back
/// over a fresh rust-src, so the port survives sysroot rebuilds. Only files
/// the toolchain's rust-src also has are compared: the overlay adds none.
pub fn export_overlay(args: &[String]) -> crate::Result<i32> {
    if !args.is_empty() {
        return Err("usage: kandelo-rust-export-overlay (KANDELO_RUST_DIR selects the sysroot)".into());
    }
    let out = directory()?;
    let edited = out.join("sysroot/lib/rustlib/src/rust/library");
    if !edited.is_dir() {
        return Err(format!(
            "no private sysroot at {}; run scripts/build-rust-sysroot.sh",
            edited.display()
        ));
    }
    let own = [
        std::env::current_exe().and_then(std::fs::canonicalize).ok(),
        std::fs::canonicalize(out.join(PROGRAM)).ok(),
    ];
    let rustc = find_on_path("rustc", &own)?
        .ok_or("rustc is not on PATH; run inside scripts/dev-shell.sh")?;
    let real = String::from_utf8(output(Command::new(&rustc).args(["--print", "sysroot"]))?)
        .map_err(|error| error.to_string())?;
    let pristine = Path::new(real.trim()).join("lib/rustlib/src/rust/library");
    let overlay = repository().join("sdk/rust/std-overlay");
    // Files std-kandelo.patch changes are compared with what assembly makes
    // of them (rust-src, then the overlay, then the patch). The overlay must
    // not capture them: assembly would then apply the patch twice.
    let patch = String::from_utf8_lossy(&read(&repository().join("sdk/rust/std-kandelo.patch"))?).into_owned();
    let patched = patch_paths(&patch);
    let expected = std::env::temp_dir().join(format!("kandelo-std-patched-{}", std::process::id()));
    remove(&expected)?;
    for relative in &patched {
        let base = [overlay.join(relative), pristine.join(relative)]
            .into_iter()
            .find(|path| path.is_file())
            .ok_or_else(|| format!("std-kandelo.patch names {}, which rust-src lacks", relative.display()))?;
        std::fs::create_dir_all(expected.join(relative).parent().unwrap()).map_err(|error| error.to_string())?;
        std::fs::copy(&base, expected.join(relative)).map_err(|error| error.to_string())?;
        // rust-src comes from the read-only store.
        set_mode(&expected.join(relative), 0o644)?;
    }
    apply_patch(&expected, &patch).map_err(|error| format!("sdk/rust/std-kandelo.patch: {error}"))?;
    let mut files = Vec::new();
    files_below(&edited, &mut files)?;
    files.sort();
    let (mut count, mut unexported) = (0, Vec::new());
    for file in files.iter().filter(|file| file.extension().is_some_and(|extension| extension == "rs")) {
        let relative = file.strip_prefix(&edited).unwrap();
        if patched.iter().any(|path| path == relative) {
            if read(file)? != read(&expected.join(relative))? {
                unexported.push(relative.display().to_string());
            }
            continue;
        }
        let Ok(base) = std::fs::read(pristine.join(relative)) else { continue };
        if read(file)? == base {
            continue;
        }
        let destination = overlay.join(relative);
        std::fs::create_dir_all(destination.parent().unwrap()).map_err(|error| error.to_string())?;
        std::fs::copy(file, &destination).map_err(|error| format!("copying {}: {error}", file.display()))?;
        eprintln!("  captured library/{}", relative.display());
        count += 1;
    }
    remove(&expected)?;
    eprintln!("==> Exported {count} changed file(s) to {}", overlay.display());
    if !unexported.is_empty() {
        return Err(format!(
            "these files sdk/rust/std-kandelo.patch changes were edited, so they belong in the patch, not the overlay:\n  library/{}",
            unexported.join("\n  library/")
        ));
    }
    Ok(0)
}

/// The files a unified diff changes, relative to its `-p1` root.
fn patch_paths(patch: &str) -> Vec<PathBuf> {
    let mut paths = patch
        .lines()
        .filter_map(|line| line.strip_prefix("+++ "))
        .map(|header| header.split('\t').next().unwrap_or_default())
        .filter(|name| *name != "/dev/null")
        .map(|name| PathBuf::from(name.split_once('/').map_or(name, |(_, rest)| rest)))
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    paths
}

/// `KANDELO_RUST_DIR`, or `~/.kandelo/rust`.
pub fn directory() -> crate::Result<PathBuf> {
    if let Some(directory) = std::env::var_os("KANDELO_RUST_DIR").filter(|value| !value.is_empty()) {
        return Ok(directory.into());
    }
    let home = std::env::var_os("HOME").ok_or("HOME or KANDELO_RUST_DIR must be set")?;
    Ok(Path::new(&home).join(".kandelo/rust"))
}

/// The checkout this program was built from: the SDK sources it assembles.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Inputs {
    repo: PathBuf,
    out: PathBuf,
    real_sysroot: PathBuf,
    real_rustc: PathBuf,
    panic: String,
}

impl Inputs {
    fn libc_upstream(&self) -> PathBuf {
        self.repo.join("sdk/rust/libc-upstream")
    }
    fn libc_patch(&self) -> PathBuf {
        self.repo.join("sdk/rust/libc-kandelo.patch")
    }
    fn std_overlay(&self) -> PathBuf {
        self.repo.join("sdk/rust/std-overlay")
    }
    fn std_patch(&self) -> PathBuf {
        self.repo.join("sdk/rust/std-kandelo.patch")
    }
    fn target_spec(&self) -> PathBuf {
        self.repo.join(format!("sdk/rust/{TARGET}.json"))
    }
    fn sysroot(&self) -> PathBuf {
        self.out.join("sysroot")
    }
    fn target_lib(&self) -> PathBuf {
        self.sysroot().join("lib/rustlib").join(TARGET).join("lib")
    }

    /// Everything that shapes the sysroot: this module, the target spec,
    /// the libc submodule commit and patch, the std overlay and patch, the
    /// toolchain, the Rust flags and the panic strategy.
    fn digest(&self) -> crate::Result<String> {
        let mut hash = Sha256::new();
        let mut add = |bytes: &[u8]| {
            hash.update(bytes);
            hash.update([0]);
        };
        add(include_bytes!("sysroot.rs"));
        for file in [self.libc_patch(), self.std_patch(), self.target_spec()] {
            add(&read(&file)?);
        }
        add(&output(Command::new("git").arg("-C").arg(self.libc_upstream()).args(["rev-parse", "HEAD"]))?);
        add(&output(Command::new("git").arg("-C").arg(self.libc_upstream()).args(["diff", "HEAD"]))?);
        let overlay = self.std_overlay();
        if overlay.is_dir() {
            let mut files = Vec::new();
            files_below(&overlay, &mut files)?;
            files.sort();
            for file in files {
                add(file.strip_prefix(&overlay).unwrap().to_string_lossy().as_bytes());
                add(&read(&file)?);
            }
        }
        add(&output(Command::new(&self.real_rustc).arg("-vV"))?);
        add(self.real_sysroot.to_string_lossy().as_bytes());
        for variable in ["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"] {
            add(std::env::var_os(variable).unwrap_or_default().to_string_lossy().as_bytes());
        }
        add(self.panic.as_bytes());
        Ok(format!("{:x}", hash.finalize()))
    }

    fn layout(&self, digest: &str) -> crate::Result<Layout> {
        let tool = |name: &str| self.real_sysroot.join("bin").join(name);
        // The identity Cargo fingerprints: the sysroot's inputs and this
        // program's source (build.rs), never checkout paths.
        let mut identity = Sha256::new();
        identity.update(b"kandelo-rust-build-machine-sdk-v1\0");
        identity.update(digest.as_bytes());
        identity.update([0]);
        identity.update(env!("KANDELO_RUSTC_SOURCE_DIGEST").as_bytes());
        Ok(Layout {
            rustc: self.real_rustc.clone(),
            rustdoc: tool("rustdoc"),
            clippy_driver: tool("clippy-driver"),
            cargo: find_on_path("cargo", &[])?.ok_or("cargo is not on PATH; run inside scripts/dev-shell.sh")?,
            sysroot: self.sysroot(),
            compiler: self.out.join(PROGRAM),
            compiler_cache: Some(self.out.join("compilers")),
            libc_port: self.sysroot().join("libc-kandelo"),
            crate_patches: self.repo.join("sdk/rust/crate-patches"),
            instrumenter: vec![
                "bash".into(),
                self.repo.join("scripts/run-wasm-fork-instrument.sh").display().to_string(),
            ],
            runner: Some(vec![
                "npx".into(),
                "tsx".into(),
                self.repo.join("examples/run-wasm.ts").display().to_string(),
            ]),
            native: false,
            panic_abort: self.panic == "abort",
            identity: Some(format!("{:x}", identity.finalize())),
        })
    }
}

/// Bring the sysroot in `out` up to date, install this program beside it,
/// and return its layout. One build per directory at a time: callers run
/// concurrently (separate Vitest files, every checkout sharing the default
/// directory), and a rebuild deletes what a peer may be reading. A waiter
/// takes the lock after its peer finished and finds the sysroot current. The
/// lock dies with its holder, so a killed build cannot wedge the next one.
pub fn ensure(out: &Path) -> crate::Result<Layout> {
    std::fs::create_dir_all(out).map_err(|error| format!("creating {}: {error}", out.display()))?;
    let out = std::fs::canonicalize(out).map_err(|error| error.to_string())?;
    let lock = std::fs::File::create(out.join(".lock"))
        .map_err(|error| format!("creating {}: {error}", out.join(".lock").display()))?;
    lock.lock().map_err(|error| format!("locking {}: {error}", out.display()))?;

    let repo = std::fs::canonicalize(repository()).map_err(|error| error.to_string())?;
    let panic = std::env::var("CARGO_PROFILE_RELEASE_PANIC").unwrap_or_else(|_| "abort".into());
    if !matches!(panic.as_str(), "abort" | "unwind") {
        return Err(format!("unsupported Rust panic strategy: {panic}"));
    }
    // The dev shell's rustc, never this program: a nested SDK build has the
    // SDK's compiler links first on PATH.
    let own = [
        std::env::current_exe().and_then(std::fs::canonicalize).ok(),
        std::fs::canonicalize(out.join(PROGRAM)).ok(),
    ];
    let path_rustc = find_on_path("rustc", &own)?
        .ok_or("rustc is not on PATH; run inside scripts/dev-shell.sh")?;
    let real_sysroot = PathBuf::from(
        String::from_utf8(output(Command::new(&path_rustc).args(["--print", "sysroot"]))?)
            .map_err(|error| error.to_string())?
            .trim(),
    );
    let inputs = Inputs {
        real_rustc: real_sysroot.join("bin/rustc"),
        real_sysroot,
        repo,
        out: out.clone(),
        panic,
    };
    if !inputs.real_rustc.is_file() {
        return Err(format!("no rustc at {}", inputs.real_rustc.display()));
    }
    if !inputs.libc_upstream().join("Cargo.toml").is_file() {
        return Err(format!(
            "sdk/rust/libc-upstream is not initialized; run: git submodule update --init {}",
            inputs.libc_upstream().display()
        ));
    }

    let digest = inputs.digest()?;
    let layout = inputs.layout(&digest)?;
    install(&inputs, &layout)?;
    let current = std::fs::read_to_string(out.join(STAMP)).ok().as_deref() == Some(digest.as_str())
        && has_libtest(&inputs.target_lib());
    if current {
        eprintln!("==> Rust sysroot at {} is up to date", out.display());
        return Ok(layout);
    }
    let _ = std::fs::remove_file(out.join(STAMP));
    assemble(&inputs, &layout)?;
    std::fs::write(out.join(STAMP), &digest).map_err(|error| error.to_string())?;
    eprintln!("==> Done.");
    Ok(layout)
}

/// Install this program as the SDK's rustc and describe the layout beside
/// it. Each is replaced only when it differs, and atomically: a peer
/// outside this lock may be running the old copy.
fn install(inputs: &Inputs, layout: &Layout) -> crate::Result<()> {
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    let bytes = read(&program)?;
    let description =
        serde_json::to_vec_pretty(layout).map_err(|error| error.to_string())?;
    for (name, contents, mode) in [(PROGRAM, &bytes, 0o755), (DESCRIPTION, &description, 0o644)] {
        let path = inputs.out.join(name);
        if std::fs::read(&path).ok().as_ref() == Some(contents) {
            continue;
        }
        let temporary = inputs.out.join(format!(".{name}.{}", std::process::id()));
        std::fs::write(&temporary, contents).map_err(|error| format!("writing {}: {error}", temporary.display()))?;
        set_mode(&temporary, mode)?;
        std::fs::rename(&temporary, &path).map_err(|error| format!("installing {}: {error}", path.display()))?;
    }
    Ok(())
}

fn assemble(inputs: &Inputs, layout: &Layout) -> crate::Result<()> {
    let sysroot = inputs.sysroot();
    eprintln!("==> Assembling sysroot at {} (from {})", sysroot.display(), inputs.real_sysroot.display());
    remove(&sysroot)?;
    let rustlib = sysroot.join("lib/rustlib");
    std::fs::create_dir_all(&rustlib).map_err(|error| error.to_string())?;
    // Mirror every rustlib entry by symlink except `src`, which is copied
    // writable.
    let real_rustlib = inputs.real_sysroot.join("lib/rustlib");
    for entry in std::fs::read_dir(&real_rustlib).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.file_name() == "src" {
            continue;
        }
        std::os::unix::fs::symlink(entry.path(), rustlib.join(entry.file_name()))
            .map_err(|error| error.to_string())?;
    }
    copy_tree(&real_rustlib.join("src"), &rustlib.join("src"), true)?;

    // Cargo hashes std's dependencies relative to the sysroot; keeping the
    // fork inside it avoids an absolute build-directory identity in crate
    // metadata.
    let fork = &layout.libc_port;
    eprintln!("==> Assembling forked libc = upstream + Kandelo patch -> {}", fork.display());
    copy_tree(&inputs.libc_upstream(), fork, false)?;
    remove(&fork.join(".git"))?;
    apply_patch(fork, &String::from_utf8_lossy(&read(&inputs.libc_patch())?)).map_err(|error| {
        format!(
            "{error}\nsdk/rust/libc-kandelo.patch does not apply to {}; refresh it for the pinned libc version",
            inputs.libc_upstream().display()
        )
    })?;
    // Existing Cargo patch configurations name this path.
    let link = inputs.out.join("libc-kandelo");
    remove(&link)?;
    std::os::unix::fs::symlink("sysroot/libc-kandelo", &link).map_err(|error| error.to_string())?;

    let library = rustlib.join("src/rust/library");
    let manifest = library.join("Cargo.toml");
    eprintln!("==> Pointing std's libc at the fork");
    let text = std::fs::read_to_string(&manifest)
        .map_err(|error| format!("reading {}: {error}", manifest.display()))?;
    std::fs::write(&manifest, patch_std_libc(&text, fork)?).map_err(|error| error.to_string())?;

    let overlay = inputs.std_overlay();
    if overlay.is_dir() {
        eprintln!("==> Applying std overlay from {}", overlay.display());
        copy_tree(&overlay, &library, false)?;
    }
    apply_patch(&library, &String::from_utf8_lossy(&read(&inputs.std_patch())?))
        .map_err(|error| format!("sdk/rust/std-kandelo.patch: {error}"))?;

    // Install the target spec where rustc finds it by name, then build std
    // for it once, selected BY NAME: rlibs record their target identity, and
    // an rlib built against the JSON path does not load into a by-name build
    // (E0461).
    let target_lib = inputs.target_lib();
    std::fs::create_dir_all(&target_lib).map_err(|error| error.to_string())?;
    let mut spec: serde_json::Value = serde_json::from_slice(&read(&inputs.target_spec())?)
        .map_err(|error| format!("{TARGET}.json: {error}"))?;
    spec["panic-strategy"] = inputs.panic.clone().into();
    std::fs::write(
        target_lib.parent().unwrap().join("target.json"),
        serde_json::to_string_pretty(&spec).map_err(|error| error.to_string())? + "\n",
    )
    .map_err(|error| error.to_string())?;

    eprintln!("==> Building std and libtest for {TARGET} into the sysroot");
    let build = inputs.out.join("std-build");
    remove(&build)?;
    std::fs::create_dir_all(build.join("src")).map_err(|error| error.to_string())?;
    std::fs::write(
        build.join("Cargo.toml"),
        format!(
            "[package]\nname = \"kandelo-std-build\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n\
             [profile.release]\npanic = \"{}\"\n\n[workspace]\n",
            inputs.panic
        ),
    )
    .map_err(|error| error.to_string())?;
    std::fs::write(build.join("src/lib.rs"), "").map_err(|error| error.to_string())?;
    let panic_crate = if inputs.panic == "abort" { "panic_abort" } else { "panic_unwind" };
    let mut cargo = Command::new(&layout.cargo);
    cargo
        .current_dir(&build)
        // Cargo names the libraries it built in these messages. The layout of
        // its build directory is not an interface.
        .args(["build", "--release", "--quiet", "--message-format=json-render-diagnostics", "-Z"])
        .arg(format!("build-std=std,test,{panic_crate}"))
        // Cargo's nightly default leaves crate metadata out of rlibs, in
        // .rmeta files beside them. Installed rlibs must be complete:
        // rustc refuses one with "only metadata stub found".
        .arg("-Zembed-metadata=yes")
        .args(["--target", TARGET, "--target-dir"])
        .arg(build.join("target"))
        .env("RUSTC", &layout.compiler)
        // An rlib build links nothing; say so for the record.
        .env(crate::PREPARE, "0");
    // Installed std rlibs must work with consumer profiles that enable LTO,
    // like upstream Rust targets. Cargo otherwise omits their LLVM bitcode
    // when this bootstrap crate itself builds without LTO.
    match std::env::var_os("CARGO_ENCODED_RUSTFLAGS").filter(|value| !value.is_empty()) {
        Some(flags) => {
            let mut flags = flags;
            flags.push("\u{1f}-Cembed-bitcode=yes");
            cargo.env("CARGO_ENCODED_RUSTFLAGS", flags);
        }
        None => {
            let mut flags = std::env::var_os("RUSTFLAGS").unwrap_or_default();
            if !flags.is_empty() {
                flags.push(" ");
            }
            flags.push("-Cembed-bitcode=yes");
            cargo.env("RUSTFLAGS", flags);
        }
    }
    let built = cargo
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|error| format!("starting cargo: {error}"))?;
    if !built.status.success() {
        return Err(format!("building std for {TARGET} failed ({})", built.status));
    }
    for path in target_rlibs(&built.stdout, &build.join("target").join(TARGET))? {
        let name = path.file_name().unwrap();
        std::fs::copy(&path, target_lib.join(name))
            .map_err(|error| format!("copying {}: {error}", path.display()))?;
    }
    // Do not publish a fresh stamp if the test harness was omitted.
    if !has_libtest(&target_lib) {
        return Err("libtest is missing from the built Rust sysroot".into());
    }
    remove(&build)?;
    Ok(())
}

/// The target rlibs a std build's Cargo messages report: those below the
/// target's directory, without the empty crate that requested the build.
/// (Host libraries, such as build scripts' dependencies, are elsewhere.)
fn target_rlibs(messages: &[u8], target: &Path) -> crate::Result<Vec<PathBuf>> {
    let mut rlibs = Vec::new();
    for line in messages.split(|byte| *byte == b'\n').filter(|line| line.starts_with(b"{")) {
        let message: serde_json::Value =
            serde_json::from_slice(line).map_err(|error| format!("reading Cargo's messages: {error}"))?;
        if message["reason"] != "compiler-artifact" || message["target"]["name"] == "kandelo_std_build" {
            continue;
        }
        let files = message["filenames"].as_array().into_iter().flatten();
        rlibs.extend(files.filter_map(|file| file.as_str()).map(PathBuf::from).filter(|file| {
            file.starts_with(target) && file.extension().is_some_and(|extension| extension == "rlib")
        }));
    }
    Ok(rlibs)
}

/// Insert `libc = { path = ... }` into library/Cargo.toml's existing
/// `[patch.crates-io]` section, after its `rustc-std-workspace-std` entry. A
/// second section would be a duplicate-key error.
fn patch_std_libc(manifest: &str, fork: &Path) -> crate::Result<String> {
    let entry = format!("libc = {{ path = {} }}", serde_json::to_string(&fork.to_string_lossy()).unwrap());
    let mut lines = Vec::new();
    let (mut in_patch, mut inserted) = (false, false);
    for line in manifest.lines() {
        if line.trim_start().starts_with("libc = { path =") {
            continue;
        }
        lines.push(line.to_owned());
        if line.trim() == "[patch.crates-io]" {
            in_patch = true;
        } else if in_patch && !inserted && line.trim_start().starts_with("rustc-std-workspace-std") {
            lines.push(entry.clone());
            inserted = true;
        }
    }
    if !inserted {
        return Err("could not find the [patch.crates-io] anchor in library/Cargo.toml".into());
    }
    Ok(lines.join("\n") + "\n")
}

fn has_libtest(directory: &Path) -> bool {
    std::fs::read_dir(directory).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with("libtest-") && name.ends_with(".rlib")
        })
    })
}

/// The first executable `name` on PATH that is none of `skip`.
fn find_on_path(name: &str, skip: &[Option<PathBuf>]) -> crate::Result<Option<PathBuf>> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH").unwrap_or_default();
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        let Ok(metadata) = std::fs::metadata(&candidate) else { continue };
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            continue;
        }
        let canonical = std::fs::canonicalize(&candidate).ok();
        if canonical.is_some() && skip.contains(&canonical) {
            continue;
        }
        return Ok(Some(candidate));
    }
    Ok(None)
}

fn output(command: &mut Command) -> crate::Result<Vec<u8>> {
    let result = command
        .output()
        .map_err(|error| format!("running {:?}: {error}", command.get_program()))?;
    if !result.status.success() {
        return Err(format!(
            "{:?} failed ({}): {}",
            command.get_program(),
            result.status,
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    Ok(result.stdout)
}

fn read(path: &Path) -> crate::Result<Vec<u8>> {
    std::fs::read(path).map_err(|error| format!("reading {}: {error}", path.display()))
}

fn files_below(directory: &Path, files: &mut Vec<PathBuf>) -> crate::Result<()> {
    for entry in std::fs::read_dir(directory).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.file_type().map_err(|error| error.to_string())?.is_dir() {
            files_below(&entry.path(), files)?;
        } else {
            files.push(entry.path());
        }
    }
    Ok(())
}

pub(crate) fn remove(path: &Path) -> crate::Result<()> {
    let result = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => Err(error),
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
    };
    result.map_err(|error| format!("removing {}: {error}", path.display()))
}

fn set_mode(path: &Path, mode: u32) -> crate::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|error| format!("setting the mode of {}: {error}", path.display()))
}

/// Copy `source` over `destination`, merging into existing directories.
/// `follow` copies what symlinks point at (the toolchain's read-only rust-src
/// is a tree of store links); otherwise symlinks are copied as links. Copies
/// are writable by their owner.
pub(crate) fn copy_tree(source: &Path, destination: &Path, follow: bool) -> crate::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = if follow { std::fs::metadata(source) } else { std::fs::symlink_metadata(source) }
        .map_err(|error| format!("reading {}: {error}", source.display()))?;
    if metadata.file_type().is_symlink() {
        remove(destination)?;
        let target = std::fs::read_link(source).map_err(|error| error.to_string())?;
        return std::os::unix::fs::symlink(target, destination).map_err(|error| error.to_string());
    }
    if metadata.is_dir() {
        std::fs::create_dir_all(destination)
            .map_err(|error| format!("creating {}: {error}", destination.display()))?;
        set_mode(destination, metadata.permissions().mode() & 0o7777 | 0o700)?;
        for entry in std::fs::read_dir(source).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let name: OsString = entry.file_name();
            copy_tree(&entry.path(), &destination.join(name), follow)?;
        }
        return Ok(());
    }
    if std::fs::symlink_metadata(destination).is_ok() {
        remove(destination)?;
    }
    std::fs::copy(source, destination)
        .map_err(|error| format!("copying {}: {error}", source.display()))?;
    set_mode(destination, metadata.permissions().mode() & 0o7777 | 0o200)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_paths_name_each_changed_file_once() {
        let patch = "header\n--- a/std/src/a.rs\t2026\n+++ b/std/src/a.rs\t2026\n@@ -1 +1 @@\n-x\n+y\n\
                     --- /dev/null\n+++ b/test/src/new.rs\n@@ -0,0 +1 @@\n+z\n\
                     --- a/std/src/a.rs\n+++ b/std/src/a.rs\n";
        assert_eq!(
            patch_paths(patch),
            [PathBuf::from("std/src/a.rs"), PathBuf::from("test/src/new.rs")]
        );
    }

    #[test]
    fn std_libc_patch_replaces_earlier_entries_and_needs_its_anchor() {
        let manifest = "[workspace]\n\n[patch.crates-io]\nlibc = { path = \"/old\" }\n\
                        rustc-std-workspace-core = { path = 'core' }\n\
                        rustc-std-workspace-std = { path = 'std' }\nother = 1\n";
        let patched = patch_std_libc(manifest, Path::new("/new fork")).unwrap();
        assert_eq!(
            patched,
            "[workspace]\n\n[patch.crates-io]\nrustc-std-workspace-core = { path = 'core' }\n\
             rustc-std-workspace-std = { path = 'std' }\nlibc = { path = \"/new fork\" }\nother = 1\n"
        );
        assert_eq!(patch_std_libc(&patched, Path::new("/new fork")).unwrap(), patched);
        assert!(patch_std_libc("[workspace]\n", Path::new("/fork")).is_err());
    }
}
