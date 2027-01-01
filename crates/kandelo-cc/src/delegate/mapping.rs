//! Translating a guest SDK command into the same command on the build
//! machine, or refusing to.
//!
//! The guest names files by guest paths. The build machine can reach only
//! the guest directories that are host directories: the host-backed mounts
//! (a guest build's `/build` workspace and its read-only inputs) and the
//! SDK's own sysroot and glue, which the host holds byte-identical copies
//! of. Every argument that names a file is translated to the host path of
//! the same file, or the whole command is refused and runs in the guest.
//!
//! Refusal is the answer whenever the translation could change what the
//! command does: a path outside those directories, a path whose host
//! resolution leaves its directory (a symbolic link the guest would resolve
//! differently), an option this module does not know to be path-free, an
//! option that would load or run another program, or a request for
//! information about the toolchain itself (`-v`, `-print-*`), which must
//! describe the guest's toolchain.
//!
//! A relative path keeps its spelling: the native tool runs in the host
//! directory of the guest's working directory, so the same spelling names
//! the same file, and output that echoes it (`__FILE__`, line markers,
//! dependency files) stays exactly what the guest tool would write.

use super::Tool;
use super::translate::is_plain_path;
use crate::flags::{ResponseFileContents, expand_response_files};
use crate::toolchain::{LIBRARY_PATH_ENV, library_path_dirs};
use std::path::Path;

/// A guest directory the build machine can reach.
#[derive(Clone, Debug)]
pub struct Root {
    /// Absolute, normalized guest path.
    pub guest: String,
    /// Canonical host path of the same directory.
    pub host: String,
    /// Whether the guest may write it (a read-only mount or the SDK may not
    /// be written natively either).
    pub writable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// What the supervisor does with the tool's standard output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StdoutMode {
    /// Pass through unchanged (objects written to `-o -`, archive members).
    Raw,
    /// Preprocessed source: rewrite line-marker file names.
    LineMarkers,
    /// Text naming files (`nm` listings): rewrite paths.
    Paths,
    /// Dependency rules (`-M`, `-MM`): rewrite paths and lay the rules out
    /// as clang would for the guest paths.
    DependencyRules,
}

#[derive(Debug)]
pub struct Plan {
    /// The tool's arguments on the build machine.
    pub args: Vec<String>,
    /// Host directory to run in.
    pub host_cwd: String,
    /// Whether the tool reads standard input (an input named `-`). Only
    /// then does the guest relay its standard input; otherwise the guest's
    /// input stays unread, as the guest tool would leave it.
    pub reads_stdin: bool,
    pub stdout: StdoutMode,
    /// Host files that may be written dependency files: rewrite their paths
    /// and lay their rules out for the guest paths.
    pub rewrite_dependencies: Vec<String>,
    /// Host files that may hold preprocessed output: rewrite line markers.
    pub rewrite_line_markers: Vec<String>,
    /// The guest's local directories the tool searches by default
    /// (`toolchain::LocalDirs`), as `(host, guest)` paths: those on a
    /// host-backed mount (`local_dirs`).
    pub local_dirs: Vec<(String, String)>,
    /// The guest's `LIBRARY_PATH`, with host paths (`library_path`).
    pub library_path: Option<String>,
}

pub struct PathMap {
    roots: Vec<Root>,
    /// The guest directory of the sysroot's libraries, and the host's copy.
    system_libraries: Option<(String, String)>,
}

fn is_under(path: &str, root: &str) -> bool {
    root == "/"
        || path == root
        || (path.starts_with(root) && path.as_bytes().get(root.len()) == Some(&b'/'))
}

/// Lexically normalize an absolute path (`.` and `..` removed). `None` when
/// `..` climbs above `/`.
fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

impl PathMap {
    /// Roots must be plain absolute paths (see `translate::is_plain_path`);
    /// host roots are canonicalized here.
    pub fn new(roots: Vec<Root>) -> Result<PathMap, String> {
        let mut out = Vec::with_capacity(roots.len());
        for root in roots {
            if !is_plain_path(&root.guest) || normalize(&root.guest).as_deref() != Some(&root.guest) {
                return Err(format!("guest root {} is not a plain normalized path", root.guest));
            }
            let host = std::fs::canonicalize(&root.host)
                .map_err(|error| format!("host root {}: {error}", root.host))?
                .to_string_lossy()
                .into_owned();
            if !is_plain_path(&host) {
                return Err(format!("host root {host} contains characters a rewrite would need to escape"));
            }
            out.push(Root { guest: root.guest, host, writable: root.writable });
        }
        // Longest guest root first, so a nested mount wins.
        out.sort_by(|a, b| b.guest.len().cmp(&a.guest.len()));
        Ok(PathMap { roots: out, system_libraries: None })
    }

    /// Let commands search `guest`, the sysroot's library directory, by name.
    ///
    /// WHY not a root: the copy at `host` lacks the other programs'
    /// directories in there, so a path below `guest` needs a root of its own.
    /// Looking up `-lfoo` in it is what the tool does by default anyway.
    pub fn with_system_libraries(mut self, guest: &str, host: &str) -> PathMap {
        self.system_libraries = Some((guest.into(), host.into()));
        self
    }

    pub fn roots(&self) -> &[Root] {
        &self.roots
    }

    fn root_for(&self, guest: &str) -> Option<&Root> {
        self.roots.iter().find(|root| is_under(guest, &root.guest))
    }

    /// The host directory of the guest working directory. The working
    /// directory must be writable: tools write files relative to it.
    pub fn host_cwd(&self, guest_cwd: &str) -> Result<String, String> {
        if normalize(guest_cwd).as_deref() != Some(guest_cwd) {
            return Err(format!("the working directory {guest_cwd} is not a normalized absolute path"));
        }
        let root = self
            .root_for(guest_cwd)
            .ok_or_else(|| format!("the working directory {guest_cwd} is not on a host-backed mount"))?;
        if !root.writable {
            return Err(format!("the working directory {guest_cwd} is on a read-only mount"));
        }
        let host = format!("{}{}", root.host, &guest_cwd[root.guest.len()..]);
        check_contained(&host, root, Access::Read)?;
        Ok(host)
    }
}

/// Does `host` resolve, on the host, inside `root`? Follows symbolic links
/// in the part that exists; the rest will be created as named.
fn check_contained(host: &str, root: &Root, access: Access) -> Result<(), String> {
    let mut existing = Path::new(host);
    let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
    loop {
        if std::fs::symlink_metadata(existing).is_ok() {
            break;
        }
        // `Path::file_name` is `None` for a final `..`, so read the component.
        let name = match existing.components().next_back() {
            Some(std::path::Component::Normal(name)) => name,
            Some(std::path::Component::ParentDir) => std::ffi::OsStr::new(".."),
            _ => return Err(format!("{host} has no existing directory")),
        };
        let Some(parent) = existing.parent() else {
            return Err(format!("{host} has no existing directory"));
        };
        missing.push(name);
        existing = parent;
    }
    if missing.iter().any(|name| *name == "..") {
        // WHY: a `..` after a directory that does not exist names no file
        // when the system resolves it, on the guest and the host alike, so
        // the tool sees the same missing path on both. A tool that drops the
        // `..` textually instead (as clang does with an include directory)
        // reaches the path without it, which could leave the mount. Delegate
        // only when that path is contained too. Configure scripts pass such
        // paths: ncurses' C++ checks use a literal `-I${srcdir}/../include`.
        let lexical = normalize(host).ok_or_else(|| format!("{host} climbs above /"))?;
        if !is_under(&lexical, &root.host) {
            return Err(format!("{host} climbs out of a directory that does not exist"));
        }
        return check_contained(&lexical, root, access);
    }
    let canonical = std::fs::canonicalize(existing)
        .map_err(|error| format!("{} cannot be resolved on the host: {error}", existing.display()))?;
    let canonical = canonical.to_string_lossy();
    if !is_under(&canonical, &root.host) {
        return Err(format!(
            "{host} resolves outside {} on the host (a symbolic link the guest resolves differently)",
            root.guest
        ));
    }
    if access == Access::Write && !root.writable {
        return Err(format!("{host} would be written, but {} is read-only", root.guest));
    }
    Ok(())
}

pub struct Mapper<'a> {
    map: &'a PathMap,
    guest_cwd: &'a str,
    host_cwd: String,
}

fn check_same(guest: &str, native: &str) -> Result<(), String> {
    if native == guest {
        return Ok(());
    }
    Err(format!("{guest} is {native} on the build machine, and the compiler records the paths it uses"))
}

impl<'a> Mapper<'a> {
    pub fn new(map: &'a PathMap, guest_cwd: &'a str) -> Result<Mapper<'a>, String> {
        Ok(Mapper { map, guest_cwd, host_cwd: map.host_cwd(guest_cwd)? })
    }

    pub fn host_cwd(&self) -> &str {
        &self.host_cwd
    }

    /// A path that names the same file under the same name on both systems, for
    /// a compiler that writes the paths it reads into its output.
    pub fn same(&self, path: &str, access: Access) -> Result<(), String> {
        check_same(path, &self.path(path, access)?)
    }

    /// The same for the working directory, as the guest names it.
    pub fn same_cwd(&self, guest_cwd: &str) -> Result<(), String> {
        check_same(guest_cwd, &self.host_cwd)
    }

    /// A library search directory. libtool passes `-L/usr/lib` to every C++
    /// link, as it copies the directories the compiler's `-v` prints.
    fn library_dir(&self, path: &str) -> Result<String, String> {
        match &self.map.system_libraries {
            Some((guest, host))
                if path.starts_with('/')
                    && normalize(path).as_ref() == Some(guest)
                    && self.map.root_for(guest).is_none() =>
            {
                Ok(host.clone())
            }
            _ => self.path(path, Access::Read),
        }
    }

    /// The build machine's spelling of the guest path `path`, after checking
    /// that it names the same file there.
    pub fn path(&self, path: &str, access: Access) -> Result<String, String> {
        if path.is_empty() {
            return Err("an empty path argument".into());
        }
        // The null device is the same device on both systems.
        if path == "/dev/null" {
            return Ok(path.into());
        }
        let absolute = path.starts_with('/');
        let joined = if absolute { path.to_string() } else { format!("{}/{path}", self.guest_cwd) };
        let guest = normalize(&joined).ok_or_else(|| format!("{path} climbs above /"))?;
        let root = self
            .map
            .root_for(&guest)
            .ok_or_else(|| format!("{path} is not on a host-backed mount"))?;
        let host = if absolute {
            if !is_under(path, &root.guest) {
                return Err(format!("{path} reaches {} only through `.` or `..`", root.guest));
            }
            format!("{}{}", root.host, &path[root.guest.len()..])
        } else {
            // A relative path must stay inside the working directory's mount:
            // its spelling is resolved against the host working directory.
            let cwd_root = self.map.root_for(self.guest_cwd);
            if cwd_root.map(|r| &r.guest) != Some(&root.guest) {
                return Err(format!("{path} leaves the working directory's mount"));
            }
            format!("{}/{path}", self.host_cwd)
        };
        check_contained(&host, root, access)?;
        Ok(if absolute { host } else { path.to_string() })
    }

    /// An input the tool reads. It must exist: a name that does not may be
    /// the value of an option this module does not know, which could be an
    /// output, and the guest tool reports a missing input in its own words.
    pub fn input(&self, path: &str) -> Result<String, String> {
        let native = self.path(path, Access::Read)?;
        let host = if native.starts_with('/') { native.clone() } else { format!("{}/{native}", self.host_cwd) };
        if std::fs::metadata(&host).is_err() {
            return Err(format!("{path} does not exist (it may be the value of an option this command cannot translate)"));
        }
        Ok(native)
    }

    fn read_response_file(&self, path: &str) -> Result<Option<ResponseFileContents>, String> {
        let native = self.path(path, Access::Read)?;
        let host = if native.starts_with('/') { native } else { format!("{}/{native}", self.host_cwd) };
        let Ok(bytes) = std::fs::read(&host) else { return Ok(None) };
        let contents = crate::driver::decode_llvm_response_file(&bytes)?;
        let identity = std::fs::canonicalize(&host).map_err(|e| e.to_string())?.to_string_lossy().into_owned();
        Ok(Some(ResponseFileContents { contents, identity }))
    }

    /// Expand `@file` arguments the way the guest driver does, reading each
    /// response file at its host path.
    fn expand(&self, args: &[String]) -> Result<Vec<String>, String> {
        let expanded = expand_response_files(args, &mut |path| self.read_response_file(path))?;
        if let Some(missing) = expanded.iter().find(|arg| arg.starts_with('@')) {
            return Err(format!("response file {missing} cannot be read"));
        }
        Ok(expanded)
    }
}

/// Options that report the toolchain itself. The guest's toolchain must
/// answer them: a native answer would name the build machine's.
fn reports_toolchain(arg: &str) -> bool {
    matches!(arg, "-v" | "--version" | "-###" | "-help" | "--help" | "--help-hidden" | "-V" | "-qversion" | "-version")
        || arg.starts_with("-print")
        || arg.starts_with("--print")
        || arg.starts_with("-dump")
}

/// Options that would load or run another program, read a configuration the
/// guest cannot see, or write files the supervisor does not know to rewrite.
fn refused_option(arg: &str) -> Option<&'static str> {
    const EXACT: &[&str] = &[
        "-Xpreprocessor", "-Xassembler", "-MJ", "-B", "-T", "-F", "-iprefix", "-iwithprefix",
        "-iwithprefixbefore", "-include-pch", "-ivfsoverlay", "-vfsoverlay", "-resource-dir", "--config",
        "-specs", "-working-directory", "-cc1", "-cc1as", "-no-integrated-as", "-fno-integrated-as",
        "--gcc-toolchain", "--gcc-install-dir", "-save-temps", "-fmodules", "-fcxx-modules",
        // The separate form of `--sysroot=` and `-isysroot`.
        "--sysroot",
        // Files the supervisor does not rewrite, and whose names it would
        // otherwise take for inputs.
        "--serialize-diagnostics", "-serialize-diagnostics", "-dependency-file", "-dependency-dot",
    ];
    const PREFIXES: &[&str] = &[
        "-Wp,", "-Wa,", "-B", "-fplugin", "-fpass-plugin", "-fprofile-", "-fsanitize-ignorelist",
        "-fsanitize-blacklist", "-fsanitize-coverage-", "-fcoverage-prefix-map", "-fmodules-", "-fmodule-",
        "-fprebuilt-module-path",
        "-fcrash-diagnostics", "-fdebug-compilation-dir", "-ffile-compilation-dir",
        "-fcoverage-compilation-dir", "-ftime-trace", "-fsave-optimization-record", "-foptimization-record",
        "-fuse-ld", "--ld-path", "-fxray-", "-fbasic-block-sections", "-save-temps", "-ccc-", "--driver-mode",
        "--config", "-MJ", "-resource-dir", "--sysroot=", "-isysroot", "--gcc-", "-fembed-offload",
    ];
    // Clang's long spellings of options this module handles by their short
    // names (`--output` is `-o`, `--write-dependencies` is `-MD`): refused
    // rather than taught twice, since a missed one would take an output for
    // an input.
    const LONG_ALIASES: &[&str] = &[
        "--output", "--include", "--imacros", "--library-directory", "--prefix", "--write-dependencies",
        "--write-user-dependencies", "--dependencies", "--user-dependencies", "--preprocess",
        "--assemble", "--compile", "--for-linker", "--force-link", "--language", "--dependency-",
        "--serialize-", "--save-temps", "--sysroot", "--system-header-prefix", "--no-system-header-prefix",
    ];
    // `lld` is the SDK's own linker, which every link uses; any other value
    // may name a program of the guest's.
    if arg == "-fuse-ld=lld" {
        return None;
    }
    // Records no path and links the SDK's own runtime. With `=`, it names a
    // file.
    if arg == "-fprofile-instr-generate" {
        return None;
    }
    if EXACT.contains(&arg) || PREFIXES.iter().any(|p| arg.starts_with(p)) {
        return Some("it loads, runs or reads something only the guest can resolve");
    }
    if LONG_ALIASES.iter().any(|alias| arg.starts_with(alias)) {
        return Some("this long spelling is not delegated; its short form is");
    }
    None
}

/// The prefix maps of debug info and `__FILE__`: `-ffile-prefix-map=OLD=NEW`
/// and its debug-only and macro-only forms. Homebrew's build environment
/// passes `-ffile-prefix-map=<build directory>=.` to every compile.
const PREFIX_MAP_OPTIONS: &[&str] = &["-ffile-prefix-map=", "-fdebug-prefix-map=", "-fmacro-prefix-map="];

/// A prefix map with its old prefix spelled as the build machine names it.
/// Clang replaces the old prefix where it starts a path it records, and the
/// native tool records host paths, so the old prefix is translated like any
/// path the command reads; the new one is text, recorded as written. The
/// driver puts a delegated run's own host-to-guest maps before the caller's
/// flags, and clang applies the last map that matches, so this one wins for
/// its prefix as it does in the guest. `Ok(None)` when `arg` is no prefix map.
fn prefix_map(mapper: &Mapper<'_>, arg: &str) -> Result<Option<String>, String> {
    let Some(option) = PREFIX_MAP_OPTIONS.iter().find(|option| arg.starts_with(**option)) else {
        return Ok(None);
    };
    // Clang splits at the first `=`, as here.
    let Some((old, new)) = arg[option.len()..].split_once('=') else {
        return Err(format!("{arg} has no `=` between its old and new prefix"));
    };
    // WHY: a relative prefix matches paths as clang spells them, which
    // follow the working directory on each machine differently.
    if !old.starts_with('/') {
        return Err(format!("{arg}: only an absolute old prefix is translated"));
    }
    Ok(Some(format!("{option}{}={new}", mapper.path(old, Access::Read)?)))
}

/// Precompiled headers, which CMake makes and uses through `-Xclang`:
/// `-Xclang -emit-pch` with `-Xclang -include -Xclang <header>`, then
/// `-Xclang -include-pch -Xclang <file>` in every compile that uses it.
/// Takes the frontend option at `args[*next]` and, for one with a file, the
/// `-Xclang <file>` after it. Every other frontend option is refused: it can
/// load a plugin, or name a file this module does not know about.
///
/// A precompiled header holds the paths of the headers in it, so the compiles
/// that use one must run where it was made. They do, because CMake gives a
/// target's header and its sources the same options.
fn precompiled_header_option(mapper: &Mapper<'_>, args: &[String], next: &mut usize) -> Result<Vec<String>, String> {
    let mut value = || {
        let value = args.get(*next).map(String::as_str);
        *next += 1;
        value
    };
    let option = value().unwrap_or_default();
    let frontend = |arg: String| ["-Xclang".to_string(), arg];
    match option {
        "-emit-pch" | "-fno-pch-timestamp" => Ok(frontend(option.into()).into()),
        "-include" | "-include-pch" => match (value(), value()) {
            (Some("-Xclang"), Some(file)) => {
                Ok([frontend(option.into()), frontend(mapper.input(file)?)].concat())
            }
            _ => Err(format!("-Xclang {option} has no file")),
        },
        _ => Err(format!("-Xclang {option}: this compiler frontend option is not delegated")),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    PathIn,
    /// A directory to look up `-l` names in.
    LibraryDir,
    PathOut,
    Text,
    /// Text that must not name a path (`-mllvm` options).
    TextNoSlash,
    Linker,
}

/// Compiler options with a value, separate or joined, longest name first
/// where one is a prefix of another.
const VALUE_OPTIONS: &[(&str, Value)] = &[
    ("-isystem", Value::PathIn),
    ("-iquote", Value::PathIn),
    ("-idirafter", Value::PathIn),
    ("-include", Value::PathIn),
    ("-imacros", Value::PathIn),
    ("-MF", Value::PathOut),
    ("-MT", Value::Text),
    ("-MQ", Value::Text),
    ("-mllvm", Value::TextNoSlash),
    ("-Xlinker", Value::Linker),
    ("-target", Value::Text),
    ("--target", Value::Text),
    ("-arch", Value::Text),
    // A framework is looked up by name, like `-l`. No Kandelo program has
    // one, but gettext's configure checks ask every project's compiler.
    ("-framework", Value::Text),
    ("--kandelo-thread-slots", Value::Text),
    ("--wasm-posix-thread-slots", Value::Text),
    ("--kandelo-fiction", Value::Text),
    ("-I", Value::PathIn),
    ("-L", Value::LibraryDir),
    ("-o", Value::PathOut),
    ("-D", Value::Text),
    ("-U", Value::Text),
    ("-x", Value::Text),
    ("-u", Value::Text),
    ("-z", Value::Text),
    ("-l", Value::Text),
];

/// wasm-ld options that name files, and those whose value is text even when
/// it looks like a path (`-rpath` is recorded, not opened).
const LINKER_PATH_OPTIONS: &[(&str, Value)] = &[
    ("-o", Value::PathOut),
    ("-L", Value::LibraryDir),
    ("--version-script", Value::PathIn),
    ("--allow-undefined-file", Value::PathIn),
    ("-Map", Value::PathOut),
    ("--Map", Value::PathOut),
    ("-rpath", Value::Text),
    ("-soname", Value::Text),
    ("--soname", Value::Text),
    ("-z", Value::Text),
    ("--export", Value::Text),
    ("-e", Value::Text),
    ("--entry", Value::Text),
    ("-u", Value::Text),
    ("--undefined", Value::Text),
    ("-framework", Value::Text),
    ("-l", Value::Text),
];

const SOURCE_EXTENSIONS: &[&str] = &[
    "c", "cc", "cp", "cxx", "cpp", "CPP", "c++", "C", "i", "ii", "m", "mm", "S", "s", "h", "hh", "hpp",
];

fn replace_extension(path: &str, extension: &str) -> String {
    let name_start = path.rfind('/').map_or(0, |i| i + 1);
    match path[name_start..].rfind('.') {
        Some(dot) if dot > 0 => format!("{}.{extension}", &path[..name_start + dot]),
        _ => format!("{path}.{extension}"),
    }
}

fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

struct LinkerState {
    pending: Option<Value>,
}

impl LinkerState {
    fn map(&mut self, mapper: &Mapper<'_>, item: &str) -> Result<String, String> {
        if let Some(kind) = self.pending.take() {
            return value(mapper, kind, item);
        }
        if item.starts_with('@') || item.starts_with("--plugin") || item.starts_with("--reproduce") {
            return Err(format!("linker option {item} is not delegated"));
        }
        for (name, kind) in LINKER_PATH_OPTIONS {
            if item == *name {
                self.pending = Some(*kind);
                return Ok(item.to_string());
            }
            if let Some(rest) = item.strip_prefix(name) {
                if let Some(v) = rest.strip_prefix('=') {
                    return Ok(format!("{name}={}", value(mapper, *kind, v)?));
                }
                if name.len() == 2 && !rest.is_empty() {
                    return Ok(format!("{name}{}", value(mapper, *kind, rest)?));
                }
            }
        }
        if item.starts_with('-') {
            if item.contains('/') {
                return Err(format!("linker option {item} may name a path"));
            }
            return Ok(item.to_string());
        }
        // A linker input.
        mapper.input(item)
    }
}

fn value(mapper: &Mapper<'_>, kind: Value, v: &str) -> Result<String, String> {
    match kind {
        Value::PathIn => mapper.path(v, Access::Read),
        Value::LibraryDir => mapper.library_dir(v),
        Value::PathOut => {
            if v == "-" {
                Ok(v.to_string())
            } else {
                mapper.path(v, Access::Write)
            }
        }
        Value::Text => Ok(v.to_string()),
        Value::TextNoSlash if v.contains('/') => Err(format!("option value {v} may name a path")),
        Value::TextNoSlash => Ok(v.to_string()),
        Value::Linker => unreachable!("linker values are mapped by LinkerState"),
    }
}

const PROFILE_USE_OPTION: &str = "-fprofile-instr-use=";

/// Translate a compiler command (`cc`, `c++` and their other names).
fn plan_compiler(mapper: &Mapper<'_>, args: &[String]) -> Result<Plan, String> {
    let args = mapper.expand(args)?;
    let mut out = Vec::with_capacity(args.len());
    let mut linker = LinkerState { pending: None };
    let mut reads_stdin = false;
    let (mut preprocess, mut deps_only, mut deps_file) = (false, false, false);
    let mut output: Option<String> = None;
    let mut dep_output: Option<String> = None;
    let mut inputs: Vec<String> = Vec::new();
    let mut forced_language = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        if reports_toolchain(arg) {
            return Err(format!("{arg} reports on the toolchain itself"));
        }
        // The profile to optimize with, a file the compiler only reads.
        if let Some(profile) = arg.strip_prefix(PROFILE_USE_OPTION) {
            out.push(format!("{PROFILE_USE_OPTION}{}", mapper.path(profile, Access::Read)?));
            continue;
        }
        if let Some(reason) = refused_option(arg) {
            return Err(format!("{arg}: {reason}"));
        }
        if arg == "-Xclang" {
            out.extend(precompiled_header_option(mapper, &args, &mut i)?);
            continue;
        }
        if let Some(mapped) = prefix_map(mapper, arg)? {
            out.push(mapped);
            continue;
        }
        if arg == "-" || !arg.starts_with('-') {
            if arg == "-" {
                reads_stdin = true;
                out.push(arg.to_string());
            } else {
                out.push(mapper.input(arg)?);
                inputs.push(arg.to_string());
            }
            continue;
        }
        match arg {
            "-E" => preprocess = true,
            "-M" | "-MM" => deps_only = true,
            "-MD" | "-MMD" => deps_file = true,
            _ => {}
        }
        if let Some(list) = arg.strip_prefix("-Wl,") {
            let mapped: Result<Vec<String>, String> =
                list.split(',').map(|item| linker.map(mapper, item)).collect();
            out.push(format!("-Wl,{}", mapped?.join(",")));
            continue;
        }
        let mut handled = false;
        for (name, kind) in VALUE_OPTIONS {
            let (v, joined) = if arg == *name {
                let Some(next) = args.get(i) else {
                    return Err(format!("{arg} has no value"));
                };
                i += 1;
                (next.as_str(), false)
            } else if let Some(rest) = arg.strip_prefix(name).filter(|rest| !rest.is_empty()) {
                // `--target=x`, `-Ifoo`; a longer option that only shares the
                // prefix (`-include-pch` was refused above) is not this one.
                (rest.strip_prefix('=').filter(|_| name.starts_with("--")).unwrap_or(rest), true)
            } else {
                continue;
            };
            let mapped = if *kind == Value::Linker {
                linker.map(mapper, v)?
            } else {
                value(mapper, *kind, v)?
            };
            match *name {
                "-o" => output = Some(mapped.clone()),
                "-MF" => dep_output = Some(mapped.clone()),
                "-x" => forced_language = v != "none",
                _ => {}
            }
            if joined {
                let separator = if name.starts_with("--") && arg[name.len()..].starts_with('=') { "=" } else { "" };
                out.push(format!("{name}{separator}{mapped}"));
            } else {
                out.push(name.to_string());
                out.push(mapped);
            }
            handled = true;
            break;
        }
        if handled {
            continue;
        }
        if arg.contains('/') {
            return Err(format!("{arg} may name a path this command cannot translate"));
        }
        if matches!(arg, "." | "..") {
            return Err(format!("{arg} names a directory"));
        }
        out.push(arg.to_string());
    }
    if linker.pending.is_some() {
        return Err("a linker option has no value".into());
    }

    let resolve = |path: &str| -> String {
        if path.starts_with('/') { path.to_string() } else { format!("{}/{path}", mapper.host_cwd()) }
    };
    let mut rewrite_dependencies = Vec::new();
    let mut rewrite_line_markers = Vec::new();
    let to_stdout = |o: &Option<String>| o.as_deref().is_none_or(|o| o == "-");
    let stdout = if deps_only {
        // -M/-MM write the rule to -MF, else to -o, else to standard output.
        match dep_output.as_ref().or(output.as_ref()) {
            Some(file) if file != "-" => {
                rewrite_dependencies.push(resolve(file));
                StdoutMode::Raw
            }
            _ => StdoutMode::DependencyRules,
        }
    } else if preprocess && to_stdout(&output) {
        StdoutMode::LineMarkers
    } else {
        if preprocess {
            rewrite_line_markers.push(resolve(output.as_deref().unwrap()));
        }
        StdoutMode::Raw
    };
    if deps_file {
        match (&dep_output, &output) {
            (Some(file), _) => rewrite_dependencies.push(resolve(file)),
            (None, Some(o)) if o != "-" => rewrite_dependencies.push(resolve(&replace_extension(o, "d"))),
            _ => {
                for input in &inputs {
                    let ext = input.rsplit_once('.').map_or("", |(_, e)| e);
                    if forced_language || SOURCE_EXTENSIONS.contains(&ext) {
                        rewrite_dependencies.push(resolve(&format!("{}.d", stem(input))));
                    }
                }
            }
        }
    }
    Ok(Plan {
        args: out,
        host_cwd: mapper.host_cwd().to_string(),
        reads_stdin,
        stdout,
        rewrite_dependencies,
        rewrite_line_markers,
        local_dirs: Vec::new(),
        library_path: None,
    })
}

/// Translate an `ar` command: an operation, then the archive, then members.
fn plan_ar(mapper: &Mapper<'_>, args: &[String]) -> Result<Plan, String> {
    let args = mapper.expand(args)?;
    let mut out = Vec::with_capacity(args.len());
    let mut operation: Option<String> = None;
    let mut relpos = false;
    let mut count = false;
    for arg in &args {
        if operation.is_none() {
            if let Some(option) = arg.strip_prefix("--") {
                if reports_toolchain(arg) || option.starts_with("plugin") || option.starts_with("output")
                    || option == "thin" || arg.contains('/')
                {
                    return Err(format!("ar option {arg} is not delegated"));
                }
                out.push(arg.clone());
                continue;
            }
            let op = arg.strip_prefix('-').unwrap_or(arg);
            if op.starts_with('M') || op.starts_with('h') || op == "V" {
                return Err(format!("ar {arg} is not delegated"));
            }
            if op.starts_with('X') && !arg.contains('/') {
                out.push(arg.clone());
                continue;
            }
            // One operation; `s` is also the symbol-table modifier.
            let ops = op.chars().filter(|c| "dmpqrtx".contains(*c)).count();
            let single = ops == 1 || (ops == 0 && op.contains('s'));
            if !single || !op.chars().all(|c| "dmpqrstxabicDlLNoOSuUvc".contains(c)) {
                return Err(format!("ar operation {arg} is not delegated (thin archives and full paths stay in the guest)"));
            }
            relpos = op.contains(['a', 'b', 'i']);
            count = op.contains('N');
            operation = Some(op.to_string());
            out.push(arg.clone());
            continue;
        }
        if relpos {
            // The member name to insert before or after: a name, not a path.
            relpos = false;
            out.push(arg.clone());
            continue;
        }
        if count {
            count = false;
            out.push(arg.clone());
            continue;
        }
        if arg.starts_with('-') {
            return Err(format!("ar argument {arg} after the operation is not delegated"));
        }
        out.push(mapper.path(arg, Access::Write)?);
    }
    let Some(operation) = operation else {
        return Err("ar has no operation".into());
    };
    if relpos || count {
        return Err("ar operation is missing its member or count".into());
    }
    let _ = operation;
    Ok(Plan {
        args: out,
        host_cwd: mapper.host_cwd().to_string(),
        reads_stdin: false,
        stdout: StdoutMode::Raw,
        rewrite_dependencies: Vec::new(),
        rewrite_line_markers: Vec::new(),
        local_dirs: Vec::new(),
        library_path: None,
    })
}

/// Translate `ranlib` and `nm`: options, then files.
fn plan_files(mapper: &Mapper<'_>, args: &[String], access: Access, stdout: StdoutMode, with_value: &[&str]) -> Result<Plan, String> {
    let args = mapper.expand(args)?;
    let mut out = Vec::with_capacity(args.len());
    let mut pending = false;
    for arg in &args {
        if pending {
            pending = false;
            if arg.contains('/') {
                return Err(format!("option value {arg} may name a path"));
            }
            out.push(arg.clone());
            continue;
        }
        if arg.starts_with('-') && arg != "-" {
            if reports_toolchain(arg) || arg == "-h" || arg.contains('/') || arg.starts_with("--plugin") {
                return Err(format!("{arg} is not delegated"));
            }
            pending = with_value.contains(&arg.as_str());
            out.push(arg.clone());
            continue;
        }
        if arg == "-" {
            return Err("reading standard input is not delegated".into());
        }
        out.push(mapper.path(arg, access)?);
    }
    if pending {
        return Err("an option has no value".into());
    }
    Ok(Plan {
        args: out,
        host_cwd: mapper.host_cwd().to_string(),
        reads_stdin: false,
        stdout,
        rewrite_dependencies: Vec::new(),
        rewrite_line_markers: Vec::new(),
        local_dirs: Vec::new(),
        library_path: None,
    })
}

/// Translate a guest command, or say why it must run in the guest.
pub fn plan(tool: Tool, args: &[String], guest_cwd: &str, map: &PathMap) -> Result<Plan, String> {
    let mapper = Mapper::new(map, guest_cwd)?;
    match tool {
        Tool::Cc | Tool::Cxx => plan_compiler(&mapper, args),
        Tool::Ar => plan_ar(&mapper, args),
        Tool::Ranlib => plan_files(&mapper, args, Access::Write, StdoutMode::Raw, &[]),
        Tool::Nm => plan_files(
            &mapper,
            args,
            Access::Read,
            StdoutMode::Paths,
            &["-t", "--radix", "-f", "--format", "--target", "-X"],
        ),
        // It has more to check than its arguments.
        Tool::Rustc | Tool::Go => Err("planned by delegate::rustc and delegate::go".into()),
    }
}

/// The guest's local directories a delegated compile or link searches, as
/// the guest's driver searches them without being asked
/// (`toolchain::LocalDirs`), with the host path of each.
///
/// A directory on a host-backed mount is searched at its host path. One
/// that is not cannot be searched natively, which is the same search only
/// when the guest's copy holds nothing: `holding_files` lists the ones the
/// guest reports holding files, and any of those off the mounts refuses
/// the run, as a path the command names would.
pub fn local_dirs(map: &PathMap, guest_cwd: &str, holding_files: &[String]) -> Result<Vec<(String, String)>, String> {
    let mapper = Mapper::new(map, guest_cwd)?;
    let mut dirs = Vec::new();
    for guest in [crate::toolchain::GUEST_LOCAL_INCLUDE_DIR, crate::toolchain::GUEST_LOCAL_LIB_DIR] {
        match mapper.path(guest, Access::Read) {
            Ok(host) => dirs.push((host, guest.to_string())),
            Err(reason) if holding_files.iter().any(|dir| dir == guest) => {
                return Err(format!("the guest's {guest} holds files the compiler searches, but {reason}"));
            }
            Err(_) => {}
        }
    }
    Ok(dirs)
}

/// The guest's `LIBRARY_PATH` for the tool, each directory at its host path,
/// when the guest sets one. A directory off the mounts refuses the run, as
/// `-L` with it would.
pub fn library_path(map: &PathMap, guest_cwd: &str, env: &[(String, String)]) -> Result<Option<String>, String> {
    let Some((name, value)) = env.iter().find(|(key, _)| key == LIBRARY_PATH_ENV) else {
        return Ok(None);
    };
    let mapper = Mapper::new(map, guest_cwd)?;
    let mut dirs = Vec::new();
    for dir in library_path_dirs(value) {
        let host = mapper.library_dir(&dir).map_err(|reason| format!("{name}: {reason}"))?;
        if host.contains(':') {
            return Err(format!("{name}: the host path of {dir} contains a colon"));
        }
        dirs.push(host);
    }
    Ok((!dirs.is_empty()).then(|| dirs.join(":")))
}

/// Environment variables the guest tool would read that change what it
/// does in ways a native run cannot reproduce: toolchain locations and
/// search paths (guest paths), and clang's debugging hooks.
pub fn environment_refusal(env: &[(String, String)]) -> Option<String> {
    const REFUSED: &[&str] = &[
        "WASM_POSIX_LLVM_DIR", "WASM_POSIX_SYSROOT", "WASM_POSIX_GLUE_DIR", "WASM_POSIX_CALLTYPES_PLUGIN",
        "WASM_POSIX_SOURCE_ONLY_CACHE_ROOT", "WASM_POSIX_DEP_WORK_DIR", "WASM_POSIX_SDK_ROOT",
        "CPATH", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH", "OBJC_INCLUDE_PATH", "OBJCPLUS_INCLUDE_PATH",
        "COMPILER_PATH", "GCC_EXEC_PREFIX",
    ];
    env.iter().find_map(|(key, _)| {
        let refused = REFUSED.contains(&key.as_str())
            || key.starts_with("CCC_")
            || key.starts_with("CC_PRINT_")
            || key.starts_with("CC_LOG_");
        refused.then(|| format!("the guest environment sets {key}"))
    })
}

/// The guest environment variables the native tool receives: those that
/// change a tool's output without naming a path the tool opens. A run path is
/// recorded in the output as the guest's directories.
pub fn passthrough_environment(env: &[(String, String)]) -> Vec<(String, String)> {
    env.iter()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "SOURCE_DATE_EPOCH" | "TZ" | "LANG" | "TERM" | "KANDELO_FICTIONS" | "WASM_POSIX_DEP_NAME"
            ) || key == crate::driver::DEFER_FORK_INSTRUMENTATION_ENV
                || key == crate::driver::RUN_PATH_ENV
                || key.starts_with("LC_")
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Fixture {
        dir: PathBuf,
        map: PathMap,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("kandelo-cc-delegate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["ws/src", "ws/obj", "deps/include", "sdk/sysroot/include"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join("ws/src/a.c"), "int a;\n").unwrap();
        std::fs::write(dir.join("ws/link.rsp"), "-c src/a.c\n-o obj/a.o\n").unwrap();
        std::os::unix::fs::symlink("/etc", dir.join("ws/escape")).unwrap();
        std::os::unix::fs::symlink("src", dir.join("ws/inner")).unwrap();
        let root = |guest: &str, sub: &str, writable| Root {
            guest: guest.into(),
            host: dir.join(sub).to_string_lossy().into_owned(),
            writable,
        };
        let map = PathMap::new(vec![
            root("/build", "ws", true),
            root("/deps", "deps", false),
            root("/usr/lib/kandelo/wasm32posix/sysroot", "sdk/sysroot", false),
        ])
        .unwrap();
        Fixture { dir, map }
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    fn host(f: &Fixture, sub: &str) -> String {
        format!("{}/{sub}", std::fs::canonicalize(&f.dir).unwrap().display())
    }

    #[test]
    fn a_link_may_search_the_system_libraries_but_not_other_paths_there() {
        let mut f = fixture("system-libraries");
        let link = |f: &Fixture, arg: &str| {
            plan(Tool::Cc, &strings(&["src/a.c", arg, "-o", "a.wasm"]), "/build", &f.map).map(|p| p.args[1].clone())
        };
        assert!(link(&f, "-L/usr/lib").is_err());
        f.map = std::mem::replace(&mut f.map, PathMap::new(vec![]).unwrap()).with_system_libraries("/usr/lib", "/host/lib");
        for arg in ["-L/usr/lib", "-L/usr/lib/", "-L/usr/lib/../lib"] {
            assert_eq!(link(&f, arg).unwrap(), "-L/host/lib");
        }
        assert_eq!(link(&f, "-Wl,-L,/usr/lib").unwrap(), "-Wl,-L,/host/lib");
        for arg in ["-L/usr/lib/llvm/lib", "-L/usr", "-I/usr/lib", "/usr/lib/other.a"] {
            assert!(link(&f, arg).is_err(), "{arg}");
        }
        assert_eq!(link(&f, "-Lusr/lib").unwrap(), "-Lusr/lib");
    }

    #[test]
    fn maps_absolute_paths_and_keeps_relative_spellings() {
        let f = fixture("map");
        let plan = plan(
            Tool::Cc,
            &strings(&["-O2", "-c", "src/a.c", "-I/deps/include", "-isystem", "/deps/include", "-o", "/build/obj/a.o", "-DX=\"/etc\"", "-MD"]),
            "/build",
            &f.map,
        )
        .unwrap();
        assert_eq!(plan.args, [
            "-O2".to_string(), "-c".into(), "src/a.c".into(),
            format!("-I{}", host(&f, "deps/include")), "-isystem".into(), host(&f, "deps/include"),
            "-o".into(), host(&f, "ws/obj/a.o"), "-DX=\"/etc\"".into(), "-MD".into(),
        ]);
        assert_eq!(plan.host_cwd, host(&f, "ws"));
        assert_eq!(plan.rewrite_dependencies, [host(&f, "ws/obj/a.d")]);
        assert!(!plan.reads_stdin);
        assert_eq!(plan.stdout, StdoutMode::Raw);
    }

    #[test]
    fn translates_the_old_prefix_of_a_prefix_map() {
        let f = fixture("prefix-map");
        let plan = plan(
            Tool::Cc,
            &strings(&[
                "-g", "-c", "src/a.c", "-ffile-prefix-map=/build=.", "-fdebug-prefix-map=/build/src=/x=y",
                "-fmacro-prefix-map=/deps/include=",
            ]),
            "/build",
            &f.map,
        )
        .unwrap();
        assert_eq!(plan.args, [
            "-g".to_string(), "-c".into(), "src/a.c".into(),
            format!("-ffile-prefix-map={}=.", host(&f, "ws")),
            format!("-fdebug-prefix-map={}=/x=y", host(&f, "ws/src")),
            format!("-fmacro-prefix-map={}=", host(&f, "deps/include")),
        ]);
    }

    #[test]
    fn delegates_precompiled_headers_as_cmake_asks_for_them() {
        let f = fixture("pch");
        for file in ["pch.hxx", "pch.hxx.pch"] {
            std::fs::write(f.dir.join("ws/obj").join(file), "").unwrap();
        }
        let header = host(&f, "ws/obj/pch.hxx");
        let made = plan(
            Tool::Cxx,
            &strings(&[
                "-Winvalid-pch", "-Xclang", "-emit-pch", "-Xclang", "-include", "-Xclang", "/build/obj/pch.hxx",
                "-o", "obj/pch.hxx.pch", "-c", "src/a.c",
            ]),
            "/build",
            &f.map,
        )
        .unwrap();
        assert_eq!(made.args, [
            "-Winvalid-pch", "-Xclang", "-emit-pch", "-Xclang", "-include", "-Xclang", &header, "-o",
            "obj/pch.hxx.pch", "-c", "src/a.c",
        ]);
        let used = plan(
            Tool::Cxx,
            &strings(&[
                "-Xclang", "-fno-pch-timestamp", "-Xclang", "-include-pch", "-Xclang", "/build/obj/pch.hxx.pch",
                "-Xclang", "-include", "-Xclang", "/build/obj/pch.hxx", "-c", "src/a.c",
            ]),
            "/build",
            &f.map,
        )
        .unwrap();
        assert_eq!(used.args, [
            "-Xclang", "-fno-pch-timestamp", "-Xclang", "-include-pch", "-Xclang", &format!("{header}.pch"),
            "-Xclang", "-include", "-Xclang", &header, "-c", "src/a.c",
        ]);
    }

    #[test]
    fn delegates_builds_that_record_or_use_a_profile() {
        let f = fixture("profile");
        std::fs::write(f.dir.join("ws/code.profdata"), "").unwrap();
        let args = |args: &[&str]| plan(Tool::Cc, &strings(args), "/build", &f.map).unwrap().args;
        assert_eq!(args(&["-fprofile-instr-generate", "src/a.c"]), ["-fprofile-instr-generate", "src/a.c"]);
        assert_eq!(args(&["-fprofile-instr-use=code.profdata", "-c", "src/a.c"])[0], "-fprofile-instr-use=code.profdata");
        assert_eq!(
            args(&["-fprofile-instr-use=/build/code.profdata", "-c", "src/a.c"])[0],
            format!("-fprofile-instr-use={}", host(&f, "ws/code.profdata"))
        );
    }

    #[test]
    fn delegates_a_link_that_asks_for_the_sdk_linker() {
        let f = fixture("fuse-ld");
        let plan = plan(Tool::Cc, &strings(&["-fuse-ld=lld", "-shared", "src/a.c"]), "/build", &f.map).unwrap();
        assert_eq!(plan.args, ["-fuse-ld=lld", "-shared", "src/a.c"]);
    }

    #[test]
    fn refuses_what_it_cannot_translate() {
        let f = fixture("refuse");
        for (args, cwd) in [
            (vec!["-c", "/etc/passwd"], "/build"),
            (vec!["-c", "escape/hosts"], "/build"),
            (vec!["-c", "../deps/include/x.h"], "/build"),
            (vec!["-c", "src/a.c", "-o", "/deps/a.o"], "/build"),
            (vec!["-fplugin=x.so", "-c", "src/a.c"], "/build"),
            (vec!["-Xclang", "-load", "-Xclang", "/build/src/a.c", "-c", "src/a.c"], "/build"),
            (vec!["-c", "src/a.c", "-Xclang"], "/build"),
            (vec!["-c", "src/a.c", "-Xclang", "-include-pch"], "/build"),
            (vec!["-c", "src/a.c", "-Xclang", "-include-pch", "/build/src/a.c"], "/build"),
            (vec!["-c", "src/a.c", "-Xclang", "-include-pch", "-Xclang", "/etc/hosts"], "/build"),
            (vec!["-c", "src/a.c", "-Xclang", "-include-pch", "-Xclang", "/build/missing.pch"], "/build"),
            (vec!["-B", "bin", "-c", "src/a.c"], "/build"),
            (vec!["-fprofile-instr-generate=/tmp/%p.profraw", "-c", "src/a.c"], "/build"),
            (vec!["-fprofile-instr-use=/tmp/a.profdata", "-c", "src/a.c"], "/build"),
            (vec!["-fprofile-instr-use", "-c", "src/a.c"], "/build"),
            (vec!["-fuse-ld=/build/ld", "src/a.c"], "/build"),
            (vec!["-fuse-ld=gold", "src/a.c"], "/build"),
            (vec!["--version"], "/build"),
            (vec!["-print-search-dirs"], "/build"),
            (vec!["-c", "src/a.c", "-ffile-prefix-map=src=/src"], "/build"),
            (vec!["-c", "src/a.c", "-fdebug-prefix-map=/etc=/src"], "/build"),
            (vec!["-c", "src/a.c", "-fmacro-prefix-map=/build"], "/build"),
            (vec!["-c", "src/a.c", "-fcoverage-prefix-map=/build=/src"], "/build"),
            (vec!["-mllvm", "-x=/etc", "-c", "src/a.c"], "/build"),
            (vec!["-Wl,--version-script=/etc/v", "src/a.c"], "/build"),
            (vec!["-c", "a.c"], "/deps/include"),
            (vec!["-c", "a.c"], "/tmp"),
            (vec!["@missing.rsp"], "/build"),
            (vec!["--sysroot", "/deps", "-c", "src/a.c"], "/build"),
            (vec!["-c", "src/a.c", "--serialize-diagnostics", "a.dia"], "/build"),
            (vec!["-c", "src/a.c", "-dependency-file", "a.d"], "/build"),
            (vec!["-c", "src/a.c", "--output", "a.o"], "/build"),
            (vec!["-c", "src/a.c", "--write-dependencies"], "/build"),
            // An option this module does not know, whose value is an output
            // that does not exist yet: not an input.
            (vec!["-c", "src/a.c", "-funknown-output", "new.o"], "/build"),
        ] {
            assert!(plan(Tool::Cc, &strings(&args), cwd, &f.map).is_err(), "{args:?} in {cwd}");
        }
    }

    #[test]
    fn follows_symlinks_that_stay_inside_the_mount() {
        let f = fixture("inner");
        let plan = plan(Tool::Cc, &strings(&["-c", "inner/a.c"]), "/build", &f.map).unwrap();
        assert_eq!(plan.args, ["-c", "inner/a.c"]);
    }

    #[test]
    fn maps_include_directories_that_step_out_of_a_missing_directory() {
        // ncurses' configure passes a literal `-I${srcdir}/../include`.
        let f = fixture("missing-parent");
        let mapped = plan(
            Tool::Cc,
            &strings(&["-c", "src/a.c", "-I${srcdir}/../src", "-I/build/${srcdir}/..", "-Imissing/.."]),
            "/build",
            &f.map,
        )
        .unwrap();
        assert_eq!(mapped.args, [
            "-c".to_string(), "src/a.c".into(), "-I${srcdir}/../src".into(),
            format!("-I{}", host(&f, "ws/${srcdir}/..")), "-Imissing/..".into(),
        ]);

        // Without the `..` the path would leave the mount through a symbolic
        // link, or land outside the working directory's mount.
        for args in [["-c", "src/a.c", "-Iescape/missing/.."], ["-c", "src/a.c", "-Imissing/../../deps/include"]] {
            assert!(plan(Tool::Cc, &strings(&args), "/build", &f.map).is_err(), "{args:?}");
        }
    }

    #[test]
    fn expands_response_files_from_the_host_copy() {
        let f = fixture("rsp");
        let plan = plan(Tool::Cc, &strings(&["@link.rsp"]), "/build", &f.map).unwrap();
        assert_eq!(plan.args, ["-c", "src/a.c", "-o", "obj/a.o"]);
    }

    #[test]
    fn stdin_and_preprocessed_output() {
        let f = fixture("stdout");
        let p = plan(Tool::Cc, &strings(&["-E", "-x", "c", "-"]), "/build", &f.map).unwrap();
        assert!(p.reads_stdin);
        assert_eq!(p.stdout, StdoutMode::LineMarkers);
        let p = plan(Tool::Cc, &strings(&["-M", "src/a.c"]), "/build", &f.map).unwrap();
        assert_eq!(p.stdout, StdoutMode::DependencyRules);
        let p = plan(Tool::Cc, &strings(&["-E", "src/a.c", "-o", "a.i"]), "/build", &f.map).unwrap();
        assert_eq!(p.rewrite_line_markers, [host(&f, "ws/a.i")]);
        let p = plan(Tool::Cc, &strings(&["-c", "-MMD", "src/a.c"]), "/build", &f.map).unwrap();
        assert_eq!(p.rewrite_dependencies, [host(&f, "ws/a.d")]);
    }

    #[test]
    fn linker_lists_map_paths_and_keep_recorded_text() {
        let f = fixture("linker");
        let p = plan(
            Tool::Cc,
            &strings(&["src/a.c", "-Wl,-rpath,/usr/lib,--gc-sections", "-Xlinker", "-L/deps/include", "-L/deps/include", "-lm", "-o", "a.wasm"]),
            "/build",
            &f.map,
        )
        .unwrap();
        assert_eq!(p.args[1], "-Wl,-rpath,/usr/lib,--gc-sections");
        assert_eq!(p.args[3], format!("-L{}", host(&f, "deps/include")));
        assert_eq!(p.args[4], format!("-L{}", host(&f, "deps/include")));
        // gettext's configure checks for macOS frameworks on every system.
        for framework in [vec!["-Wl,-framework", "-Wl,CoreFoundation"], vec!["-framework", "CoreFoundation"]] {
            let args = [vec!["-o", "a.wasm", "src/a.c"], framework.clone()].concat();
            let p = plan(Tool::Cc, &strings(&args), "/build", &f.map).unwrap();
            assert_eq!(p.args[p.args.len() - 2..], strings(&framework));
        }
    }

    #[test]
    fn archive_commands() {
        let f = fixture("ar");
        let p = plan(Tool::Ar, &strings(&["rcs", "/build/obj/lib.a", "src/a.c"]), "/build", &f.map).unwrap();
        assert_eq!(p.args, ["rcs".to_string(), host(&f, "ws/obj/lib.a"), "src/a.c".into()]);
        for args in [vec!["rcT", "lib.a", "a.o"], vec!["-M"], vec!["rcsP", "lib.a"], vec!["rcs", "/deps/x.a"]] {
            assert!(plan(Tool::Ar, &strings(&args), "/build", &f.map).is_err(), "{args:?}");
        }
        let p = plan(Tool::Nm, &strings(&["-g", "-t", "x", "/build/src/a.c"]), "/build", &f.map).unwrap();
        assert_eq!(p.stdout, StdoutMode::Paths);
        assert_eq!(p.args[3], host(&f, "ws/src/a.c"));
    }

    #[test]
    fn environment_policy() {
        let env = |k: &str, v: &str| vec![(k.to_string(), v.to_string())];
        assert!(environment_refusal(&env("CPATH", "/x")).is_some());
        assert!(environment_refusal(&env("CCC_OVERRIDE_OPTIONS", "+-v")).is_some());
        assert!(environment_refusal(&env("WASM_POSIX_SYSROOT", "/x")).is_some());
        assert!(environment_refusal(&env("PATH", "/usr/bin")).is_none());
        assert!(environment_refusal(&env("TMPDIR", "/build/.tmp")).is_none());
        let passed = passthrough_environment(&[
            ("SOURCE_DATE_EPOCH".into(), "1".into()),
            ("PATH".into(), "/usr/bin".into()),
            ("LC_ALL".into(), "C".into()),
            (crate::driver::DEFER_FORK_INSTRUMENTATION_ENV.into(), "1".into()),
            (crate::driver::RUN_PATH_ENV.into(), "/usr/local/opt/libpq/lib".into()),
        ]);
        assert_eq!(passed.len(), 4);
    }

    #[test]
    fn library_path_names_host_directories() {
        let f = fixture("library-path");
        let search = |value: &str| library_path(&f.map, "/build", &[(LIBRARY_PATH_ENV.to_string(), value.to_string())]);
        assert_eq!(library_path(&f.map, "/build", &[]).unwrap(), None);
        assert_eq!(search("").unwrap(), None);
        assert_eq!(search("/build/src:src:").unwrap(), Some(format!("{}:src:.", host(&f, "ws/src"))));
        let refusal = search("/build/src:/opt/lib").unwrap_err();
        assert!(refusal.contains("LIBRARY_PATH: /opt/lib is not on a host-backed mount"), "{refusal}");
    }

    #[test]
    fn the_guests_local_directories_are_searched_where_the_host_reaches_them() {
        let f = fixture("local-dirs");
        let local = || vec!["/usr/local/include".to_string(), "/usr/local/lib".to_string()];
        // Off the mounts: nothing to search natively, which is the guest's
        // search only while its directories hold nothing.
        assert_eq!(local_dirs(&f.map, "/build", &[]).unwrap(), []);
        for holding in local() {
            let refusal = local_dirs(&f.map, "/build", std::slice::from_ref(&holding)).unwrap_err();
            assert!(refusal.contains(&holding) && refusal.contains("not on a host-backed mount"), "{refusal}");
        }
        // A host-backed /usr/local (seedFromImage) is searched at its host
        // path, whatever the guest reports.
        std::fs::create_dir_all(f.dir.join("prefix/include")).unwrap();
        let mut roots = f.map.roots().to_vec();
        roots.push(Root { guest: "/usr/local".into(), host: f.dir.join("prefix").to_string_lossy().into_owned(), writable: true });
        let map = PathMap::new(roots).unwrap();
        let both = vec![
            (host(&f, "prefix/include"), "/usr/local/include".to_string()),
            (host(&f, "prefix/lib"), "/usr/local/lib".to_string()),
        ];
        assert_eq!(local_dirs(&map, "/build", &[]).unwrap(), both);
        assert_eq!(local_dirs(&map, "/build", &local()).unwrap(), both);
        // A symbolic link out of the mount does not reach the guest's
        // directory either.
        std::os::unix::fs::symlink("/etc", f.dir.join("prefix/lib")).unwrap();
        assert_eq!(local_dirs(&map, "/build", &[]).unwrap(), both[..1]);
        let refusal = local_dirs(&map, "/build", &local()).unwrap_err();
        assert!(refusal.contains("/usr/local/lib") && refusal.contains("resolves outside"), "{refusal}");
    }
}
