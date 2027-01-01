//! The compiler driver: from a caller's `cc` command to the clang and
//! wasm-ld jobs that build a Kandelo program, and the post-link step that
//! leaves each module with exactly the facts and optimization it needs.

use crate::Result;
use crate::arch::{Language, WasmArch, target_triple};
use crate::exec::{
    RunResult, Started, run, run_passthrough, run_passthrough_capturing_stderr, run_without_env,
    start,
};
use crate::flags::{
    DEFAULT_MAIN_THREAD_STACK_SIZE, DEFAULT_MAX_MEMORY_SIZE, MAX_MAIN_THREAD_STACK_SIZE,
    ParsedArgs, ResponseFileContents, THREAD_SLOT_NONE, THREAD_SLOT_USE_HOST_DEFAULT,
    calltypes_plugin_flags, compile_flags, compiles_cxx, cxx_compile_flags,
    default_visibility_flags, expand_response_files, filter_args, function_table_base,
    host_imports_allowance, infer_thread_slot_declaration, join, link_flags, needs_linking,
    parse_args, read_text_file, requested_stack_size, requests_cfi, shared_link_flags,
    thread_slot_declaration_define, tokenize_gnu_response_file,
};
use crate::node_path::{self, basename, cwd, is_absolute, resolve};
use crate::toolchain::{Toolchain, read_abi_contract_digest, resolve_lld_major};
use crate::wasm::{
    CALLTYPES_SECTION, exports_function_with_prefix, imports_function, is_relocatable,
    is_wasm_module, library_cxx_use, with_abi_contract_section, with_code_hash_section,
    with_memory_init_export, without_custom_section,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const STABLE_SDK_SOURCE_ROOT: &str = "/usr/src/kandelo-sdk";

fn source_prefix_map_flags(source: &str, destination: &str) -> Vec<String> {
    vec![
        format!("-ffile-prefix-map={source}={destination}"),
        format!("-fdebug-prefix-map={source}={destination}"),
        format!("-fmacro-prefix-map={source}={destination}"),
    ]
}

fn sdk_source_prefix_map_flags(toolchain: &Toolchain, arch: WasmArch) -> Vec<String> {
    let sysroot_name = match arch {
        WasmArch::Wasm64 => "sysroot64",
        WasmArch::Wasm32 => "sysroot",
    };
    let mut flags = source_prefix_map_flags(
        &toolchain.glue_dir,
        &format!("{STABLE_SDK_SOURCE_ROOT}/libc/glue"),
    );
    // WHY only the headers: they are the sysroot's only sources, and in the
    // guest the wasm32 sysroot is `/usr`, whose `lib` also holds clang's
    // resource directory, the glue and other programs' files.
    flags.extend(source_prefix_map_flags(
        &format!("{}/include", toolchain.sysroot),
        &format!("{STABLE_SDK_SOURCE_ROOT}/{sysroot_name}/include"),
    ));
    flags
}

/// Where Kandelo installs clang's resource directory (its builtin headers),
/// followed by the clang major version, as `/usr/lib/llvm/lib/clang/23`.
const GUEST_CLANG_RESOURCE_PARENT: &str = "/usr/lib/llvm/lib/clang";

/// Map clang's resource directory to the guest's, for a compile that may
/// emit debug information.
///
/// WHY: DWARF names every header a compile included, and clang's builtin
/// headers (`stddef.h`, `stdarg.h`, ...) live in its resource directory,
/// which on the build machine is a host path such as
/// `/nix/store/<hash>-clang-23.1.3-lib/lib/clang/23`. Unmapped, it puts a
/// build-machine path in every `-g` program, which differs between hosts
/// and differs from the same program compiled inside Kandelo. The guest's
/// clang already uses the guest path, and a delegated run maps it the same
/// way (`crate::delegate`), so `-g` objects are the same on both systems.
///
/// Finding the directory runs `clang -print-resource-dir` (about 30 ms), so
/// only a compile whose arguments might ask for debug information pays for
/// it: one with any `-g` option, or a response file that might hold one.
/// Without debug information no output records the resource directory.
#[cfg(not(target_os = "kandelo"))]
fn clang_resource_prefix_map_flags(toolchain: &Toolchain, args: &[String]) -> Vec<String> {
    if !args.iter().any(|arg| arg.starts_with("-g") || arg.starts_with('@')) {
        return Vec::new();
    }
    // One driver run may build several argument lists; probe each compiler
    // once.
    static RESOURCE_DIRS: std::sync::Mutex<Vec<(String, Option<String>)>> =
        std::sync::Mutex::new(Vec::new());
    let mut known = RESOURCE_DIRS.lock().unwrap_or_else(|poison| poison.into_inner());
    let resource_dir = match known.iter().find(|(cc, _)| *cc == toolchain.cc) {
        Some((_, dir)) => dir.clone(),
        None => {
            let probe = run(&toolchain.cc, &["-print-resource-dir".to_string()], None);
            let dir = probe.stdout.trim();
            let dir = (probe.exit_code == 0 && is_absolute(dir)).then(|| dir.to_string());
            known.push((toolchain.cc.clone(), dir.clone()));
            dir
        }
    };
    drop(known);
    let Some(dir) = resource_dir else {
        return Vec::new();
    };
    let Some(major) = Path::new(&dir).file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let destination = format!("{GUEST_CLANG_RESOURCE_PARENT}/{major}");
    if dir == destination {
        return Vec::new();
    }
    source_prefix_map_flags(&dir, &destination)
}

#[cfg(target_os = "kandelo")]
fn clang_resource_prefix_map_flags(_: &Toolchain, _: &[String]) -> Vec<String> {
    Vec::new()
}

const STABLE_BUILD_SOURCE_ROOT: &str = "/usr/src/kandelo-build";

fn absolute_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| is_absolute(value))
}

fn is_package_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

/// During a package build the local-build engine sets WASM_POSIX_DEP_WORK_DIR
/// to the recipe's per-build work directory. Its absolute path embeds the
/// build scratch location and a process-PID-suffixed component, so it varies
/// with the build location and on every rebuild. That path leaks into DWARF,
/// `__FILE__`, assertion strings, and similar. Map it to a stable destination
/// so binaries stay path-independent; doing it here, in the one driver every
/// C/C++ compile flows through, covers each package without per-recipe flags.
///
/// Two maps, from least to most specific (a later -ffile-prefix-map wins for
/// an overlapping path):
///   1. the source-only cache root, under which dependency install dirs live
///      (`<root>/source-only-v1/compiled/programs/<dep>-<key>/…`);
///   2. this package's work dir, keyed by package name and mapped last so it
///      takes precedence and strips the PID-suffixed component.
fn recipe_work_prefix_map_flags() -> Vec<String> {
    let mut flags = Vec::new();
    if let Some(cache_root) = absolute_env("WASM_POSIX_SOURCE_ONLY_CACHE_ROOT") {
        flags.extend(source_prefix_map_flags(
            &cache_root,
            &format!("{STABLE_BUILD_SOURCE_ROOT}-deps"),
        ));
    }
    if let Some(work_dir) = absolute_env("WASM_POSIX_DEP_WORK_DIR") {
        let destination = match std::env::var("WASM_POSIX_DEP_NAME") {
            Ok(name) if is_package_name(&name) => format!("{STABLE_BUILD_SOURCE_ROOT}/{name}"),
            _ => STABLE_BUILD_SOURCE_ROOT.to_string(),
        };
        flags.extend(source_prefix_map_flags(&work_dir, &destination));
    }
    flags
}

/// The host-to-guest maps of a delegated run (`crate::delegate`): when the
/// build machine runs this tool for a Kandelo guest, debug info and
/// `__FILE__` name the guest's paths, as the guest's own compile would.
/// Only the build machine's driver reads them; the supervisor that sets them
/// builds the tool's environment itself.
#[cfg(not(target_os = "kandelo"))]
fn delegated_prefix_maps() -> Vec<(String, String)> {
    let maps = std::env::var(crate::delegate::supervisor::PREFIX_MAPS_ENV).unwrap_or_default();
    maps.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(host, guest)| (host.into(), guest.into()))
        .collect()
}

#[cfg(target_os = "kandelo")]
fn delegated_prefix_maps() -> Vec<(String, String)> {
    Vec::new()
}

fn delegated_prefix_map_flags() -> Vec<String> {
    delegated_prefix_maps()
        .iter()
        .flat_map(|(host, guest)| source_prefix_map_flags(host, guest))
        .collect()
}

/// Libraries record run paths of the guest. A delegated link follows them to
/// the libraries that a linked library needs, at the host paths of the same
/// directories. wasm-ld takes the first map that matches, so the longest
/// guest path comes first.
fn library_path_map_flags(mut maps: Vec<(String, String)>) -> Vec<String> {
    maps.retain(|(host, guest)| host != guest);
    maps.sort_by_key(|(_, guest)| std::cmp::Reverse(guest.len()));
    maps.iter()
        .flat_map(|(host, guest)| ["-Xlinker".into(), format!("--kandelo-path-map={guest}={host}")])
        .collect()
}

/// Decode a response file as LLVM does: UTF-16 with a byte-order mark,
/// otherwise UTF-8.
pub fn decode_llvm_response_file(bytes: &[u8]) -> Result<String> {
    let utf16 = |body: &[u8], little: bool, name: &str| -> Result<String> {
        if body.len() % 2 != 0 {
            return Err(format!("odd-length {name} response file"));
        }
        let units: Vec<u16> = body
            .chunks_exact(2)
            .map(|pair| {
                if little {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                }
            })
            .collect();
        String::from_utf16(&units).map_err(|_| format!("invalid {name} response file"))
    };
    if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xfe {
        return utf16(&bytes[2..], true, "UTF-16LE");
    }
    if bytes.len() >= 2 && bytes[0] == 0xfe && bytes[1] == 0xff {
        return utf16(&bytes[2..], false, "UTF-16BE");
    }
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn read_llvm_response_file(path: &str, working_directory: &str) -> Option<ResponseFileContents> {
    let resolved = resolve(working_directory, path);
    let contents = decode_llvm_response_file(&std::fs::read(&resolved).ok()?).ok()?;
    let identity = std::fs::canonicalize(&resolved)
        .ok()?
        .to_string_lossy()
        .into_owned();
    Some(ResponseFileContents { contents, identity })
}

/// What an executable link needs prepared before its arguments are built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkerPreparation {
    /// The command links nothing after all (a response file held only
    /// compile flags).
    NoLink,
    ExecutableLink {
        main_thread_stack_size_bytes: u64,
        /// The caller chose the stack size, rather than getting the SDK's
        /// default.
        stack_size_requested: bool,
        function_table_base: u64,
    },
}

/// The internal-only third state: the provisional trace
/// `prepare_executable_linker` takes to discover what the caller asked for.
/// That trace must never inject a stack-size or table-base flag of its own —
/// it would sit after, and so override, any real request forwarded from the
/// caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Preparation {
    Prepared(LinkerPreparation),
    MeasureOnly,
}

fn is_pinned_linker(actual: Option<&str>, linker_path: &str) -> bool {
    let Some(actual) = actual else { return false };
    if actual == linker_path {
        return true;
    }
    match (
        std::fs::canonicalize(actual),
        std::fs::canonicalize(linker_path),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn executable_name(path: &str) -> &str {
    let name = basename(path);
    match name
        .len()
        .checked_sub(4)
        .and_then(|stem| Some((stem, name.get(stem..)?)))
    {
        Some((stem, suffix)) if suffix.eq_ignore_ascii_case(".exe") => &name[..stem],
        _ => name,
    }
}

fn is_wasm_opt_name(name: &str) -> bool {
    match name.strip_prefix("wasm-opt") {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix('-')
            .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())),
        None => false,
    }
}

fn is_wasm_opt_job(args: &[String]) -> bool {
    is_wasm_opt_name(executable_name(args.first().map_or("", String::as_str)))
}

/// A job that makes an object: clang compiles with `-cc1` and assembles with
/// `-cc1as`.
fn is_compile_job(args: &[String]) -> bool {
    args.get(1).is_some_and(|a| a == "-cc1" || a == "-cc1as")
}

fn is_expected_non_linker_job(args: &[String]) -> bool {
    // Wrapped LLVM installations may schedule Binaryen after wasm-ld. It is a
    // post-link transform, not a second or replacement linker job.
    is_compile_job(args) || is_wasm_opt_job(args)
}

fn clang_trace_commands(
    trace: &str,
    accepts_first_line: &dyn Fn(&[String], &str) -> bool,
) -> Result<Vec<String>> {
    let chars: Vec<char> = trace.chars().collect();
    let len = chars.len();
    let mut commands = Vec::new();
    let mut offset = 0;

    while offset < len {
        let physical_line_end = chars[offset..]
            .iter()
            .position(|&c| c == '\n')
            .map(|p| p + offset);
        let first_line_end = physical_line_end.unwrap_or(len);
        let first_line: String = chars[offset..first_line_end].iter().collect();
        let first_line_args = tokenize_gnu_response_file(&first_line);
        if !accepts_first_line(&first_line_args, &first_line) {
            offset = physical_line_end.map_or(len, |end| end + 1);
            continue;
        }

        let mut quote: Option<char> = None;
        let mut end = offset;
        while end < len {
            let c = chars[end];
            if c == '\\' && end + 1 < len {
                end += 2;
                continue;
            }
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
                end += 1;
                continue;
            }
            if c == '"' || c == '\'' {
                quote = Some(c);
                end += 1;
                continue;
            }
            if c == '\n' {
                break;
            }
            end += 1;
        }
        if quote.is_some() {
            return Err("clang -### emitted an unterminated quoted command".into());
        }

        commands.push(chars[offset..end.min(len)].iter().collect());
        offset = if end < len { end + 1 } else { end };
    }

    Ok(commands)
}

/// A job line of a `clang -###` trace: indented, quoted, absolute program.
fn is_job_line(args: &[String], first_line: &str) -> bool {
    let indent = first_line.len() - first_line.trim_start_matches([' ', '\t']).len();
    indent > 0
        && first_line[indent..].starts_with(['"', '\''])
        && args.first().is_some_and(|program| is_absolute(program))
}

/// The jobs of a `clang -###` trace, tokenized.
fn traced_jobs(trace: &str) -> Result<Vec<Vec<String>>> {
    Ok(clang_trace_commands(trace, &is_job_line)?
        .iter()
        .map(|line| tokenize_gnu_response_file(line))
        .collect())
}

pub fn linker_args_from_clang_trace(trace: &str, linker_path: &str) -> Result<Option<Vec<String>>> {
    let jobs = traced_jobs(trace)?;
    if jobs.is_empty() {
        return Err("clang -### emitted no recognizable jobs".into());
    }
    fn program(args: &[String]) -> Option<&str> {
        args.first().map(String::as_str)
    }
    let matches: Vec<&Vec<String>> = jobs
        .iter()
        .filter(|args| is_pinned_linker(program(args), linker_path))
        .collect();
    let unexpected = jobs
        .iter()
        .filter(|args| {
            !is_pinned_linker(program(args), linker_path) && !is_expected_non_linker_job(args)
        })
        .count();
    if matches.len() > 1 || unexpected > 0 {
        return Err(format!(
            "clang -### emitted {} commands for the pinned linker {linker_path}; expected exactly one",
            matches.len()
        ));
    }
    match matches.first() {
        Some(linker) => Ok(Some(linker[1..].to_vec())),
        None => {
            if !jobs.iter().any(|args| is_compile_job(args)) {
                return Err("clang -### emitted no compiler or pinned linker jobs".into());
            }
            Ok(None)
        }
    }
}

pub fn working_directory_from_clang_trace(
    trace: &str,
    initial_working_directory: &str,
) -> Result<String> {
    let mut traced: HashSet<String> = HashSet::new();

    // The provisional argv always adds absolute glue C sources, so an
    // executable link, including an object-only user link, emits cc1 jobs.
    // Clang's driver (Clang::ConstructJob in clang/lib/Driver/ToolChains/
    // Clang.cpp) constructs this exact slot by pushing -resource-dir, its
    // value, and then Args.AddLastArg(OPT_working_directory), before
    // preprocessing and -Xclang arguments. This is the effective driver cwd
    // even when a config file or CCC_OVERRIDE_OPTIONS supplied it.
    let has_cc1 = |args: &[String], _: &str| args.iter().any(|a| a == "-cc1");
    for command in clang_trace_commands(trace, &has_cc1)? {
        let args = tokenize_gnu_response_file(&command);
        let Some(index) = args
            .iter()
            .position(|a| a == "-resource-dir")
            .filter(|i| args.get(i + 1).is_some())
        else {
            return Err("clang -### cc1 command omitted its driver resource-directory slot".into());
        };
        let following = index + 2;
        match args.get(following).map(String::as_str) {
            Some("-working-directory") => match args.get(following + 1) {
                Some(value) if !value.is_empty() => {
                    traced.insert(resolve(initial_working_directory, value));
                }
                _ => {
                    return Err(
                        "clang -### emitted a malformed driver working-directory slot".into(),
                    );
                }
            },
            Some(other) if other.starts_with("-working-directory") => {
                return Err("clang -### emitted an ambiguous driver working-directory slot".into());
            }
            _ => {
                traced.insert(resolve(initial_working_directory, ""));
            }
        }
    }
    if traced.len() != 1 {
        return Err("clang -### did not emit one consistent driver working directory".into());
    }
    Ok(traced.into_iter().next().expect("one directory"))
}

/// The link-time glue of an executable link, as sources or as the objects
/// compiled from them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Glue {
    /// Linked as objects ahead of crt1.o and the caller's inputs, in this
    /// order: the syscall channel and compiler-rt builtins, and the C++
    /// runtime entry (`cxxrt_entry.cpp`) when the link includes libc++abi.
    pub leading: Vec<String>,
    /// Executable lookup and named loading are separate lazy members.
    /// See `loader_position` for where they precede the musl archives.
    pub loader: Vec<String>,
    /// Linked lazily after the caller's inputs and the C++ libraries, ahead
    /// of libc.a: the minimal C++ runtime fallback (`cxxrt.c`), used only
    /// for what libc++ and libc++abi did not define.
    pub fallback: Vec<String>,
    /// The generated definitions of the declared fictions
    /// (`crate::fictions`), linked lazily ahead of crt1.o and the caller's
    /// inputs: a member is used only when the program refers to what it
    /// defines, and then in place of the SDK library's truthful definition
    /// (lld keeps the first lazy definition of a symbol).
    pub fictions: Vec<String>,
    /// The SDK libraries the fictions' definitions call, linked after the
    /// caller's inputs.
    pub fiction_libraries: Vec<String>,
}

/// The glue source that installs the C++ runtime's language entries.
pub const CXX_ENTRY_GLUE: &str = "cxxrt_entry.cpp";

/// Link-time libc glue sources, in link order.
pub fn glue_sources(toolchain: &Toolchain, cxx_runtime: bool) -> Glue {
    let mut leading = vec!["channel_syscall.c", "compiler_rt.c"];
    if cxx_runtime {
        leading.push(CXX_ENTRY_GLUE);
    }
    let path = |name: &&str| join(&toolchain.glue_dir, name);
    Glue {
        leading: leading.iter().map(path).collect(),
        loader: ["dynsym.c", "dlopen.c"].iter().map(path).collect(),
        fallback: ["cxxrt.c"].iter().map(path).collect(),
        ..Glue::default()
    }
}

/// The language a caller's `-x` gives the files after these arguments, or
/// none if there is no `-x` or the last one is `none`.
fn forced_language(args: &[String]) -> Option<&str> {
    let mut language = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-x" => language = args.next().map(String::as_str),
            // The next argument is a value, whatever it looks like.
            "-Xclang" | "-Xlinker" | "-Xpreprocessor" | "-Xassembler" | "-o" => _ = args.next(),
            _ => language = arg.strip_prefix("-x").or(language),
        }
    }
    language.filter(|language| *language != "none")
}

/// The run path of a link whose command line gives none: the directories,
/// joined with `:`, where the program looks for its shared libraries.
///
/// WHY: builds written for other systems expect it. GNU ld reads it, which is
/// the default linker of most Linux distributions, NetBSD and DragonFly BSD,
/// and so do the linkers of Solaris and illumos. It lets whoever runs a build
/// say where libraries are without changing each link command. Homebrew's
/// formula tests on Linux do: they build a program with a library outside the
/// default directories. LLVM's linker, which Kandelo uses, ignores it, as on
/// FreeBSD and OpenBSD, so such a program would link and then fail to start.
/// macOS has no need of it, because a library there records its own path.
pub(crate) const RUN_PATH_ENV: &str = "LD_RUN_PATH";

/// The `-rpath` options [`RUN_PATH_ENV`] stands for. An `-rpath` on the command
/// line replaces it, as with GNU ld and the Solaris linker.
fn run_path_flags(filtered: &[String], run_path: Option<&str>) -> Vec<String> {
    let given = filtered.iter().any(|arg| {
        let words = arg.strip_prefix("-Wl,").unwrap_or(arg);
        words.split(',').any(|word| word == "-rpath")
    });
    match run_path {
        Some(run_path) if !given => run_path
            .split(':')
            .filter(|dir| !dir.is_empty())
            .flat_map(|dir| ["-Xlinker", "-rpath", "-Xlinker", dir].map(String::from))
            .collect(),
        _ => Vec::new(),
    }
}

/// Where the dlopen loader goes among the caller's link inputs: just
/// before the caller's own libc (`-lc`, `-l c`, `-l:libc.a` or a path to a
/// `libc.a`), or `None` when the caller does not name libc, in which case
/// the loader follows the caller's inputs. A caller's libc would otherwise
/// offer musl's static dlopen stubs first, and the linker extracts the
/// first lazy definition of a symbol it sees: librsvg's pkg-config file
/// adds -lc, and cargo's link did the same.
///
/// [RUNTIME-WORKAROUND: WASM-LD-LAZY-SIGNATURE-MISMATCH] The loader is not
/// simply placed ahead of every caller input. When a lazy definition
/// (archive member or --start-lib object) precedes an undefined reference
/// with a different signature, wasm-ld 23 extracts it without its
/// signature check and emits a direct call with the wrong arguments, an
/// invalid module. Autoconf's `char dlopen (void);` probes make exactly
/// that reference, so a loader ahead of them broke every dlopen probe.
/// After the inputs, as libc.a is, wasm-ld reports the mismatch and links
/// its trapping stub.
pub fn loader_position(forwarded: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < forwarded.len() {
        let arg = forwarded[i].as_str();
        let names_libc = match arg {
            "-lc" | "-l:libc.a" => true,
            "-l" => forwarded
                .get(i + 1)
                .is_some_and(|next| next == "c" || next == ":libc.a"),
            _ => !arg.starts_with('-') && (arg == "libc.a" || arg.ends_with("/libc.a")),
        };
        if names_libc {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn is_cxx_glue(source: &str) -> bool {
    source.ends_with(".cpp")
}

/// Compile command for the link-time C glue sources.
///
/// The glue (the syscall channel, compiler-rt builtins, the minimal C++
/// runtime, the dlopen loader) is platform code linked into every
/// executable. Compiling it separately with fixed flags makes every program
/// carry the same glue code regardless of how its build links: it does not
/// inherit the link command's optimization level or language.
pub fn build_glue_compile_args(
    sources: &[String],
    toolchain: &Toolchain,
    arch: WasmArch,
    defines: &[String],
) -> Vec<String> {
    let mut args = glue_compile_base(toolchain, arch);
    args.extend(defines.iter().cloned());
    args.extend(["-O2", "-x", "c", "-c"].map(String::from));
    args.extend(sources.iter().cloned());
    args
}

/// Compile command for the C++ glue: the same fixed flags as the C glue,
/// with the SDK's C++ exception handling, which its catch handlers need.
pub fn build_cxx_glue_compile_args(
    sources: &[String],
    toolchain: &Toolchain,
    arch: WasmArch,
) -> Vec<String> {
    let mut args = glue_compile_base(toolchain, arch);
    args.extend(cxx_compile_flags());
    args.extend(["-O2", "-x", "c++", "-c"].map(String::from));
    args.extend(sources.iter().cloned());
    args
}

fn glue_compile_base(toolchain: &Toolchain, arch: WasmArch) -> Vec<String> {
    let mut args = compile_flags(arch);
    // The glue is the platform's private implementation (the syscall
    // channel, the fork entry, compiler builtins), so it stays hidden
    // (Clang's WebAssembly default, which user code compiled for an
    // executable does not get; see default_visibility_flags): a program's
    // -rdynamic does not export it, and exporting therefore does not keep
    // fork, and with it the kernel's fork import, in a program that never
    // calls fork. The dlopen loader marks its public interface default.
    args.push("-fvisibility=hidden".into());
    // The glue is code of every executable, so its facts must be in the link
    // like any other object's.
    if let Some(plugin) = &toolchain.calltypes_plugin {
        args.extend(calltypes_plugin_flags(plugin));
    }
    args.push(format!("--sysroot={}", toolchain.sysroot));
    args.extend(sdk_source_prefix_map_flags(toolchain, arch));
    args.extend(recipe_work_prefix_map_flags());
    args.extend(delegated_prefix_map_flags());
    args
}

fn infer_thread_slots(parsed: &ParsedArgs, user_args: &[String]) -> i64 {
    infer_thread_slot_declaration(parsed, user_args, &read_text_file)
}

/// The thread-slot declaration an executable link applies to its glue.
fn executable_thread_slot_define(user_args: &[String], arch: WasmArch) -> Result<Option<String>> {
    let parsed = parse_args(&filter_args(user_args, arch).filtered)?;
    let slots = infer_thread_slots(&parsed, user_args);
    Ok((slots != THREAD_SLOT_USE_HOST_DEFAULT).then(|| thread_slot_declaration_define(slots)))
}

/// Would wasm-ld find the archive `file` in the caller's `-L` directories or
/// the sysroot?
fn finds_library(toolchain: &Toolchain, filtered: &[String], file: &str) -> bool {
    let named = filtered.iter().enumerate().filter_map(|(i, arg)| match arg.as_str() {
        "-L" => filtered.get(i + 1).cloned(),
        _ => arg.strip_prefix("-L").map(String::from),
    });
    named
        .chain([join(&toolchain.sysroot, "lib")])
        .any(|dir| std::path::Path::new(&join(&dir, file)).is_file())
}

/// Does this executable link get the C++ standard library?
///
/// POSIX specifies no C++ compiler; every Unix C++ driver (g++, clang++)
/// links the C++ library into C++ programs unless the caller opts out with
/// `-nostdlib`, `-nodefaultlibs` or `-nostdlib++`. Clang would add exactly
/// `-lc++ -lc++abi` for this target; the SDK's own `-nostdlib` (which owns
/// the libc and CRT order) suppresses that, so the SDK adds them itself.
fn links_cxx_stdlib(language: Language, filtered: &[String]) -> bool {
    language == Language::Cxx
        && !filtered
            .iter()
            .any(|arg| matches!(arg.as_str(), "-nostdlib" | "-nodefaultlibs" | "-nostdlib++"))
}

/// Does this executable link of a C program use a C++ shared library?
///
/// On macOS, Linux and the BSDs such a library names the C++ runtime it
/// needs, itself a shared library, so a C program links with the library
/// alone. Kandelo's C++ runtime is static and part of the program, so the
/// SDK adds it to the program's link when a library needs it. A library or
/// directory that can't be read is left for wasm-ld to report.
fn links_cxx_library(toolchain: &Toolchain, filtered: &[String]) -> bool {
    let opted_out = filtered
        .iter()
        .any(|arg| matches!(arg.as_str(), "-nostdlib" | "-nodefaultlibs" | "-nostdlib++"));
    if opted_out {
        return false;
    }
    let mut directories: Vec<String> = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut args = filtered.iter();
    while let Some(arg) = args.next() {
        if arg == "-L" {
            directories.extend(args.next().cloned());
        } else if arg == "-l" {
            names.extend(args.next().map(String::as_str));
        } else if let Some(directory) = arg.strip_prefix("-L") {
            directories.push(directory.into());
        } else if let Some(name) = arg.strip_prefix("-l") {
            names.push(name);
        } else if !arg.starts_with('-')
            && (arg.ends_with(".so") || basename(arg).contains(".so."))
        {
            pending.push(arg.clone());
        }
    }
    directories.extend(toolchain.local_dirs.lib.clone());
    directories.push(join(&toolchain.sysroot, "lib"));
    directories.extend(toolchain.local_dirs.library_path.iter().cloned());
    let find = |file: &str| {
        directories
            .iter()
            .map(|directory| join(directory, file))
            .find(|path| std::path::Path::new(path).is_file())
    };
    pending.extend(names.iter().filter_map(|name| find(&format!("lib{name}.so"))));
    let mut seen = std::collections::HashSet::new();
    while let Some(path) = pending.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        let Some((uses, needed)) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| library_cxx_use(&bytes).ok())
        else {
            continue;
        };
        if uses {
            return true;
        }
        let beside = std::path::Path::new(&path).parent();
        pending.extend(needed.iter().filter_map(|name| {
            beside
                .map(|directory| directory.join(name))
                .filter(|path| path.is_file())
                .map(|path| path.to_string_lossy().into_owned())
                .or_else(|| find(name))
        }));
    }
    false
}

/// Does this executable link include the C++ runtime (libc++abi)?
///
/// Either the SDK adds it (`links_cxx_stdlib`, `links_cxx_library`) or the
/// caller names it, as a C program that links a static C++ library does with
/// `-lc++ -lc++abi`. Such a link gets the C++ runtime entry glue
/// (`cxxrt_entry.cpp`).
fn links_cxx_runtime(toolchain: &Toolchain, language: Language, filtered: &[String]) -> bool {
    links_cxx_stdlib(language, filtered)
        || links_cxx_library(toolchain, filtered)
        || filtered.iter().enumerate().any(|(i, arg)| {
            arg == "-lc++abi"
                || (arg == "-l" && filtered.get(i + 1).is_some_and(|next| next == "c++abi"))
                || basename(arg) == "libc++abi.a"
        })
}

/// The guest's local header directory (`toolchain::LocalDirs`), searched
/// as clang searches its own default directories: after the
/// caller's `-I` and `-isystem` directories, as a system directory, and
/// before the sysroot's headers. Clang's own directories follow it, in
/// their usual order. `-nostdinc` and `-nostdlibinc` leave it out, as they
/// leave out clang's.
///
/// WHY `-nostdinc++` with C++: an `-isystem` directory is searched before
/// every directory clang adds itself, so it would come ahead of libc++'s
/// headers, which a Unix C++ compiler searches first, and libc++'s
/// `#include_next` of a C header would skip it. The SDK then names libc++'s
/// headers itself, at the path clang would search
/// (`<sysroot>/include/c++/v1`), ahead of the local directory. A caller who
/// chooses the C++ headers (`-nostdinc++`, another `-stdlib=`, or
/// `-stdlib++-isystem`) keeps clang's handling of them.
///
/// Clang searches no directory that does not exist, so a missing
/// directory changes nothing. The flags are marked as possibly unused: an
/// assembly-only compile reads no headers, and clang would warn.
fn local_include_flags(
    toolchain: &Toolchain,
    language: Language,
    filtered: &[String],
) -> Vec<String> {
    let Some(include) = &toolchain.local_dirs.include else {
        return Vec::new();
    };
    let given = |names: &[&str]| filtered.iter().any(|arg| names.contains(&arg.as_str()));
    if given(&["-nostdinc", "--no-standard-includes", "-nostdlibinc"]) {
        return Vec::new();
    }
    let mut flags = vec!["--start-no-unused-arguments".to_string()];
    let chooses_cxx_headers = given(&["-nostdinc++"])
        || filtered.iter().any(|arg| {
            (arg.starts_with("-stdlib=") && arg != "-stdlib=libc++")
                || arg.starts_with("-stdlib++-isystem")
        });
    if compiles_cxx(language, filtered) && !chooses_cxx_headers {
        flags.push("-nostdinc++".into());
        flags.push("-isystem".into());
        flags.push(join(&toolchain.sysroot, "include/c++/v1"));
    }
    flags.push("-isystem".into());
    flags.push(include.clone());
    flags.push("--end-no-unused-arguments".into());
    flags
}

/// musl's `<stdc-predef.h>`, read before each translation unit. musl ships
/// it for the compiler to include on its own, as GCC does for glibc and musl
/// targets and clang's Linux driver does, when the sysroot has it. Delegated
/// compiles accept only driver options, so this is `-include` rather than
/// clang's `-fsystem-include-if-exists`, checked against the sysroot first.
/// The bare name finds the sysroot's copy as a system header, as those
/// compilers do: an absolute path would make it a user header, warned about
/// under `-Wreserved-macro-identifier` and listed in `-MMD` dependencies.
/// It defines `__STDC_ISO_10646__` (`wchar_t` values are Unicode code
/// points), `__STDC_IEC_559__`, `__STDC_UTF_16__` and `__STDC_UTF_32__`.
/// Clang's wasm32 target includes nothing, so programs took Kandelo's
/// `wchar_t` for an unknown encoding: gnulib, for one, then classifies wide
/// characters with its own tables instead of musl's `isw*` functions.
///
/// `-nostdinc`, `-nostdlibinc` and `-ffreestanding` leave it out, as they do
/// on Linux. The flags are marked as possibly unused, like the local include
/// flags, because an assembly-only compile preprocesses nothing.
fn stdc_predef_flags(toolchain: &Toolchain, filtered: &[String]) -> Vec<String> {
    let given = |names: &[&str]| filtered.iter().any(|arg| names.contains(&arg.as_str()));
    if given(&["-nostdinc", "--no-standard-includes", "-nostdlibinc", "-ffreestanding"]) {
        return Vec::new();
    }
    if !std::path::Path::new(&join(&toolchain.sysroot, "include/stdc-predef.h")).is_file() {
        return Vec::new();
    }
    [
        "--start-no-unused-arguments",
        "-include",
        "stdc-predef.h",
        "--end-no-unused-arguments",
    ]
    .map(String::from)
    .to_vec()
}

#[allow(clippy::too_many_arguments)]
fn build_clang_args_internal(
    user_args: &[String],
    toolchain: &Toolchain,
    arch: WasmArch,
    language: Language,
    executable_linker: Option<Preparation>,
    report_warnings: bool,
    classify_link: bool,
    glue_objects: Option<&Glue>,
) -> Result<Vec<String>> {
    let filter = filter_args(user_args, arch);
    if report_warnings {
        for warning in &filter.warnings {
            eprintln!("{warning}");
        }
    }
    let mut filtered = filter.filtered;
    if language == Language::Cxx {
        // libc++ is the only C++ library here. The SDK names its headers and
        // archives itself, so clang would call this option unused, and -Werror
        // would make that an error: configure scripts test options that way.
        filtered.retain(|arg| arg != "-stdlib=libc++");
    }

    let mut parsed = parse_args(&filtered)?;
    let no_link = executable_linker == Some(Preparation::Prepared(LinkerPreparation::NoLink));
    let linking = needs_linking(&parsed) && !no_link;
    let has_source_files = !parsed.source_files.is_empty();
    // Follow upstream clang: it rejects `-dynamic` or `-mdynamic-no-pic` with
    // `-static` only in a compile job (CheckCodeGenerationOptions in
    // clang/lib/Driver/ToolChains/Clang.cpp), so a link of prebuilt inputs
    // ignores them, and for wasm32 neither flag reaches wasm-ld. ncurses'
    // configure links its programs with `-static ... -dynamic`. The SDK adds
    // compile jobs for its glue to every executable link, which would make
    // clang report the error, so drop the flags here as upstream clang does.
    // A caller's own sources still get upstream clang's error.
    if linking && !has_source_files && parsed.forwarded_args.iter().any(|arg| arg == "-static") {
        parsed
            .forwarded_args
            .retain(|arg| arg != "-dynamic" && arg != "-mdynamic-no-pic");
    }

    let mut args: Vec<String> = Vec::new();
    let target = format!("--target={}", target_triple(arch));

    let may_run_compile = has_source_files
        || parsed.compile_only
        || parsed.preprocess_only
        || parsed.assembly_only
        || linking
        || no_link;
    // Inject compile flags for visible sources and compile-only modes, links
    // that compile glue, and response-hidden compile jobs found by the trace.
    if may_run_compile {
        // An executable link may have only prebuilt inputs. Mark the SDK's
        // compile flags as optional in that case, keeping caller diagnostics.
        if linking {
            args.push("--start-no-unused-arguments".into());
        }
        args.extend(compile_flags(arch));
        args.extend(default_visibility_flags());
        if compiles_cxx(language, &filtered) {
            args.extend(cxx_compile_flags());
        }
        if linking {
            args.push("--end-no-unused-arguments".into());
        }
    }
    // The call-type facts plugin, for invocations that can run a compile job.
    // A link of objects only has none, and clang would warn that the -Xclang
    // flags went unused.
    let assembly_only_inputs = !has_source_files && parsed.assembly_inputs;
    if !parsed.preprocess_only
        && !assembly_only_inputs
        && (has_source_files || parsed.compile_only || parsed.assembly_only || no_link)
    {
        args.extend(crate::flags::no_red_zone_flags());
    }
    if let Some(plugin) = &toolchain.calltypes_plugin {
        if !requests_cfi(&filtered)
            && !parsed.preprocess_only
            && !assembly_only_inputs
            && (has_source_files || parsed.compile_only || parsed.assembly_only || no_link)
        {
            args.extend(calltypes_plugin_flags(plugin));
            if user_args.iter().any(|arg| arg == crate::flags::DROP_EXTRA_ARGUMENTS_FLAG) {
                args.extend(crate::flags::DROP_EXTRA_ARGUMENTS_PLUGIN_FLAGS.map(String::from));
            }
        }
    }
    // Target is always needed (even for link-only, clang needs to know the target).
    if !args.contains(&target) {
        args.push(target);
    }
    args.push(format!("--sysroot={}", toolchain.sysroot));
    // A delegated run's host-to-guest maps go before the caller's flags:
    // clang applies the last map that matches, so a map the caller passes
    // (its old prefix translated to the host by `delegate::mapping`) wins
    // for its prefix, as it does in the guest.
    if may_run_compile {
        args.extend(delegated_prefix_map_flags());
    }

    if parsed.compile_only {
        args.push("-c".into());
    }
    if parsed.cpp_mode {
        args.push("--driver-mode=cpp".into());
    } else if parsed.preprocess_only {
        args.push("-E".into());
    }
    if parsed.assembly_only {
        args.push("-S".into());
    }
    if let Some(output) = parsed.output_file.as_deref().filter(|o| !o.is_empty()) {
        args.push("-o".into());
        args.push(output.to_string());
    }
    // Record a shared library only if the output uses it. Goes before the
    // caller's inputs, whose own --no-as-needed then takes over.
    // WHY by default, as Ubuntu's gcc does it and Debian, Fedora and the BSDs
    // do not: build systems name libraries that a program never calls, such
    // as everything configure found or a pkg-config file lists. Each recorded
    // library has to be installed for the program to start, and Kandelo pays
    // more for it than systems that map one copy into every process: each
    // process loads its own, and each thread sets it up again.
    if linking && !classify_link && !parsed.relocatable {
        args.push("-Wl,--as-needed".into());
    }
    // The guest's `LIBRARY_PATH`, where the guest's own clang puts it: after
    // `-L` directories and the sysroot's, before the caller's inputs. The
    // build machine's clang ignores the variable, because it builds for
    // another system than its own.
    if linking && cfg!(not(target_os = "kandelo")) {
        for dir in &toolchain.local_dirs.library_path {
            args.extend(["-Xlinker".to_string(), format!("-L{dir}")]);
        }
    }
    let defer_executable_inputs = linking && !classify_link && !parsed.shared && !parsed.relocatable;
    // Static link semantics depend on the caller's exact ordering of objects,
    // archives, -l flags, and linker group controls. Parsed classifications
    // are for SDK decisions only; forwarding must never rebuild the command in
    // type-based buckets. Executable links defer this sequence until after the
    // platform glue and CRT so an explicit -lc cannot resolve musl's syscall
    // definitions before Kandelo's overrides.
    if !defer_executable_inputs {
        args.extend(parsed.forwarded_args.iter().cloned());
    }

    // The guest's local headers, after the caller's include directories,
    // and the maps that keep the glue files and sysroot headers independent
    // of the checkout used for the build. Append these after caller flags so
    // a broader caller-owned mapping cannot retain a less-specific host path
    // in DWARF.
    let mut sdk_compile_args = if may_run_compile {
        let mut maps = local_include_flags(toolchain, language, &filtered);
        maps.extend(stdc_predef_flags(toolchain, &filtered));
        maps.extend(sdk_source_prefix_map_flags(toolchain, arch));
        maps.extend(clang_resource_prefix_map_flags(toolchain, &filtered));
        maps.extend(recipe_work_prefix_map_flags());
        maps
    } else {
        Vec::new()
    };
    // -fPIC is consumed by parse_args (so the linker can see `pic`), but it
    // must also reach clang at compile time so the resulting object uses PIC
    // relocations; `wasm-ld --shared` rejects non-PIC objects.
    if parsed.pic {
        sdk_compile_args.push("-fPIC".into());
    }
    if !defer_executable_inputs {
        args.extend(sdk_compile_args.iter().cloned());
    }

    if linking {
        args.extend(crate::flags::link_choice_flags(&parsed));
        // Keep clang and lld in the same resolved LLVM tree. Without an
        // explicit linker path, clang can pick an unrelated ambient wasm-ld.
        args.push(format!("-fuse-ld={}", join(&toolchain.llvm_dir, "wasm-ld")));
        if classify_link {
            return Ok(args);
        }
        args.extend(crate::flags::lto_link_flags(&parsed, toolchain.calltypes_plugin.as_ref()));
        if parsed.relocatable {
            // The output goes into a later link, which adds the CRT, libc and
            // glue. Clang leaves them out for -r on other systems; for wasm32
            // it does so only with -nostdlib.
            args.push("-nostdlib".into());
        } else if parsed.shared {
            // Shared library build: no CRT, no libc, no syscall glue.
            // A library may explicitly export only its C ABI. Do not turn
            // the caller's --no-export-dynamic back into an export of every
            // archive member (including an entire language runtime).
            let caller_limits_exports = filtered.iter().any(|arg| {
                arg.strip_prefix("-Wl,").is_some_and(|options| {
                    options
                        .split(',')
                        .any(|option| option == "--no-export-dynamic")
                })
            }) || filtered
                .windows(2)
                .any(|pair| pair[0] == "-Xlinker" && pair[1] == "--no-export-dynamic");
            args.extend(
                shared_link_flags(&parsed)
                    .into_iter()
                    .filter(|flag| {
                        !caller_limits_exports
                            || (flag != "-Wl,--export-all" && flag != "-Wl,--export-dynamic")
                    }),
            );
            // A C++ library takes the runtime from its program, except the
            // unwinder's context, which landing pads address as a thread-local
            // of their own module.
            // WHY not always: a plugin with no exceptions links without the
            // libcxx package, whose archive this is.
            if links_cxx_stdlib(language, &filtered)
                && (parsed.shared_libraries || finds_library(toolchain, &filtered, "libunwind-module.a"))
            {
                args.push("-lunwind-module".into());
            }
        } else {
            let Some(lld_major) = toolchain.lld_major else {
                return Err("wasm-ld version is unresolved; call prepare_executable_linker() before building \
                            executable link arguments"
                    .into());
            };
            let (prepared_stack_size, stack_size_requested, prepared_table_base) =
                match executable_linker {
                    Some(Preparation::Prepared(LinkerPreparation::ExecutableLink {
                        main_thread_stack_size_bytes,
                        stack_size_requested,
                        function_table_base,
                    })) => (
                        Some(main_thread_stack_size_bytes),
                        stack_size_requested,
                        Some(function_table_base),
                    ),
                    Some(Preparation::MeasureOnly) => (None, false, None),
                    _ => {
                        return Err("executable linker arguments are unprepared; call prepare_executable_linker() \
                                and pass its result to build_clang_args()"
                        .into());
                    }
                };
            if prepared_stack_size.is_some_and(|size| size > MAX_MAIN_THREAD_STACK_SIZE) {
                return Err(format!(
                    "prepared main-thread stack size must be a non-negative integer no greater than \
                     {MAX_MAIN_THREAD_STACK_SIZE} bytes"
                ));
            }
            // Executable build: place platform definitions before caller
            // inputs and leave the final libc archive available for
            // everything still unresolved.
            let thread_slots = infer_thread_slots(&parsed, user_args);
            if thread_slots != THREAD_SLOT_USE_HOST_DEFAULT {
                args.push(thread_slot_declaration_define(thread_slots));
            }
            let glue = match glue_objects {
                Some(objects) => objects.clone(),
                None => glue_sources(toolchain, links_cxx_runtime(toolchain, language, &filtered)),
            };
            args.extend(glue.leading);
            // Before the caller's arguments, because wasm-ld takes the last:
            // a program can ask for another limit.
            args.push(format!("-Wl,--max-memory={DEFAULT_MAX_MEMORY_SIZE}"));
            if parsed.link_dl {
                args.push("-Wl,--kandelo-fork-for-plugins".into());
            }
            // -pthread says that the program uses threads. It may do so only
            // through the libraries it loads.
            if parsed.thread_slots != Some(THREAD_SLOT_NONE)
                && user_args.iter().any(|arg| arg == "-pthread" || arg == "-lpthread")
            {
                args.push("-Wl,--kandelo-threads-for-plugins".into());
            }
            if !glue.fictions.is_empty() {
                args.push("-Wl,--start-lib".into());
                args.extend(glue.fictions);
                args.push("-Wl,--end-lib".into());
            }
            let lib = join(&toolchain.sysroot, "lib");
            args.push(join(&lib, "crt1.o"));
            let lazy_group = |members: Vec<String>| -> Vec<String> {
                if members.is_empty() {
                    return members;
                }
                let mut group = vec!["-Wl,--start-lib".to_string()];
                group.extend(members);
                group.push("-Wl,--end-lib".into());
                group
            };
            // The dlopen loader is lazy like libc's own members, and goes
            // ahead of the first libc archive (see loader_position).
            let mut late_lazy = glue.fallback;
            // A caller's `-x c++` applies to every file after it, so end it
            // before the driver's own objects and archives.
            let end_language = |before: &[String]| forced_language(before).map(|_| ["-x", "none"].map(String::from));
            match loader_position(&parsed.forwarded_args) {
                Some(at) => {
                    let (before, after) = parsed.forwarded_args.split_at(at);
                    args.extend(before.iter().cloned());
                    args.extend(end_language(before).into_iter().flatten());
                    args.extend(lazy_group(glue.loader));
                    args.extend(forced_language(before).into_iter().flat_map(|l| ["-x".to_string(), l.to_string()]));
                    args.extend(after.iter().cloned());
                }
                None => {
                    args.extend(parsed.forwarded_args.iter().cloned());
                    late_lazy.extend(glue.loader);
                }
            }
            args.extend(end_language(&parsed.forwarded_args).into_iter().flatten());
            args.extend(sdk_compile_args);
            // Where clang puts the C++ library: after the caller's inputs,
            // before libc. Side modules (above) take it from the program
            // that loads them.
            if links_cxx_stdlib(language, &filtered) || links_cxx_library(toolchain, &filtered) {
                args.extend(["-lc++", "-lc++abi"].map(String::from));
            }
            args.extend(glue.fiction_libraries);
            // The minimal C++ runtime is a fallback for C++ code linked
            // without libc++ and libc++abi. As a lazy member after them it
            // supplies only what they did not: libc++'s operator new, which
            // throws std::bad_alloc, is weak like the fallback's, so a
            // fallback object linked earlier would win and abort instead.
            // The dlopen loader joins this group unless the caller named
            // libc itself.
            args.extend(lazy_group(late_lazy));
            args.push(join(&lib, "libc.a"));
            // LLD 22 made --stack-first the default; LLD 21 neither defaults to
            // it nor accepts --no-stack-first. Preserve Kandelo's established
            // stack-after-data layout explicitly only where the option exists.
            if lld_major >= 22 {
                args.push("-Wl,--no-stack-first".into());
            }
            args.extend(link_flags(
                arch,
                &host_imports_allowance(&toolchain.glue_dir),
                prepared_stack_size,
                stack_size_requested,
                prepared_table_base,
            ));
        }
        args.extend(profile_runtime_flags(&toolchain.sysroot, user_args));
        // The guest's local libraries (`toolchain::LocalDirs`), after every
        // `-L` the caller gave, so clang passes it to wasm-ld after them and
        // before the sysroot's `lib`, as its headers come before the
        // sysroot's (see `toolchain::LocalDirs` for why). Like clang's own
        // directory, it stays with `-nostdlib`, which leaves out libraries,
        // not directories.
        if let Some(lib) = &toolchain.local_dirs.lib {
            args.push(format!("-L{lib}"));
        }
        args.extend(library_path_map_flags(delegated_prefix_maps()));
        if !parsed.relocatable {
            args.extend(run_path_flags(&filtered, std::env::var(RUN_PATH_ENV).ok().as_deref()));
        }
    }

    Ok(args)
}

/// A link of code built to record a profile needs LLVM's profiling runtime.
/// Clang names the one in its own resource directory, which has none for
/// WebAssembly. The SDK inside Kandelo keeps it with its other libraries
/// (packages/registry/clang-profile-runtime), where a native run of the
/// guest's tools finds it too, so link that one instead. An archive that
/// nothing needs adds nothing, so options that only may need it count.
fn profile_runtime_flags(sysroot: &str, args: &[String]) -> Vec<String> {
    let profiled = ["-fprofile-instr-generate", "-fprofile-generate", "-fcs-profile-generate", "-fprofile-arcs"];
    let asked = args.iter().any(|arg| {
        matches!(arg.as_str(), "-coverage" | "--coverage") || profiled.iter().any(|option| arg.starts_with(option))
    });
    let runtime = join(sysroot, "lib/libclang_rt.profile.a");
    if asked && Path::new(&runtime).exists() { vec!["-noprofilelib".into(), runtime] } else { Vec::new() }
}

pub fn build_clang_args(
    user_args: &[String],
    toolchain: &Toolchain,
    arch: WasmArch,
    language: Language,
    executable_linker: Option<LinkerPreparation>,
    glue_objects: Option<&Glue>,
) -> Result<Vec<String>> {
    build_clang_args_internal(
        user_args,
        toolchain,
        arch,
        language,
        executable_linker.map(Preparation::Prepared),
        true,
        false,
        glue_objects,
    )
}

/// A private temporary directory, removed when dropped.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(prefix: &str) -> Result<TempDir> {
        TempDir::new_in(&std::env::temp_dir(), prefix)
    }

    pub fn new_in(base: &Path, prefix: &str) -> Result<TempDir> {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for attempt in 0u32..1000 {
            let name = format!("{prefix}{:x}-{:x}-{attempt}", std::process::id(), seed);
            let path = base.join(name);
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            match builder.create(&path) {
                Ok(()) => return Ok(TempDir(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!(
                        "cannot create a temporary directory in {}: {error}",
                        base.display()
                    ));
                }
            }
        }
        Err(format!(
            "cannot create a temporary directory in {}",
            base.display()
        ))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Keep long normalized compiler invocations below host argv limits. LLVM's
/// GNU response syntax quotes each argument, preserving ordering and escapes.
fn compiler_command_args(args: &[String]) -> Result<(Vec<String>, Option<TempDir>)> {
    compiler_command_args_in(&std::env::temp_dir(), args)
}

/// `compiler_command_args`, with the response file in a directory in `base`.
pub fn compiler_command_args_in(
    base: &Path,
    args: &[String],
) -> Result<(Vec<String>, Option<TempDir>)> {
    if args.iter().map(|arg| arg.len() + 1).sum::<usize>() < 16 * 1024 {
        return Ok((args.to_vec(), None));
    }
    let directory = TempDir::new_in(base, "kandelo-compiler-args-")?;
    let path = directory.path().join("command.rsp");
    let contents = args
        .iter()
        .map(|arg| format!("\"{}\"", arg.replace('\\', "\\\\").replace('\"', "\\\"")))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&path, contents)
        .map_err(|error| format!("cannot write compiler response file: {error}"))?;
    Ok((vec![format!("@{}", path.display())], Some(directory)))
}

/// A compiler started by `start_compiler`, with the response file its
/// command line may need.
struct StartedCompiler {
    started: Started,
    _directory: Option<TempDir>,
}

impl StartedCompiler {
    fn finish(self) -> RunResult {
        self.started.finish()
    }
}

/// `run_compiler`, started without waiting for it.
fn start_compiler(compiler: &str, args: &[String]) -> Result<StartedCompiler> {
    let (args, directory) = compiler_command_args(args)?;
    Ok(StartedCompiler {
        started: start(compiler, &args),
        _directory: directory,
    })
}

fn run_compiler_passthrough(compiler: &str, args: &[String]) -> Result<i32> {
    let (args, _directory) = compiler_command_args(args)?;
    Ok(run_passthrough(compiler, &args))
}

/// Like `run_compiler_passthrough`, but also returns the compiler's stderr
/// (still shown to the caller) so a link failure can be explained.
fn run_compiler_passthrough_capturing_stderr(
    compiler: &str,
    args: &[String],
) -> Result<(i32, String)> {
    let (args, _directory) = compiler_command_args(args)?;
    Ok(run_passthrough_capturing_stderr(compiler, &args))
}

/// The object `clang -c` writes in its working directory for `source`.
fn glue_object_name(source: &str) -> String {
    let name = basename(source);
    match name
        .strip_suffix(".cpp")
        .or_else(|| name.strip_suffix(".c"))
    {
        Some(stem) => format!("{stem}.o"),
        None => name.to_string(),
    }
}

/// Compile the link-time glue for an executable link into a temporary
/// directory. Returns the objects (in link order) and the directory holding
/// them, or `None` when this invocation is not an executable link.
///
/// A `dry_run` (`-###`, see `is_dry_run`) compiles nothing. The objects
/// are empty files in the directory instead: the printed link names the
/// glue objects where a real link would compile them, and clang, which
/// checks that a link's inputs exist even when it only prints the link,
/// finds them.
pub fn compile_executable_glue(
    user_args: &[String],
    toolchain: &Toolchain,
    arch: WasmArch,
    language: Language,
    executable_linker: Option<LinkerPreparation>,
    fiction_selections: &[crate::fictions::Selection],
    signal_polls: bool,
    dry_run: bool,
) -> Result<Option<(Glue, TempDir)>> {
    if !matches!(
        executable_linker,
        Some(LinkerPreparation::ExecutableLink { .. })
    ) {
        return Ok(None);
    }
    let filtered = filter_args(user_args, arch).filtered;
    let parsed = parse_args(&filtered)?;
    if parsed.shared {
        return Ok(None);
    }
    let defines: Vec<String> = executable_thread_slot_define(user_args, arch)?
        .into_iter()
        .chain(signal_polls.then(|| "-DKANDELO_SIGNAL_POLLS".to_string()))
        .collect();
    let dir = TempDir::new("kandelo-glue-")?;
    let sources = glue_sources(toolchain, links_cxx_runtime(toolchain, language, &filtered));
    let (cxx_sources, c_sources): (Vec<String>, Vec<String>) = sources
        .leading
        .iter()
        .chain(&sources.loader)
        .chain(&sources.fallback)
        .cloned()
        .partition(|source| is_cxx_glue(source));
    // One compiler process per glue language: `-c` with several inputs
    // writes <basename>.o files into the working directory. The C glue must
    // not get the C++ exception flags, so C++ glue has its own process.
    let mut compiles = vec![(
        build_glue_compile_args(&c_sources, toolchain, arch, &defines),
        c_sources,
    )];
    if !cxx_sources.is_empty() {
        compiles.push((
            build_cxx_glue_compile_args(&cxx_sources, toolchain, arch),
            cxx_sources,
        ));
    }
    // Most links compile the same glue with the same command, so reuse
    // the objects an earlier link compiled (see glue_cache). A dry run
    // compiles nothing, so it neither reads nor fills the cache.
    let cache = if dry_run {
        None
    } else {
        crate::glue_cache::GlueCache::from_environment()
    };
    let identity = cache.as_ref().and_then(|_| sdk_identity(toolchain).ok());
    let plugin_library = match &toolchain.calltypes_plugin {
        Some(crate::flags::CallTypesPlugin::Library(path)) => Some(path.as_str()),
        _ => None,
    };
    for (args, sources) in compiles.iter().filter(|_| !dry_run) {
        let objects: Vec<String> = sources
            .iter()
            .map(|source| glue_object_name(source))
            .collect();
        let key = identity.as_ref().and_then(|identity| {
            crate::glue_cache::compile_key(identity, &toolchain.cc, plugin_library, args)
        });
        let entry = cache.as_ref().zip(key.as_ref());
        if entry.is_some_and(|(cache, key)| cache.restore(key, &objects, dir.path())) {
            continue;
        }
        // The glue is the SDK's code, compiled with the SDK's flags: a
        // caller's CCC_OVERRIDE_OPTIONS edits the caller's own clang jobs,
        // not this one. (It could also move this compile's working
        // directory, and with it the objects, out of the directory the link
        // reads them from.)
        let result = run_without_env(
            &toolchain.cc,
            args,
            Some(dir.path()),
            &["CCC_OVERRIDE_OPTIONS"],
        );
        if result.exit_code != 0 {
            return Err(format!(
                "compiling SDK glue failed:\n{}",
                result.stderr.trim()
            ));
        }
        if let Some((cache, key)) = entry {
            cache.store(key, &objects, dir.path());
        }
    }
    let dir_text = dir.path().to_string_lossy().into_owned();
    let object = |source: &String| node_path::join(&[&dir_text, &glue_object_name(source)]);
    let mut objects = Glue {
        leading: sources.leading.iter().map(object).collect(),
        loader: sources.loader.iter().map(object).collect(),
        fallback: sources.fallback.iter().map(object).collect(),
        ..Glue::default()
    };
    for selection in fiction_selections {
        let name = crate::fictions::source_name(selection);
        let source = dir.path().join(&name);
        let source_text = source.to_string_lossy().into_owned();
        if !dry_run {
            compile_fiction(selection, &source, toolchain, arch, dir.path())?;
        }
        objects.fictions.push(object(&source_text));
        let library = crate::fictions::support_library(selection).to_string();
        if !objects.fiction_libraries.contains(&library) {
            objects.fiction_libraries.push(library);
        }
    }
    if dry_run {
        for object in objects
            .leading
            .iter()
            .chain(&objects.loader)
            .chain(&objects.fallback)
            .chain(&objects.fictions)
        {
            std::fs::write(object, b"")
                .map_err(|error| format!("cannot write {object}: {error}"))?;
        }
    }
    Ok(Some((objects, dir)))
}

/// Write a declared fiction's source to `source` and compile it in `dir`.
fn compile_fiction(
    selection: &crate::fictions::Selection,
    source: &std::path::Path,
    toolchain: &Toolchain,
    arch: WasmArch,
    dir: &std::path::Path,
) -> Result<()> {
    std::fs::write(source, crate::fictions::source(selection))
        .map_err(|error| format!("cannot write {}: {error}", source.display()))?;
    let mut args = glue_compile_base(toolchain, arch);
    args.push("-iquote".into());
    args.push(toolchain.glue_dir.clone());
    args.extend(["-O2", "-x", "c", "-c"].map(String::from));
    args.push(source.to_string_lossy().into_owned());
    let result = run_without_env(&toolchain.cc, &args, Some(dir), &["CCC_OVERRIDE_OPTIONS"]);
    if result.exit_code != 0 {
        return Err(format!(
            "compiling the declared fiction {} failed:\n{}",
            selection.fiction.name,
            result.stderr.trim()
        ));
    }
    Ok(())
}

pub fn prepare_executable_linker(
    user_args: &[String],
    toolchain: &mut Toolchain,
    arch: WasmArch,
    language: Language,
    compiler: &str,
) -> Result<Option<LinkerPreparation>> {
    let parsed = parse_args(&filter_args(user_args, arch).filtered)?;
    if !needs_linking(&parsed) || parsed.shared || parsed.relocatable {
        return Ok(None);
    }

    let mut classification_args = build_clang_args_internal(
        user_args, toolchain, arch, language, None, false, true, None,
    )?;
    // These arguments name the SDK's linker, which clang warns about when the
    // command turns out to link nothing (-fsyntax-only); -Werror would end it.
    classification_args.push("-Wno-unused-command-line-argument".into());
    // WHY concurrent: a link runs these probes before it can start, and
    // each is a whole clang or wasm-ld process (tens of milliseconds, most
    // of it process startup). Only the classification decides whether the
    // others matter, so they start alongside it, and their results and
    // errors count only for a confirmed executable link, as when they ran
    // after it. A configure script links most of its tests.
    let classifying = start_compiler(compiler, &with_trace_flag(&classification_args))?;
    let lld_major = resolve_lld_major(&toolchain.llvm_dir);
    // `MeasureOnly`, not a real executable link: this trace exists only to
    // discover what the caller actually asked for (with the same crt1.o/glue
    // shape as the real build, so a cc1 job — and with it a working
    // directory for response-file resolution — is guaranteed even for an
    // object-only link). It carries no SDK-injected stack-size flag.
    let provisional = lld_major.as_ref().ok().map(|&major| {
        let mut measuring = toolchain.clone();
        measuring.lld_major = Some(major);
        let mut provisional = build_clang_args_internal(
            user_args,
            &measuring,
            arch,
            language,
            Some(Preparation::MeasureOnly),
            false,
            false,
            None,
        )?;
        // This trace names the SDK's C glue sources, which clang++ warns
        // about; -Werror would end it. The other runs report warnings about
        // the caller's own files.
        provisional.push("-w".into());
        start_compiler(compiler, &with_trace_flag(&provisional))
    });
    let classification = classifying.finish();
    if classification.exit_code != 0 {
        return Err(format!(
            "clang -### failed while classifying the requested jobs:\n{}",
            classification.stderr.trim()
        ));
    }
    let linker_path = join(&toolchain.llvm_dir, "wasm-ld");
    if linker_args_from_clang_trace(&classification.stderr, &linker_path)?.is_none() {
        return Ok(Some(LinkerPreparation::NoLink));
    }

    toolchain.lld_major = Some(lld_major?);
    let trace = provisional
        .expect("the provisional trace starts once wasm-ld's version is known")?
        .finish();
    if trace.exit_code != 0 {
        return Err(format!(
            "clang -### failed while preparing the executable link:\n{}",
            trace.stderr.trim()
        ));
    }

    let Some(linker_args) = linker_args_from_clang_trace(&trace.stderr, &linker_path)? else {
        return Err("clang -### omitted the pinned linker from a confirmed executable link".into());
    };
    let mut traced_working_directory: Option<String> = None;
    let mut reader = |path: &str| -> Result<Option<ResponseFileContents>> {
        let directory = if is_absolute(path) {
            traced_working_directory.clone().unwrap_or_else(cwd)
        } else {
            if traced_working_directory.is_none() {
                traced_working_directory =
                    Some(working_directory_from_clang_trace(&trace.stderr, &cwd())?);
            }
            traced_working_directory.clone().expect("set above")
        };
        Ok(read_llvm_response_file(path, &directory))
    };
    let lld_args = expand_response_files(&linker_args, &mut reader)?;
    let requested = requested_stack_size(&lld_args, None)?;
    let table_base = function_table_base(&lld_args)?;
    Ok(Some(LinkerPreparation::ExecutableLink {
        main_thread_stack_size_bytes: requested.unwrap_or(DEFAULT_MAIN_THREAD_STACK_SIZE),
        stack_size_requested: requested.is_some(),
        function_table_base: table_base,
    }))
}

fn with_trace_flag(args: &[String]) -> Vec<String> {
    let mut traced = Vec::with_capacity(args.len() + 1);
    traced.push("-###".to_string());
    traced.extend(args.iter().cloned());
    traced
}

/// The import whose presence makes a module fork-capable (wasm-fork-instrument's default entry).
pub const FORK_ENTRY_IMPORT: (&str, &str) = ("kernel", "kernel_fork");

const KEEP_TARGET_FEATURES: &str = "--keep-section=target_features";

/// [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] Binaryen 133
/// runs its new `constraint-analysis` pass at -O3, -O4, -Os and -Oz, and the
/// pass aborts on code LLVM 23 emits (FFmpeg's `ff_spatial_dwt`). The fix,
/// WebAssembly/binaryen#9258, is in no release yet. The pass also had a run
/// of wrong-code fixes before 133, and it measured no worthwhile size or
/// speed win on Kandelo's programs, so Kandelo skips it. Re-enabling it is
/// a separate, re-measured decision: see
/// tests/runtime-workarounds/BINARYEN-133-CONSTRAINT-ANALYSIS/entry.md and
/// "Revisit Binaryen's constraint-analysis pass" in
/// docs/future-improvements.md. fork-instrument's wasm-opt after replay
/// instrumentation carries the same flag (crates/fork-instrument/src/pipeline/optimize.rs).
///
/// wasm-opt accepts `--skip-pass` with a pass name it does not know, so the
/// flag is harmless with a Binaryen that lacks the pass and at levels that
/// do not schedule it.
pub const SKIP_CONSTRAINT_ANALYSIS: &str = "--skip-pass=constraint-analysis";

/// At the size levels, inline a function into its only caller just when it is
/// small enough to inline anywhere (Binaryen's own limit for that is 20).
///
/// WHY: Binaryen inlines such a function at any size. That hardly makes a
/// program smaller, but the merged code compresses worse and can grow to
/// frames that overflow WebKit's stack. For the guest rustfmt, `-Os` with the
/// limit is 0.8% larger unpacked and 7% smaller as a download, and its
/// largest function is less than half the size.
pub const SMALL_ONE_CALLER_INLINING: &str = "--one-caller-inline-max-function-size=20";

/// The linker option that asks a link to keep function names, for a program
/// that reads its own call stack. The driver makes its post-link wasm-opt
/// keep both the names and the calls. The Rust SDK passes it.
///
/// WHY no inlining: Binaryen does not know `#[inline(never)]`. Its inlining
/// takes frames out of Rust backtraces, among them the two that mark where
/// std's short panic backtraces begin and end. LLVM has already inlined what
/// is worth it: without Binaryen's, the guest rustfmt is 0.6% larger.
pub const KEEP_NAMES: &str = "-Wl,--keep-section=name";

/// The post-link wasm-opt job the driver runs for a module that does not
/// fork: clang's scheduled job, plus Kandelo's pass settings.
pub fn post_link_wasm_opt_job(job: &[String], keep_names: bool) -> Vec<String> {
    let mut job = job.to_vec();
    let for_size = job.iter().any(|arg| arg == "-Os" || arg == "-Oz");
    if keep_names {
        // `-g` keeps names and DWARF. Binaryen cannot keep DWARF right while
        // it optimizes, so remove that before the first pass.
        job.splice(1..1, ["--strip-dwarf", "-g", "--no-inline=*"].map(String::from));
    }
    job.push(SKIP_CONSTRAINT_ANALYSIS.into());
    if for_size && !keep_names {
        job.push(SMALL_ONE_CALLER_INLINING.into());
    }
    job
}

/// Is this a package recipe's build, whose output `install_local_binary`
/// installs without its DWARF?
fn is_package_build() -> bool {
    absolute_env("WASM_POSIX_DEP_OUT_DIR").is_some()
}

/// The optimization level of a link that names none, for the program's
/// post-link wasm-opt: `-Os` when the command only links, `None` otherwise.
///
/// WHY: clang schedules that wasm-opt only for a link with an `-O` option,
/// which many build systems pass just to compiles. Their programs shipped
/// as wasm-ld wrote them. A command that also compiles means `-O0` when it
/// names no level, and `-g` asks for a program to debug, so both keep what
/// they say. So does an explicit `-O0`. In a package build `-g` changes
/// nothing: installing a package discards its DWARF, and Redis, for one,
/// links with `-g` what it compiled with `-O2`.
pub fn default_link_optimization(
    parsed: &ParsedArgs,
    user_args: &[String],
    package_build: bool,
) -> Option<&'static str> {
    let has = |test: &dyn Fn(&str) -> bool| user_args.iter().any(|arg| test(arg));
    let links_program = needs_linking(parsed)
        && parsed.source_files.is_empty()
        && !parsed.other_inputs
        && !parsed.shared
        && !has(&|arg| matches!(arg, "-r" | "-Wl,-r" | "-Wl,--relocatable" | "-x" | "-"));
    let names_level = has(&|arg| arg.starts_with("-O"));
    let debugs = !package_build && has(&|arg| arg.starts_with("-g") && arg != "-g0");
    (links_program && !names_level && !debugs).then_some("-Os")
}

fn without_one(args: &[String], value: &str) -> Vec<String> {
    let mut out = args.to_vec();
    if let Some(index) = out.iter().position(|a| a == value) {
        out.remove(index);
    }
    out
}

/// The traced wasm-ld argv with the compile jobs' temporary objects (random
/// names, different in every trace) replaced by their job order, so two
/// traces of one command compare equal.
fn comparable_linker(jobs: &[Vec<String>], linker: &[String]) -> Vec<String> {
    let mut temporaries: HashMap<String, String> = HashMap::new();
    for job in jobs {
        if job.get(1).map(String::as_str) != Some("-cc1") {
            continue;
        }
        if let Some(output) = job
            .iter()
            .position(|a| a == "-o")
            .and_then(|i| job.get(i + 1))
        {
            let label = format!("<compile-job-{}>", temporaries.len());
            temporaries.insert(output.clone(), label);
        }
    }
    without_one(linker, KEEP_TARGET_FEATURES)
        .into_iter()
        .map(|arg| temporaries.get(&arg).cloned().unwrap_or(arg))
        .collect()
}

/// Does the linked module import the fork entry? Such a link skips clang's
/// scheduled post-link wasm-opt and keeps its facts.
///
/// WHY: a fork-capable module is instrumented next, by this link for a
/// Kandelo guest (`LinkTarget::Guest`) or by the package installer, and the
/// instrumenter analyses it with the per-function facts in its
/// `kandelo.calltypes` section. Binaryen's inlining would move call sites
/// between functions and make those facts describe the wrong functions, so
/// the module must reach the instrumenter as wasm-ld wrote it. No wasm-opt
/// runs after instrumenting, because the output's fork resume map names
/// exact code offsets. Any other module needs no facts: it loses the section
/// and gets the optimization clang scheduled, with one Binaryen pass skipped
/// (`SKIP_CONSTRAINT_ANALYSIS`).
pub fn is_fork_capable(module: &[u8]) -> Result<bool> {
    imports_function(module, FORK_ENTRY_IMPORT.0, FORK_ENTRY_IMPORT.1)
}

/// The export prefix of the guest-local continuation provider's link
/// symbols (`sdk/kandelo/continuation/src/lib.rs`).
pub const LOCAL_CONTINUATION_PREFIX: &str = "__kandelo_local_continuation_";

/// Does the linked module carry guest-local continuations? Such a link is
/// instrumented next too, so it skips the post-link wasm-opt like a
/// fork-capable one.
///
/// WHY: the provider's link placeholders trap until fork-instrument replaces
/// them. Binaryen would inline the dispatch placeholder into
/// `kandelo_continuation_enter`, leaving an `unreachable` where the
/// instrumenter expects the call it lowers.
pub fn has_local_continuations(module: &[u8]) -> Result<bool> {
    exports_function_with_prefix(module, LOCAL_CONTINUATION_PREFIX)
}

fn is_linker_job(job: &[String]) -> bool {
    executable_name(job.first().map_or("", String::as_str)) == "wasm-ld"
}

/// Environment variable that keeps a guest link's fork-capable executable
/// as wasm-ld wrote it, for the package installer to instrument: `1` defers,
/// unset or empty does not. See `LinkTarget`.
pub const DEFER_FORK_INSTRUMENTATION_ENV: &str = "KANDELO_CC_DEFER_FORK_INSTRUMENTATION";

const DEFER_FORK_INSTRUMENTATION_VALUES: &str =
    "KANDELO_CC_DEFER_FORK_INSTRUMENTATION must be 1 or unset";

/// Who prepares a linked program for fork: the link itself, or a later step.
///
/// The kernel refuses to run a program that imports `kernel.kernel_fork`
/// until the fork instrumenter has rewritten it (docs/fork-instrumentation.md).
/// A package recipe on the build machine runs passes before instrumenting
/// (local-root spill, shared-memory derivation, fork profiles), so it gets
/// the program as wasm-ld wrote it and `install_local_binary` instruments it.
/// A link for a Kandelo guest has no such later step: a program `make`
/// builds and runs there must be runnable as linked, so the link prepares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// The build machine's SDK in a cross build: fork preparation is left to
    /// the package installer.
    Cross,
    /// A link for a Kandelo guest: the guest's own driver, or the build
    /// machine's driver serving a delegated guest call (`crate::delegate`),
    /// which must write the same bytes. Shared modules and plugin hosts are
    /// prepared as before (`prepare_dynamic_link`). A fork-capable executable
    /// is instrumented as `wasm-fork-instrument <in> -o <out>` would
    /// instrument it, unless `defer_fork_executables`
    /// (`KANDELO_CC_DEFER_FORK_INSTRUMENTATION=1`) leaves it to the package
    /// installer, as a package build inside Kandelo does.
    Guest { defer_fork_executables: bool },
}

impl LinkTarget {
    /// The target this process links for: the guest's driver always links
    /// for the guest; the build machine's does when the delegation
    /// supervisor started it (`toolchain::builds_for_guest`).
    pub fn from_environment() -> Result<LinkTarget> {
        if !crate::toolchain::builds_for_guest() {
            return Ok(LinkTarget::Cross);
        }
        match std::env::var(DEFER_FORK_INSTRUMENTATION_ENV) {
            Err(std::env::VarError::NotPresent) => guest_link_target(None),
            Ok(value) => guest_link_target(Some(&value)),
            Err(std::env::VarError::NotUnicode(_)) => Err(DEFER_FORK_INSTRUMENTATION_VALUES.into()),
        }
    }
}

/// The guest link target for a `KANDELO_CC_DEFER_FORK_INSTRUMENTATION`
/// value: `1` defers, unset or empty does not, and anything else is an
/// error rather than a guess.
pub fn guest_link_target(defer: Option<&str>) -> Result<LinkTarget> {
    let defer_fork_executables = match defer {
        None | Some("") => false,
        Some("1") => true,
        Some(_) => return Err(DEFER_FORK_INSTRUMENTATION_VALUES.into()),
    };
    Ok(LinkTarget::Guest {
        defer_fork_executables,
    })
}

/// Run the compiler driver. Compile-only invocations pass straight through.
/// A link is run with clang's post-link wasm-opt (if clang schedules one)
/// held back, then finished per `is_fork_capable` and `target`. An
/// executable link passes its SDK's program ABI-contract digest as
/// `abi_contract`, which the finished program carries (`stamp_abi_contract`).
pub fn run_compiler_driver(
    compiler: &str,
    args: &[String],
    linking: bool,
    abi_contract: Option<&[u8; 32]>,
    target: LinkTarget,
) -> Result<i32> {
    run_compiler_link(compiler, args, linking, abi_contract, Passes::default(), false, target)
}

/// What a caller asked to have done to the linked module.
#[derive(Clone, Copy, Default)]
struct Passes {
    /// `-fkandelo-conservative-roots`.
    spill_roots: bool,
    /// `-fkandelo-signal-polls`.
    signal_polls: bool,
}

impl Passes {
    /// Take the flags of these passes out of `args`.
    fn take(args: &mut Vec<String>) -> Self {
        let mut take = |flag| {
            let before = args.len();
            args.retain(|arg| arg != flag);
            args.len() != before
        };
        Self { spill_roots: take("-fkandelo-conservative-roots"), signal_polls: take("-fkandelo-signal-polls") }
    }
}

fn run_compiler_link(
    compiler: &str,
    args: &[String],
    linking: bool,
    abi_contract: Option<&[u8; 32]>,
    passes: Passes,
    optimized_by_default: bool,
    target: LinkTarget,
) -> Result<i32> {
    if !linking || args.iter().any(|a| a == "-###") {
        return run_compiler_passthrough(compiler, args);
    }
    // `--no-wasm-opt` also drops the target_features section clang keeps for
    // wasm-opt to read; keep it explicitly so the link itself is unchanged.
    // Prove that against clang's own trace rather than assume it.
    let mut held_back_args = args.to_vec();
    held_back_args.push("--no-wasm-opt".into());
    held_back_args.push(format!("-Wl,{KEEP_TARGET_FEATURES}"));
    // WHY concurrent: both traces are whole clang processes the link waits
    // for. The held-back one is wanted only when clang schedules a
    // post-link wasm-opt, which it does for every optimized link once it
    // finds wasm-opt, so it starts with the first and is stopped unread when
    // not wanted.
    let tracing = start_compiler(compiler, &with_trace_flag(args))?;
    let held_back_tracing = start_compiler(compiler, &with_trace_flag(&held_back_args))?;
    let trace = tracing.finish();
    // A failing trace is a failing command: let the real run report it.
    if trace.exit_code != 0 {
        drop(held_back_tracing);
        return run_compiler_passthrough(compiler, args);
    }
    let jobs = traced_jobs(&trace.stderr)?;
    let wasm_opt: Vec<&Vec<String>> = jobs.iter().filter(|job| is_wasm_opt_job(job)).collect();
    let linkers: Vec<&Vec<String>> = jobs.iter().filter(|job| is_linker_job(job)).collect();
    // Anything else would leave facts in a module that must not carry them,
    // or optimize one that must reach the instrumenter unoptimized.
    if linkers.len() != 1 || wasm_opt.len() > 1 {
        return Err(format!(
            "clang -### emitted {} wasm-ld and {} wasm-opt jobs for a link; expected one and at most one",
            linkers.len(),
            wasm_opt.len()
        ));
    }
    let linker = linkers[0];
    let Some(output_arg) = linker
        .iter()
        .position(|a| a == "-o")
        .and_then(|i| linker.get(i + 1))
    else {
        return Err("clang -### emitted a wasm-ld job without an output".into());
    };
    // A link with no compile jobs runs the driver in this directory.
    let working_directory =
        working_directory_from_clang_trace(&trace.stderr, &cwd()).unwrap_or_else(|_| cwd());
    let output = resolve(&working_directory, output_arg);

    let link_args = if wasm_opt.len() == 1 {
        let held_back = held_back_tracing.finish();
        let held_back_jobs = if held_back.exit_code == 0 {
            traced_jobs(&held_back.stderr)?
        } else {
            Vec::new()
        };
        let held_back_linkers: Vec<&Vec<String>> = held_back_jobs
            .iter()
            .filter(|job| is_linker_job(job))
            .collect();
        if held_back_jobs.iter().any(|job| is_wasm_opt_job(job))
            || held_back_linkers.len() != 1
            || comparable_linker(&held_back_jobs, held_back_linkers[0])
                != comparable_linker(&jobs, linker)
        {
            return Err(
                "clang changed the wasm-ld command when its post-link wasm-opt was held back"
                    .into(),
            );
        }
        held_back_args
    } else {
        drop(held_back_tracing);
        args.to_vec()
    };
    let (exit_code, link_stderr) = run_compiler_passthrough_capturing_stderr(compiler, &link_args)?;
    if exit_code != 0 {
        if let Some(hint) = link_failure_hint(&link_stderr) {
            eprintln!("{hint}");
        }
        return Ok(exit_code);
    }

    // No readable output (e.g. -o /dev/null on some hosts): nothing to inspect.
    let mut module = std::fs::read(&output).ok();
    if args.iter().any(|arg| arg == "-Wl,--shared") {
        if let Some(linked) = module.as_deref().filter(|m| is_wasm_module(m)) {
            if let Some(exported) = with_memory_init_export(linked)? {
                write_output(&output, &exported)?;
                module = Some(exported);
            }
        }
    }
    // First of all changes to the code: whatever looks at it later, like the
    // fork instrumenter, has to see the polls.
    if passes.signal_polls {
        if let Some(linked) = module.as_deref().filter(|m| is_wasm_module(m)) {
            let polled = with_signal_polls(linked).and_then(|polled| {
                write_output(&output, &polled)?;
                Ok(polled)
            });
            module = Some(polled.map_err(|error| {
                let _ = std::fs::remove_file(&output);
                error
            })?);
        }
    }
    // Nobody asked for this level, so it must not cost a program compiled
    // with -g its source lines.
    let keeps_lines = optimized_by_default
        && !is_package_build()
        && match module.as_deref().filter(|m| is_wasm_module(m)) {
            Some(module) => without_custom_section(module, ".debug_info")?.is_some(),
            None => false,
        };
    let keep_names = args.iter().any(|arg| arg == KEEP_NAMES);
    // [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] skip the pass.
    let wasm_opt = wasm_opt
        .first()
        .filter(|_| !keeps_lines)
        .map(|job| post_link_wasm_opt_job(job, keep_names))
        .map(|mut job| {
            if optimized_by_default && !keep_names {
                // Binaryen inlines and merges less in a module with DWARF.
                job.insert(1, "--strip-dwarf".into());
            }
            job
        });
    // A program that maps modules is prepared for its plugins below, and
    // that must stay the last change to its code: the map it carries names
    // code offsets. Optimize one that cannot fork first.
    if let (Some(job), Some(linked), LinkTarget::Guest { .. }) = (&wasm_opt, &module, target) {
        if is_wasm_module(linked) && is_plain_module_host(linked)? {
            if let Some(stripped) = without_custom_section(linked, CALLTYPES_SECTION)? {
                write_output(&output, &stripped)?;
            }
            let exit_code = run_passthrough(&job[0], &job[1..]);
            if exit_code != 0 {
                return Ok(exit_code);
            }
            module = std::fs::read(&output).ok();
        }
    }
    if let Some(module) = module.as_deref().filter(|m| is_wasm_module(m)) {
        // An object from `-r` goes into a later link, which needs its facts
        // and its relocations. wasm-opt would leave stale relocations.
        if is_relocatable(module)? {
            return Ok(0);
        }
        let facts = wasm_artifact::read_artifact_facts(module).map_err(|error| error.0)?;
        if abi_contract.is_some() && wasm_artifact::program_extensions::uses_abi56_loader(&facts) {
            return Err("link inputs request the old ABI-56 loader; rebuild them with the current Kandelo SDK".into());
        }
        let failures = wasm_artifact::program_extensions::describe_failures(
            &facts,
            wasm_artifact::program_extensions::IMPLEMENTED,
        );
        if !failures.is_empty() {
            return Err(failures.join("; "));
        }
        // An executable is finished like any other once its roots are
        // spilled; a shared module's are spilled in `prepare_dynamic_link`.
        let spilled = if passes.spill_roots && !facts.is_relocatable {
            let spilled = spill_executable_roots(module, &facts)
                .and_then(|spilled| write_output(&output, &spilled).map(|()| spilled))
                .map_err(|error| {
                    let _ = std::fs::remove_file(&output);
                    error
                })?;
            Some(spilled)
        } else {
            None
        };
        let module = spilled.as_deref().unwrap_or(module);
        if let Some(prepared) =
            prepare_dynamic_link(module, &facts, passes.spill_roots, target).map_err(|error| {
                let _ = std::fs::remove_file(&output);
                error
            })?
        {
            write_output(&output, &prepared)?;
            stamp_abi_contract(&output, abi_contract)?;
            return Ok(0);
        }
        let continuations = has_local_continuations(module)?;
        if is_fork_capable(module)? || continuations {
            if let Some(hashed) = with_code_hash_section(module)? {
                write_output(&output, &hashed)?;
            }
            stamp_abi_contract(&output, abi_contract)?;
            // The executables the package installer would instrument
            // (scripts/install-local-binary.sh, "applying
            // wasm-fork-instrument"): fork-capable or using guest-local
            // continuations, linked, not a side module. Executables that map
            // modules were prepared above. A link's output is wasm-ld's, so
            // it is never instrumented already; the instrumenter refuses one
            // that is.
            let fork_executable = (facts.imports_kernel_fork || continuations)
                && !facts.is_relocatable
                && !facts.is_relocatable_object;
            if fork_executable
                && target
                    == (LinkTarget::Guest {
                        defer_fork_executables: false,
                    })
            {
                prepare_fork_executable(&output).map_err(|error| {
                    let _ = std::fs::remove_file(&output);
                    error
                })?;
            }
            return Ok(0);
        }
        if let Some(stripped) = without_custom_section(module, CALLTYPES_SECTION)? {
            write_output(&output, &stripped)?;
        }
    }
    // A library that binds its own symbols (`shared_link_flags`) computes their
    // addresses in a small function that every thread runs. wasm-opt inlines it
    // into the start function, which wasm-fork-instrument then cannot take
    // apart, and the library's addresses are wrong in every other thread.
    let binds_itself = args.iter().any(|arg| arg == "-Wl,--Bsymbolic");
    if let Some(job) = wasm_opt.filter(|_| !binds_itself) {
        let exit_code = run_passthrough(&job[0], &job[1..]);
        if exit_code != 0 {
            return Ok(exit_code);
        }
    }
    // Fork-capable and continuation modules return above, instrumented or
    // still unoptimized: fork-instrument inserts this same check last. Doing it here would shift indices the instrumenter
    // records.
    apply_stack_guard(&output)?;
    stamp_abi_contract(&output, abi_contract)?;
    Ok(0)
}

/// Does this program map modules, without being able to fork or using
/// guest-local continuations? Then nothing needs its code as wasm-ld wrote it.
fn is_plain_module_host(module: &[u8]) -> Result<bool> {
    use wasm_posix_program_abi::program_extensions::is_process_loader_import;
    let facts = wasm_artifact::read_artifact_facts(module).map_err(|error| error.0)?;
    Ok(!facts.is_relocatable
        && !facts.is_relocatable_object
        && facts
            .function_import_entries
            .iter()
            .any(|entry| is_process_loader_import(&entry.module, &entry.name))
        && !is_fork_capable(module)?
        && !has_local_continuations(module)?)
}

/// The program with polls for signals in its loops (`crates/signal-polls`).
fn with_signal_polls(module: &[u8]) -> Result<Vec<u8>> {
    let facts = wasm_artifact::read_artifact_facts(module).map_err(|error| error.0)?;
    if facts.is_relocatable || facts.is_relocatable_object {
        return Err("-fkandelo-signal-polls applies to a linked program, not to a library or an object (-r)".into());
    }
    if has_local_continuations(module)? {
        return Err("-fkandelo-signal-polls does not support a program with guest-local continuations: \
                    a handler would run in whichever of them polls"
            .into());
    }
    let polled = signal_polls::add_polls(module).map_err(|error| format!("cannot add signal polls: {error}"))?;
    if let Some(reason) = polled.dwarf_removed {
        eprintln!("warning: -fkandelo-signal-polls removed the debug information: {reason}");
    }
    for function in polled.outside_setjmp {
        eprintln!(
            "warning: a loop in {function} has no signal poll: it is in the same function as a setjmp, \
             but outside what the setjmp covers"
        );
    }
    Ok(polled.module)
}

/// The executable with its `i32` locals and operands mirrored on the stack
/// around calls, where a conservative GC finds them. The compiler's fork
/// facts describe the code before that, so they are dropped: the instrumenter
/// analyzes the code itself.
fn spill_executable_roots(
    module: &[u8],
    facts: &wasm_artifact::ArtifactFacts,
) -> Result<Vec<u8>> {
    if facts.is_relocatable_object {
        return Err(
            "-fkandelo-conservative-roots applies to a linked program or shared library, \
             not to a relocatable object (-r)"
                .into(),
        );
    }
    let spilled = wasm_local_root_spill::spill(module, &Default::default())
        .map_err(|error| format!("cannot spill the program's GC roots: {error:#}"))?;
    Ok(without_custom_section(&spilled, CALLTYPES_SECTION)?.unwrap_or(spilled))
}

/// Prepare plugins and their hosts at link time when linking for a Kandelo
/// guest (`LinkTarget::Guest`). The cross SDK leaves fork preparation to the
/// package installer as usual.
fn prepare_dynamic_link(
    module: &[u8],
    facts: &wasm_artifact::ArtifactFacts,
    spill_roots: bool,
    target: LinkTarget,
) -> Result<Option<Vec<u8>>> {
    let spilled = (spill_roots && facts.is_relocatable)
        .then(|| wasm_local_root_spill::spill(module, &Default::default()))
        .transpose()
        .map_err(|error| format!("cannot spill shared-module GC roots: {error:#}"))?;

    if matches!(target, LinkTarget::Guest { .. }) {
        use fork_instrument::{Options, SideModules, native, pipeline};
        use wasm_posix_program_abi::program_extensions::is_process_loader_import;
        // Private spool files for the instrumenter: memfd in the guest, an
        // unlinked temporary file on the build machine. The bytes are the
        // same either way.
        #[cfg(target_os = "kandelo")]
        let storage = fork_instrument::artifact_io::MemfdSpoolStorage;
        #[cfg(not(target_os = "kandelo"))]
        let storage = fork_instrument::artifact_io::TemporarySpoolStorage;

        if facts.is_relocatable {
            // Add any missing guard imports before the fork pass records
            // indices for the shared module.
            let input = spilled.as_deref().unwrap_or(module);
            let guarded = stack_check::guard_stack_pointer(input, true)?;
            let prepared = native::instrument_side_module_with_storage(
                guarded.as_deref().unwrap_or(input),
                Default::default(),
                &storage,
            )
            .map_err(|error| format!("cannot prepare shared module: {error:#}"))?;
            return Ok(Some(prepared.bytes.bytes().to_vec()));
        }
        if facts
            .function_import_entries
            .iter()
            .any(|entry| is_process_loader_import(&entry.module, &entry.name))
        {
            // Instrument even a non-forking plugin host so it can own a
            // prepared plugin's activation. A forking host has to account
            // for plugin entries it cannot know about while linking.
            let options = Options {
                side_modules: if facts.imports_kernel_fork {
                    SideModules::AssumeAllEntriesForkReturning
                } else {
                    SideModules::TracedEntries
                },
                facts: false,
                ..Default::default()
            };
            let prepared = pipeline::run(
                module,
                &options,
                pipeline::Settings {
                    optimize: "none",
                    wasm_opt: std::ffi::OsStr::new("wasm-opt"),
                    keep_names: true,
                    debug_map: false,
                    debug_map_if_present: false,
                    output_bytes: pipeline::DEFAULT_ARTIFACT_BYTES,
                    original: None,
                    require_facts: false,
                },
            )
            .map_err(|error| format!("cannot prepare shared-module host: {error:#}"))?;
            return Ok(Some(prepared.bytes().to_vec()));
        }
    }

    if let Some(spilled) = spilled {
        let guarded = stack_check::guard_stack_pointer(&spilled, true)?;
        return Ok(Some(guarded.unwrap_or(spilled)));
    }
    Ok(None)
}

/// Reject a `__stack_pointer` that would leave the thread's stack window
/// before the assignment is committed. Relocatable objects are left alone.
fn apply_stack_guard(output: &str) -> Result<()> {
    let Ok(module) = std::fs::read(output) else {
        return Ok(());
    };
    if !is_wasm_module(&module) || is_relocatable(&module)? {
        return Ok(());
    }
    if let Some(guarded) = stack_check::guard(&module, true)? {
        if let Some(reason) = &guarded.dwarf_removed {
            eprintln!(
                "kandelo: removed DWARF from {output}, which could not be moved with the \
                 shadow-stack check: {reason}"
            );
        }
        write_output(output, &guarded.module)?;
    }
    Ok(())
}

/// Instrument the executable at `output`, which can fork or uses guest-local
/// continuations, in place, as `wasm-fork-instrument <output> -o <output>`
/// does with its default options
/// (`fork_instrument::pipeline::prepare_executable`).
fn prepare_fork_executable(output: &str) -> Result<()> {
    let module =
        std::fs::read(output).map_err(|error| format!("cannot read {output}: {error}"))?;
    let prepared = fork_instrument::pipeline::prepare_executable(&module)
        .map_err(|error| format!("cannot prepare {output} for fork: {error:#}"))?;
    write_output(output, &prepared)
}

/// Guidance for a link that failed on a symbol Kandelo deliberately leaves
/// out of libc.a, naming the opt-in library and why it is not the default.
pub fn link_failure_hint(linker_stderr: &str) -> Option<&'static str> {
    let undefined = |symbol: &str| {
        linker_stderr.lines().any(|line| {
            line.split("undefined symbol: ").skip(1).any(|rest| {
                rest.strip_prefix(symbol).is_some_and(|after| {
                    !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                })
            })
        })
    };
    undefined("mprotect").then_some(MPROTECT_LINK_HINT)
}

const MPROTECT_LINK_HINT: &str = "kandelo: mprotect() is not linked by default. \
WebAssembly memory has no page protection, so Kandelo cannot make memory read-only, \
inaccessible or executable. If this program only uses mprotect() to make memory \
readable and writable (for example to commit a PROT_NONE reservation), link \
-lkandelo-mprotect: its mprotect() accepts PROT_READ|PROT_WRITE (with or without \
PROT_EXEC) and fails with ENOTSUP for a request that would remove read or write \
access. See \"Opt-in libraries for unsupported APIs\" in docs/sdk-guide.md.";

#[cfg(test)]
mod executable_root_tests {
    use super::*;

    const PROGRAM: &str = r#"(module
      (import "env" "alloc" (func $alloc (result i32)))
      (memory 1)
      (global $__stack_pointer (mut i32) (i32.const 65536))
      (func (export "_start") (local $value i32)
        (local.set $value (call $alloc))
        (drop (call $alloc))
        (drop (local.get $value)))
      (@custom "kandelo.calltypes" "facts"))"#;

    fn spill(module: &[u8]) -> Result<Vec<u8>> {
        let facts = wasm_artifact::read_artifact_facts(module).map_err(|error| error.0)?;
        spill_executable_roots(module, &facts)
    }

    fn describe(module: &[u8]) -> (bool, usize) {
        let (mut facts, mut stores) = (false, 0);
        for payload in wasmparser::Parser::new(0).parse_all(module) {
            match payload.unwrap() {
                wasmparser::Payload::CustomSection(section) => {
                    facts |= section.name() == CALLTYPES_SECTION;
                }
                wasmparser::Payload::CodeSectionEntry(body) => {
                    stores += body
                        .get_operators_reader()
                        .unwrap()
                        .into_iter()
                        .filter(|op| matches!(op, Ok(wasmparser::Operator::I32Store { .. })))
                        .count();
                }
                _ => {}
            }
        }
        (facts, stores)
    }

    #[test]
    fn a_program_keeps_its_live_values_on_the_stack_and_loses_stale_fork_facts() {
        let module = wat::parse_str(PROGRAM).unwrap();
        assert_eq!(describe(&module), (true, 0));
        let (facts, stores) = describe(&spill(&module).unwrap());
        assert!(!facts, "the compiler's facts describe the code before the spill");
        assert!(stores > 0, "the value is in memory across the second call");
    }

    /// An `-r` output is an input of a later link, which spills it if asked.
    #[test]
    fn a_relocatable_object_is_refused() {
        let object = wat::parse_str(r#"(module (@custom "linking" "\02"))"#).unwrap();
        let error = spill(&object).unwrap_err();
        assert!(error.contains("relocatable object"), "{error}");
    }
}

#[cfg(test)]
mod signal_poll_tests {
    use super::{Passes, with_signal_polls};

    #[test]
    fn the_flags_of_passes_are_not_for_clang() {
        let mut args: Vec<String> = ["a.c", "-fkandelo-signal-polls", "-O2"].map(String::from).into();
        let passes = Passes::take(&mut args);
        assert_eq!((passes.signal_polls, passes.spill_roots), (true, false));
        assert_eq!(args, ["a.c", "-O2"]);
        assert!(!Passes::take(&mut args).signal_polls);
    }

    #[test]
    fn a_library_and_an_object_are_refused() {
        for section in [r#"(@custom "dylink.0" (before first) "")"#, r#"(@custom "linking" "\02")"#] {
            let module = wat::parse_str(format!("(module {section})")).unwrap();
            let error = with_signal_polls(&module).unwrap_err();
            assert!(error.contains("applies to a linked program"), "{section}: {error}");
        }
    }
}

#[cfg(test)]
mod link_hint_tests {
    use super::{library_path_map_flags, link_failure_hint, run_path_flags};

    #[test]
    fn the_environment_gives_a_run_path_only_when_the_command_line_does_not() {
        let flags = |args: &[&str], run_path| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            run_path_flags(&args, run_path)
        };
        assert_eq!(
            flags(&["a.c", "-lpq"], Some("/opt/libpq/lib::/usr/local/lib")),
            ["-Xlinker", "-rpath", "-Xlinker", "/opt/libpq/lib", "-Xlinker", "-rpath", "-Xlinker", "/usr/local/lib"]
        );
        assert!(flags(&["a.c", "-Wl,--as-needed,-rpath,/a"], Some("/b")).is_empty());
        assert!(flags(&["a.c", "-Xlinker", "-rpath", "-Xlinker", "/a"], Some("/b")).is_empty());
        assert!(flags(&["a.c"], Some("")).is_empty());
        assert!(flags(&["a.c"], None).is_empty());
    }

    #[test]
    fn a_delegated_link_finds_run_paths_of_the_guest_on_the_host() {
        let map = |host: &str, guest: &str| (host.to_string(), guest.to_string());
        assert_eq!(
            library_path_map_flags(vec![map("/tmp", "/tmp"), map("/h/usr", "/usr"), map("/h/local", "/usr/local")]),
            ["-Xlinker", "--kandelo-path-map=/usr/local=/h/local", "-Xlinker", "--kandelo-path-map=/usr=/h/usr"]
        );
    }

    #[test]
    fn names_the_mprotect_opt_in_for_an_undefined_mprotect() {
        let stderr = "wasm-ld: error: /tmp/a.o: undefined symbol: mprotect\n\
            clang: error: linker command failed with exit code 1\n";
        let hint = link_failure_hint(stderr).expect("hint");
        assert!(hint.contains("-lkandelo-mprotect"));
        assert!(hint.contains("ENOTSUP"));
    }

    #[test]
    fn stays_quiet_for_other_symbols() {
        assert_eq!(
            link_failure_hint("wasm-ld: error: a.o: undefined symbol: mprotect_all\n"),
            None
        );
        assert_eq!(
            link_failure_hint("wasm-ld: error: a.o: undefined symbol: __mprotect\n"),
            None
        );
        assert_eq!(
            link_failure_hint("wasm-ld: error: a.o: undefined symbol: getcontext\n"),
            None
        );
        assert_eq!(link_failure_hint(""), None);
    }
}

/// Append the SDK's `kandelo.abi.contract` digest to a linked program, after
/// every other post-link edit.
///
/// WHY at link time: the host compares this digest with the running kernel's
/// before it runs a program, and refuses a mismatch, but admits a program
/// without one unchecked, with a warning. Stamping only where packages are
/// admitted left every program linked elsewhere unchecked: test programs, ad
/// hoc builds, and the tools a build compiles and then runs inside Kandelo.
/// wasm-opt and the fork instrumenter keep the section, and package
/// admission accepts a stamp equal to its own.
///
/// A relocatable object is not a program: a later link would concatenate its
/// section into the program it ends up in.
fn stamp_abi_contract(output: &str, abi_contract: Option<&[u8; 32]>) -> Result<()> {
    let Some(digest) = abi_contract else {
        return Ok(());
    };
    // No readable output (e.g. -o /dev/null on some hosts): nothing to stamp.
    let Ok(module) = std::fs::read(output) else {
        return Ok(());
    };
    if !is_wasm_module(&module) || is_relocatable(&module)? {
        return Ok(());
    }
    if let Some(stamped) = with_abi_contract_section(&module, digest)? {
        write_output(output, &stamped)?;
    }
    Ok(())
}

fn write_output(path: &str, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).map_err(|error| format!("cannot write {path}: {error}"))
}

/// Does this invocation only print the jobs it would run (`-###`)? Clang
/// runs nothing then, so the SDK compiles nothing either: not its glue, and
/// not the compiler plugin, whose path the printed compile jobs name. The
/// traces that decide the link's SDK flags are themselves `-###` runs and
/// still run, so the printed link is the link a real run would make.
pub fn is_dry_run(user_args: &[String]) -> bool {
    user_args.iter().any(|arg| arg == "-###")
}

/// Does this invocation compile anything (and so need the facts plugin)?
pub fn may_compile(user_args: &[String], arch: WasmArch) -> Result<bool> {
    let parsed = parse_args(&filter_args(user_args, arch).filtered)?;
    Ok(!parsed.source_files.is_empty()
        || parsed.compile_only
        || parsed.assembly_only
        || needs_linking(&parsed))
}

/// The shared entry of wasm{32,64}posix-cc and -c++: the exit status.
pub fn compiler_main(arch: WasmArch, language: Language, user_args: &[String]) -> Result<i32> {
    // Build systems use compiler response files once their link command grows.
    // Apply the same SDK target/flag/glue contract inside them as on argv.
    // Linker-only -Wl,@file remains governed by the traced linker preparation.
    let directory = cwd();
    let expanded = expand_response_files(user_args, &mut |path| {
        Ok(read_llvm_response_file(path, &directory))
    })?;
    let mut user_args = expanded;
    let passes = Passes::take(&mut user_args);
    let user_args = user_args.as_slice();
    let mut toolchain = crate::toolchain::resolve_toolchain(arch)?;
    if user_args == ["--print-kandelo-sdk"] {
        return print_sdk_identity(&toolchain);
    }
    let compiler = match language {
        Language::C => toolchain.cc.clone(),
        Language::Cxx => toolchain.cxx.clone(),
    };
    let dry_run = is_dry_run(user_args);
    if may_compile(user_args, arch)? {
        // A dry run prints the plugin's path; only a compile loads it.
        toolchain.calltypes_plugin = Some(if dry_run {
            crate::plugin::locate_calltypes_plugin(&toolchain.cc)?
        } else {
            crate::plugin::ensure_calltypes_plugin(&toolchain.cc)?
        });
    }
    let executable_linker =
        prepare_executable_linker(user_args, &mut toolchain, arch, language, &compiler)?;
    // Validated for every invocation, so a bad selection fails at the first
    // compile rather than at a configure test's link.
    let fiction_flags = parse_args(&filter_args(user_args, arch).filtered)?.fictions;
    let fiction_selections = crate::fictions::selections_from_environment(&fiction_flags)?;
    let glue = compile_executable_glue(
        user_args,
        &toolchain,
        arch,
        language,
        executable_linker,
        &fiction_selections,
        passes.signal_polls,
        dry_run,
    )?;
    // An executable link links the glue, and carries the glue's digest.
    let abi_contract = glue
        .as_ref()
        .map(|_| read_abi_contract_digest(&toolchain.glue_dir))
        .transpose()?;
    let mut args = build_clang_args(
        user_args,
        &toolchain,
        arch,
        language,
        executable_linker,
        glue.as_ref().map(|(objects, _)| objects),
    )?;
    let parsed = parse_args(&filter_args(user_args, arch).filtered)?;
    // Only an executable link has glue.
    let default_optimization = glue
        .as_ref()
        .and_then(|_| default_link_optimization(&parsed, user_args, is_package_build()));
    args.extend(default_optimization.map(String::from));
    let linking = needs_linking(&parsed) && executable_linker != Some(LinkerPreparation::NoLink);
    let result = run_compiler_link(
        &compiler,
        &args,
        linking,
        abi_contract.as_ref(),
        passes,
        default_optimization.is_some(),
        LinkTarget::from_environment()?,
    );
    drop(glue);
    result
}

#[cfg(test)]
mod compiler_response_tests {
    use super::*;

    #[test]
    fn long_compiler_commands_preserve_order_and_quoting_in_private_response_files() {
        let mut args = vec![
            "space path.o".to_string(),
            "-DQUOTE=\"hello\"".to_string(),
            "-DBACKSLASH=a\\b".to_string(),
            "-DMULTILINE=a\nb".to_string(),
        ];
        args.extend((0..1000).map(|i| format!("/long dependency path/{i}.a")));
        let (command, owner) = compiler_command_args(&args).unwrap();
        let owner = owner.expect("long command needs owned response storage");
        assert_eq!(
            command,
            [format!("@{}", owner.path().join("command.rsp").display())]
        );
        let encoded = std::fs::read_to_string(owner.path().join("command.rsp")).unwrap();
        assert_eq!(tokenize_gnu_response_file(&encoded), args);
        let path = owner.path().to_path_buf();
        drop(owner);
        assert!(!path.exists());
    }
}

/// Identify the SDK used by an external compiler that caches linked outputs.
fn print_sdk_identity(toolchain: &Toolchain) -> Result<i32> {
    let sysroot = std::fs::canonicalize(&toolchain.sysroot)
        .map_err(|error| format!("cannot resolve sysroot {}: {error}", toolchain.sysroot))?;
    let sysroot = sysroot
        .to_str()
        .filter(|path| !path.contains(['\n', '\r']))
        .ok_or("SDK identity requires a UTF-8 sysroot path without line breaks")?;
    println!(
        "{sysroot}\n{}",
        crate::glue_cache::hex(&sdk_identity(toolchain)?)
    );
    Ok(0)
}

/// A digest of the SDK files whose change changes what a link produces: the
/// ABI contract, the LLVM location, the startup object, libc, the host import
/// allowance, the glue sources and headers, and this driver.
pub fn sdk_identity(toolchain: &Toolchain) -> Result<[u8; 32]> {
    use sha2::{Digest, Sha256};

    let mut hash = Sha256::new();
    hash.update(read_abi_contract_digest(&toolchain.glue_dir)?);
    hash.update(toolchain.llvm_dir.as_bytes());
    hash.update([0]);
    let mut inputs = vec![
        join(&toolchain.sysroot, "lib/crt1.o"),
        join(&toolchain.sysroot, "lib/libc.a"),
        host_imports_allowance(&toolchain.glue_dir),
    ];
    let glue = glue_sources(toolchain, true);
    inputs.extend(glue.leading);
    inputs.extend(glue.loader);
    inputs.extend(glue.fallback);
    inputs.extend(
        std::fs::read_dir(&toolchain.glue_dir)
            .map_err(|error| format!("cannot read SDK glue directory: {error}"))?
            .filter_map(|entry| match entry {
                Ok(entry) if entry.path().extension().is_some_and(|ext| ext == "h") => {
                    Some(Ok(entry.path().to_string_lossy().into_owned()))
                }
                Ok(_) => None,
                Err(error) => Some(Err(format!("cannot read SDK glue directory: {error}"))),
            })
            .collect::<Result<Vec<_>>>()?,
    );
    inputs.sort_unstable();
    let driver =
        std::env::current_exe().map_err(|error| format!("cannot locate SDK driver: {error}"))?;
    for path in inputs
        .iter()
        .map(std::path::Path::new)
        .chain([driver.as_path()])
    {
        let bytes = std::fs::read(path)
            .map_err(|error| format!("cannot read SDK input {}: {error}", path.display()))?;
        hash.update(Sha256::digest(bytes));
    }
    Ok(hash.finalize().into())
}
