//! Finding the LLVM tools, sysroot and glue a build uses.
//!
//! This is the one part of the driver that differs between its two builds:
//! the build machine's SDK discovers a host LLVM installation and the
//! repository it builds from, while Kandelo's SDK has a fixed layout under
//! `/usr` (see `images/vfs/scripts/build-kandelo-sdk-zip.sh`). Both honour
//! the same `WASM_POSIX_*` overrides. Everything after discovery — the
//! compiler and linker jobs — is shared.

use crate::Result;
use crate::arch::{WasmArch, sysroot_dir};
use crate::flags::{CallTypesPlugin, join};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Toolchain {
    pub llvm_dir: String,
    pub lld_major: Option<u32>,
    pub cc: String,
    pub cxx: String,
    pub sysroot: String,
    pub glue_dir: String,
    /// The KandeloCallTypes plugin to load into C/C++ compiles, or `None` to
    /// compile without it. The compiler driver sets it; argument builders
    /// only read it.
    pub calltypes_plugin: Option<CallTypesPlugin>,
    /// The system's local header and library directories, searched after
    /// the caller's own and before the sysroot's (`LocalDirs`). Set only for
    /// a build for a Kandelo guest.
    pub local_dirs: LocalDirs,
}

/// The guest's local header directory, which a Unix compiler searches by
/// default: what the administrator, `make install` and Homebrew install
/// under `/usr/local` (docs/filesystem-layout.md).
pub const GUEST_LOCAL_INCLUDE_DIR: &str = "/usr/local/include";

/// The guest's local library directory, searched by default as
/// `GUEST_LOCAL_INCLUDE_DIR` is.
pub const GUEST_LOCAL_LIB_DIR: &str = "/usr/local/lib";

/// Where a build for a Kandelo guest finds the guest's `/usr/local/include`
/// and `/usr/local/lib`: after the caller's `-I`, `-isystem` and `-L`
/// directories and before the sysroot's, the headers as system headers.
///
/// WHY the libraries before the sysroot's, as the headers are: a program's
/// header and library then come from the same install. macOS and Linux
/// search `/usr/local/lib` after their own libraries, and their dynamic
/// loaders choose again when a program runs. Kandelo links statically, so
/// the library linked is the one the program runs. Homebrew's macOS-only
/// keg-only reasons don't apply here, so libxcrypt installs `crypt.h` and
/// `libcrypt.a` into `/usr/local` beside the sysroot's own, with a
/// different `struct crypt_data`.
///
/// WHY only for the guest: the directories belong to the system the
/// compiler runs on. Inside Kandelo that is the guest. A cross
/// build on the build machine builds for another system, so it must not
/// search the build machine's `/usr/local`; it searches neither. The build
/// machine's driver serving a delegated guest call (`crate::delegate`)
/// builds for the guest, so it searches the guest's directories at the host
/// paths its supervisor gives (`delegate::supervisor::LOCAL_DIRS_ENV`), and
/// omits one the guest holds nothing in and the host cannot reach.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalDirs {
    /// The guest's `/usr/local/include`, as this process reaches it.
    pub include: Option<String>,
    /// The guest's `/usr/local/lib`, as this process reaches it.
    pub lib: Option<String>,
    /// The library directories the guest's `LIBRARY_PATH` lists, as this
    /// process reaches them.
    pub library_path: Vec<String>,
}

/// The variable that lists directories a link searches after those named by
/// `-L`, as in clang and GCC. Clang reads it only when it builds for the
/// system it runs on.
pub const LIBRARY_PATH_ENV: &str = "LIBRARY_PATH";

/// The directories a `LIBRARY_PATH` value lists. As in clang and GCC, an
/// empty element is the working directory and an empty value lists nothing.
pub fn library_path_dirs(value: &str) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    value.split(':').map(|dir| if dir.is_empty() { "." } else { dir }.to_string()).collect()
}

fn find_library_path() -> Vec<String> {
    library_path_dirs(&std::env::var(LIBRARY_PATH_ENV).unwrap_or_default())
}

impl LocalDirs {
    /// The guest's own directories, by their guest paths.
    pub fn guest() -> LocalDirs {
        LocalDirs {
            include: Some(GUEST_LOCAL_INCLUDE_DIR.into()),
            lib: Some(GUEST_LOCAL_LIB_DIR.into()),
            library_path: Vec::new(),
        }
    }

    /// The directories a delegated call reaches, from the supervisor's
    /// `host=guest` lines (`delegate::supervisor::LOCAL_DIRS_ENV`).
    pub fn from_delegated_maps(maps: &str) -> LocalDirs {
        let host = |guest: &str| {
            maps.lines()
                .filter_map(|line| line.split_once('='))
                .find(|(_, g)| *g == guest)
                .map(|(host, _)| host.to_string())
        };
        LocalDirs {
            include: host(GUEST_LOCAL_INCLUDE_DIR),
            lib: host(GUEST_LOCAL_LIB_DIR),
            library_path: Vec::new(),
        }
    }
}

const REQUIRED_LLVM_TOOLS: &[&str] = &[
    "clang",
    "clang++",
    "llvm-ar",
    "llvm-ranlib",
    "llvm-nm",
    "wasm-ld",
];

fn has_required_llvm_tools(bin_dir: &str) -> bool {
    REQUIRED_LLVM_TOOLS
        .iter()
        .all(|tool| Path::new(&join(bin_dir, tool)).exists())
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

#[cfg(not(target_os = "kandelo"))]
mod discovery {
    use super::*;
    use crate::exec::run;
    use crate::node_path::{cwd, resolve};

    /// The SDK directory (`sdk/` in the repository): the driver is installed
    /// at `<sdk>/.build/bin/kandelo-cc`. `WASM_POSIX_SDK_ROOT` overrides it.
    pub fn sdk_root() -> Result<String> {
        if let Some(root) = env_nonempty("WASM_POSIX_SDK_ROOT") {
            return Ok(root);
        }
        let exe = std::env::current_exe()
            .and_then(|exe| exe.canonicalize())
            .map_err(|error| format!("cannot locate the SDK driver executable: {error}"))?;
        let root = exe
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .ok_or("the SDK driver executable is not inside an SDK directory")?;
        Ok(root.to_string_lossy().into_owned())
    }

    // Walk up from cwd because npm-link makes the SDK's repository whichever
    // worktree was linked, not the user's cwd.
    fn find_project_root() -> Option<String> {
        let mut dir = resolve(&cwd(), "");
        loop {
            if exists(&crate::node_path::join(&[
                &dir,
                "libc",
                "glue",
                "channel_syscall.c",
            ])) {
                return Some(dir);
            }
            let parent = crate::node_path::join(&[&dir, ".."]);
            if parent == dir {
                return None;
            }
            dir = parent;
        }
    }

    fn project_root_or_sdk() -> Result<String> {
        if let Some(root) = find_project_root() {
            return Ok(root);
        }
        let sdk = sdk_root()?;
        if exists(&crate::node_path::join(&[&sdk, "glue", "channel_syscall.c"])) {
            return Ok(sdk);
        }
        Ok(resolve(&sdk, ".."))
    }

    pub fn find_llvm_dir() -> Result<String> {
        // 1. Project-specific override — highest priority.
        if let Some(dir) = env_nonempty("WASM_POSIX_LLVM_DIR") {
            if has_required_llvm_tools(&dir) {
                return Ok(dir);
            }
            return Err(format!(
                "WASM_POSIX_LLVM_DIR=\"{dir}\" does not contain the required LLVM tools: {}",
                REQUIRED_LLVM_TOOLS.join(", ")
            ));
        }

        // 2. The Nix flake's shellHook exports LLVM_BIN (=${llvmTree}/bin) so
        //    build scripts can call $LLVM_BIN/clang directly; honour it so the
        //    driver resolves the same toolchain. LLVM_PREFIX is its parent.
        if let Some(bin) = env_nonempty("LLVM_BIN") {
            if has_required_llvm_tools(&bin) {
                return Ok(bin);
            }
        }
        if let Some(prefix) = env_nonempty("LLVM_PREFIX") {
            let bin = join(&prefix, "bin");
            if has_required_llvm_tools(&bin) {
                return Ok(bin);
            }
        }

        // 3. A complete LLVM bin directory on PATH. Some Nix clang packages put
        //    a clang-only directory before the combined llvmTree.
        let path = std::env::var("PATH").unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        for dir in path.split(':').filter(|d| !d.is_empty()) {
            if !seen.insert(dir) {
                continue;
            }
            if has_required_llvm_tools(dir) {
                let test = run(
                    &join(dir, "clang"),
                    &[
                        "--target=wasm32-unknown-unknown",
                        "-x",
                        "c",
                        "-c",
                        "-o",
                        "/dev/null",
                        "/dev/null",
                    ]
                    .map(String::from),
                    None,
                );
                if test.exit_code == 0 {
                    return Ok(dir.to_string());
                }
            }
        }

        // Linux: scan /usr/lib/llvm-* for the highest version.
        if let Ok(entries) = std::fs::read_dir("/usr/lib") {
            let mut names: Vec<String> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("llvm-"))
                .collect();
            names.sort();
            for name in names.iter().rev() {
                let bin = crate::node_path::join(&["/usr/lib", name, "bin"]);
                if has_required_llvm_tools(&bin) {
                    return Ok(bin);
                }
            }
        }

        Err("Could not find a wasm32-capable LLVM/clang installation.\n\
             Install LLVM via:\n  macOS:  brew install llvm\n  Ubuntu: apt install llvm clang lld\n\
             Or set WASM_POSIX_LLVM_DIR to your LLVM bin directory."
            .into())
    }

    pub fn find_sysroot(arch: WasmArch) -> Result<String> {
        if let Some(sysroot) = env_nonempty("WASM_POSIX_SYSROOT") {
            return Ok(sysroot);
        }
        Ok(resolve(&project_root_or_sdk()?, sysroot_dir(arch)))
    }

    /// The SDK's autoconf cross-compilation cache, if present.
    pub fn sdk_config_site() -> Result<Option<String>> {
        let site = resolve(&sdk_root()?, "config.site");
        Ok(exists(&site).then_some(site))
    }

    pub fn find_glue_dir() -> Result<String> {
        if let Some(glue) = env_nonempty("WASM_POSIX_GLUE_DIR") {
            return Ok(glue);
        }
        Ok(crate::node_path::join(&[
            &project_root_or_sdk()?,
            "libc",
            "glue",
        ]))
    }

    /// Does this driver build for a Kandelo guest? Only when the delegation
    /// supervisor started it to serve a guest's call; otherwise it is a
    /// cross build.
    pub fn builds_for_guest() -> bool {
        std::env::var_os(crate::delegate::supervisor::DELEGATED_ENV).is_some()
    }

    /// The guest's local directories (`LocalDirs`): those the supervisor
    /// names for a delegated call, with `LIBRARY_PATH` as the supervisor
    /// translated it, and none for a cross build.
    pub fn find_local_dirs() -> LocalDirs {
        if !builds_for_guest() {
            return LocalDirs::default();
        }
        let maps = std::env::var(crate::delegate::supervisor::LOCAL_DIRS_ENV).unwrap_or_default();
        LocalDirs { library_path: find_library_path(), ..LocalDirs::from_delegated_maps(&maps) }
    }
}

#[cfg(target_os = "kandelo")]
mod discovery {
    use super::*;

    /// Kandelo's SDK layout: `kandelo-sdk.zip` mounted at `/usr`.
    const LLVM_DIR: &str = "/usr/lib/llvm/bin";
    const SDK_DIR: &str = "/usr/lib/kandelo/wasm32posix";
    const GUEST_SYSROOT: &str = "/usr";

    pub fn find_llvm_dir() -> Result<String> {
        let dir = env_nonempty("WASM_POSIX_LLVM_DIR").unwrap_or_else(|| LLVM_DIR.into());
        if has_required_llvm_tools(&dir) {
            return Ok(dir);
        }
        Err(format!(
            "{dir} does not contain the required LLVM tools: {}",
            REQUIRED_LLVM_TOOLS.join(", ")
        ))
    }

    /// WHY `/usr` for wasm32: Kandelo is the system these programs run on,
    /// so its C library's headers and libraries are in `/usr/include` and
    /// `/usr/lib`, where a Unix system keeps them and build systems look
    /// for them (CMake's `find_path()` searches `/usr/include`). wasm64 is
    /// a second target here, so its sysroot stays in the SDK directory.
    pub fn find_sysroot(arch: WasmArch) -> Result<String> {
        Ok(env_nonempty("WASM_POSIX_SYSROOT").unwrap_or_else(|| match arch {
            WasmArch::Wasm32 => GUEST_SYSROOT.into(),
            WasmArch::Wasm64 => join(SDK_DIR, sysroot_dir(arch)),
        }))
    }

    /// The SDK's autoconf cross-compilation cache, if present.
    pub fn sdk_config_site() -> Result<Option<String>> {
        let site = join(SDK_DIR, "config.site");
        Ok(exists(&site).then_some(site))
    }

    pub fn find_glue_dir() -> Result<String> {
        Ok(env_nonempty("WASM_POSIX_GLUE_DIR").unwrap_or_else(|| join(SDK_DIR, "glue")))
    }

    /// The driver inside Kandelo always builds for the guest it runs in.
    pub fn builds_for_guest() -> bool {
        true
    }

    /// The guest's local directories (`LocalDirs`), by their own paths.
    pub fn find_local_dirs() -> LocalDirs {
        LocalDirs { library_path: find_library_path(), ..LocalDirs::guest() }
    }
}

pub use discovery::*;

/// The file in the glue directory holding the program ABI-contract digest,
/// generated by `xtask dump-abi` from `abi/snapshot.json`.
pub const ABI_CONTRACT_FILE: &str = "kandelo-abi-contract.txt";

/// The program ABI-contract digest of the glue this SDK links into every
/// executable: what the driver stamps as `kandelo.abi.contract` on programs and
/// libraries.
///
/// WHY from the glue directory: the glue binds a program to the program
/// surface, and both SDKs ship it (the repository's `libc/glue`, and
/// `/usr/lib/kandelo/<arch>/glue` inside Kandelo). A glue directory without
/// the file predates stamping at link time; failing names that instead of
/// producing a program that the kernel refuses.
pub fn read_abi_contract_digest(glue_dir: &str) -> Result<[u8; 32]> {
    let path = join(glue_dir, ABI_CONTRACT_FILE);
    let text = std::fs::read_to_string(&path).map_err(|error| {
        format!("cannot read the SDK's program ABI-contract digest {path}: {error}")
    })?;
    parse_abi_contract_digest(&text)
        .ok_or_else(|| format!("{path} must hold 64 lowercase hexadecimal digits"))
}

/// The digest in a `kandelo-abi-contract.txt`: 64 lowercase hex digits and
/// an optional final newline.
pub fn parse_abi_contract_digest(text: &str) -> Option<[u8; 32]> {
    let hex = text.strip_suffix('\n').unwrap_or(text).as_bytes();
    if hex.len() != 64
        || !hex
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return None;
    }
    let mut digest = [0u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        let pair = std::str::from_utf8(&hex[index * 2..index * 2 + 2]).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(digest)
}

pub fn validate_sysroot(sysroot: &str) -> Result<()> {
    if !exists(&join(&join(sysroot, "lib"), "libc.a")) {
        return Err(format!(
            "Sysroot not found at {sysroot}\nRun scripts/build-musl.sh first."
        ));
    }
    Ok(())
}

/// The major version wasm-ld reports (`LLD <n>`).
pub fn resolve_lld_major(llvm_dir: &str) -> Result<u32> {
    let result = crate::exec::run(&join(llvm_dir, "wasm-ld"), &["--version".to_string()], None);
    let text = format!("{}\n{}", result.stdout, result.stderr);
    let major = lld_major_from_version(&text);
    match major {
        Some(major) if result.exit_code == 0 => Ok(major),
        _ => Err(format!("Could not determine wasm-ld version in {llvm_dir}")),
    }
}

/// The first `\bLLD\s+(\d+)` (case-insensitive) in `text`.
fn lld_major_from_version(text: &str) -> Option<u32> {
    let bytes = text.as_bytes();
    for at in 0..bytes.len().saturating_sub(2) {
        if !bytes[at..at + 3].eq_ignore_ascii_case(b"lld") {
            continue;
        }
        if at > 0 && (bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_') {
            continue;
        }
        let mut i = at + 3;
        let spaces = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == spaces {
            continue;
        }
        let digits = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i > digits {
            return text[digits..i].parse().ok();
        }
    }
    None
}

pub fn resolve_toolchain(arch: WasmArch) -> Result<Toolchain> {
    let llvm_dir = find_llvm_dir()?;
    let sysroot = find_sysroot(arch)?;
    let glue_dir = find_glue_dir()?;
    validate_sysroot(&sysroot)?;
    Ok(Toolchain {
        cc: join(&llvm_dir, "clang"),
        cxx: join(&llvm_dir, "clang++"),
        llvm_dir,
        lld_major: None,
        sysroot,
        glue_dir,
        calltypes_plugin: None,
        local_dirs: find_local_dirs(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_path_elements() {
        assert_eq!(library_path_dirs(""), Vec::<String>::new());
        assert_eq!(library_path_dirs("/a:b"), ["/a", "b"]);
        assert_eq!(library_path_dirs("/a::/b:"), ["/a", ".", "/b", "."]);
    }

    #[test]
    fn a_delegated_call_reaches_only_the_local_dirs_its_supervisor_names() {
        let both = "/host/prefix/include=/usr/local/include\n/host/prefix/lib=/usr/local/lib";
        assert_eq!(
            LocalDirs::from_delegated_maps(both),
            LocalDirs {
                include: Some("/host/prefix/include".into()),
                lib: Some("/host/prefix/lib".into()),
                library_path: Vec::new(),
            }
        );
        assert_eq!(
            LocalDirs::from_delegated_maps("/host/prefix/lib=/usr/local/lib"),
            LocalDirs {
                include: None,
                lib: Some("/host/prefix/lib".into()),
                library_path: Vec::new(),
            }
        );
        // Only the guest's local directories: no other line names one.
        assert_eq!(
            LocalDirs::from_delegated_maps("/host/usr/include=/usr/include\n/host=/usr/local"),
            LocalDirs::default()
        );
        assert_eq!(LocalDirs::from_delegated_maps(""), LocalDirs::default());
    }

    #[test]
    fn lld_version() {
        assert_eq!(
            lld_major_from_version("LLD 21.1.7 (compatible with GNU linkers)"),
            Some(21)
        );
        assert_eq!(
            lld_major_from_version("LLD 23.1.3 (compatible with GNU linkers)"),
            Some(23)
        );
        assert_eq!(lld_major_from_version("LLD 23.1.3\n"), Some(23));
        assert_eq!(lld_major_from_version("Homebrew LLD 22.0.0"), Some(22));
        assert_eq!(lld_major_from_version("wasm-ld version"), None);
    }
}
