//! The SDK's compile and link flags, and its reading of a caller's arguments.

use crate::Result;
use crate::arch::{Language, WasmArch, target_triple, tool_prefix};
use std::collections::HashSet;

pub fn compile_flags(arch: WasmArch) -> Vec<String> {
    let mut flags = vec![format!("--target={}", target_triple(arch))];
    flags.extend(
        [
            // LLVM's generic wasm target has no operating-system identity, but
            // Kandelo is a Unix/POSIX userspace. Publish that source-environment
            // contract through the reserved macros that Unix compilers
            // conventionally predefine. This keeps upstream feature selection
            // (including SDL's Unix platform headers) truthful without claiming
            // Linux or another host OS.
            "-D__unix__=1",
            "-D__unix=1",
            "-matomics",
            "-mbulk-memory",
            "-mexception-handling",
            "-mllvm",
            "-wasm-enable-sjlj",
            // Modern wasm-EH lowering. LLVM 21's default for
            // `-wasm-use-legacy-eh` is `true`, so `try_table`/`catch_ref`
            // needs `=false` explicitly.
            "-mllvm",
            "-wasm-use-legacy-eh=false",
            "-fno-trapping-math",
            // The SDK's compiler plugin warns about function-pointer casts
            // after which a call traps (docs/sdk-guide.md, "Function-pointer
            // casts"), in this group; an upstream -Werror build still builds.
            "-Wno-error=cast-function-type-mismatch",
        ]
        .map(String::from),
    );
    flags
}

/// The linker options for link-time optimization (`-flto`, `-flto=thin`).
///
/// Such a compile writes LLVM bitcode, and wasm-ld generates the code. It does
/// so for bitcode in any link, with or without `-flto` there, so every link
/// gets these; one of ordinary objects generates no code and is unchanged.
///
/// Bitcode doesn't record the code generator options of `compile_flags` and
/// `cxx_compile_flags`, and clang does not pass them to wasm-ld. Without them
/// `setjmp` was an undefined symbol and a C++ throw ended the program.
/// `-wasm-enable-eh` is what clang's `-fwasm-exceptions` gives a C++ compile;
/// C has no handlers for it to keep.
///
/// Clang passes the link's `-O` level and `-flto-jobs=` to the linkers of
/// other systems, but not to wasm-ld.
pub fn lto_link_flags(parsed: &ParsedArgs, plugin: Option<&CallTypesPlugin>) -> Vec<String> {
    let mut flags: Vec<String> = ["-wasm-enable-sjlj", "-wasm-enable-eh", "-wasm-use-legacy-eh=false"]
        .into_iter()
        .map(|option| format!("-Wl,-mllvm,{option}"))
        .collect();
    // Kandelo's own wasm-ld has the plugin compiled in.
    if let Some(CallTypesPlugin::Library(path)) = plugin {
        flags.extend(["-Xlinker".into(), format!("--kandelo-lto-facts={path}")]);
    }
    let level = parsed.other_args.iter().rev().find_map(|arg| arg.strip_prefix("-O"));
    let caller_chose = parsed.other_args.iter().any(|arg| arg.contains("--lto-O"));
    if let (Some(level), false) = (level, caller_chose) {
        // As clang's addLTOOptions (Driver/ToolChains/CommonArgs.cpp).
        let level = match level {
            "0" => "0",
            "" | "1" | "g" => "1",
            "2" | "s" | "z" => "2",
            _ => "3",
        };
        flags.push(format!("-Wl,--lto-O{level}"));
    }
    if let Some(jobs) = &parsed.lto_jobs {
        flags.push(format!("-Wl,--thinlto-jobs={jobs}"));
    }
    flags
}

/// The flags a compile of C++ adds to `compile_flags`.
///
/// C++ exceptions are on by default, as with every Unix C++ compiler, and
/// Kandelo implements them with Wasm exception handling. Clang already
/// enables C++ exceptions for C++ and selects the Wasm exception model
/// (through the SjLj flag in `compile_flags`), but only -fwasm-exceptions
/// makes the backend keep catch handlers and unwinding cleanups: without it
/// every landing pad is deleted and a throw ends the program. The SDK owns
/// this target fact, so CMake, Meson, autotools and plain makefiles need no
/// flag of their own. `-fno-exceptions` still turns exceptions off, and a
/// translation unit without exceptions compiles to the same code either way.
/// Give every compiled function the `noredzone` attribute. The linear-memory
/// stack check runs on `__stack_pointer` assignments, so a leaf must move the
/// pointer before it writes its frame; with LLVM's 128-byte wasm red zone it
/// would store below the pointer without assigning it. `-mno-red-zone` is
/// x86-only in clang and is ignored for wasm, so this uses the cc1 flag. It
/// is passed only to invocations that run a compile job: on an assemble or
/// link alone clang would warn that it went unused.
pub fn no_red_zone_flags() -> [String; 2] {
    ["-Xclang".to_string(), "-disable-red-zone".to_string()]
}

pub fn cxx_compile_flags() -> Vec<String> {
    vec!["-fwasm-exceptions".to_string()]
}

/// Flags whose value is the next argument and never an input file, beyond
/// `FLAGS_WITH_VALUE` (which `parse_args` keeps as caller arguments).
const OPAQUE_FLAGS_WITH_VALUE: &[&str] = &[
    "-o",
    "-Xclang",
    "-mllvm",
    "-Xlinker",
    "-Xassembler",
    "-Xpreprocessor",
    "-z",
    "-u",
    "-T",
    "-e",
    "-l",
];

/// Inputs clang compiles as C++ by their suffix (clang's `types.def`).
const CXX_INPUT_EXTS: &[&str] = &[
    ".cc", ".cp", ".cxx", ".cpp", ".CPP", ".c++", ".C", ".CC", ".CXX", ".ii", ".mm", ".M", ".mii",
    ".cppm", ".ccm", ".cxxm", ".c++m", ".hh", ".hpp", ".hxx", ".h++", ".H", ".ixx",
];

/// C-family inputs the C++ driver also compiles as C++, as clang++ does.
const C_INPUT_EXTS: &[&str] = &[".c", ".i", ".h", ".m"];

/// Does this invocation compile any input as C++?
///
/// Decided per input, as clang decides it: by the `-x` language in force
/// for that input, otherwise by its suffix, with the C++ driver taking C
/// sources as C++ too. A compile of C alone does not get the C++ flags, so
/// C compiles exactly as before. An invocation whose inputs are hidden in a
/// response file is C++ when the C++ driver runs it.
pub fn compiles_cxx(language: Language, args: &[String]) -> bool {
    let cxx_driver = language == Language::Cxx;
    let mut forced: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-x" {
            forced = args.get(i + 1).map(String::as_str);
            i += 2;
            continue;
        }
        if FLAGS_WITH_VALUE.contains(&arg) || OPAQUE_FLAGS_WITH_VALUE.contains(&arg) {
            i += 2;
            continue;
        }
        let input = if let Some(language) = arg.strip_prefix("-x") {
            forced = Some(language);
            None
        } else if arg == "-" || !arg.starts_with('-') {
            Some(arg)
        } else {
            None
        };
        if let Some(input) = input {
            let is_cxx = match forced {
                Some(language) if language != "none" => language.contains("c++"),
                _ if input.starts_with('@') => cxx_driver,
                _ => {
                    let ext = extension(input);
                    CXX_INPUT_EXTS.contains(&ext) || (cxx_driver && C_INPUT_EXTS.contains(&ext))
                }
            };
            if is_cxx {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// How a compile loads the KandeloCallTypes compiler plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallTypesPlugin {
    /// A shared library the compiler loads (the build machine's clang).
    Library(String),
    /// Compiled into the compiler itself (Kandelo's own clang, which cannot
    /// load native shared libraries). The plugin's Clang half registers its
    /// LLVM passes when it is activated, so activating it is the whole load.
    BuiltIn,
}

/// Load the KandeloCallTypes plugin into a compile, so each object carries a
/// `kandelo.calltypes` section.
///
/// WHY these cc1 flags: the plugin reads indirect-call type ids from clang's
/// CFI type tests (cfi-icall, trap mode so no runtime is referenced) and
/// vtable type metadata (-flto-unit, -fwhole-program-vtables). They go
/// through -Xclang because the driver would demand -flto for them; the
/// plugin's first pass deletes every test it recorded, so the optimizer and
/// code generator see none of them. The plugin changes code only for the
/// `unprototyped-call` and `envp-main` workarounds (docs/sdk-workarounds.md).
/// The same library is a Clang AST plugin (kandelo-fncasts) and an LLVM pass
/// plugin.
pub fn calltypes_plugin_flags(plugin: &CallTypesPlugin) -> Vec<String> {
    let mut flags: Vec<String> = [
        "-Xclang",
        "-fsanitize=cfi-icall",
        "-Xclang",
        "-fsanitize-trap=cfi-icall",
        "-Xclang",
        "-flto-unit",
        "-Xclang",
        "-fwhole-program-vtables",
    ]
    .map(String::from)
    .to_vec();
    match plugin {
        CallTypesPlugin::Library(path) => {
            flags.extend(["-Xclang", "-load", "-Xclang"].map(String::from));
            flags.push(path.clone());
            flags
                .extend(["-Xclang", "-add-plugin", "-Xclang", "kandelo-fncasts"].map(String::from));
            flags.push(format!("-fpass-plugin={path}"));
        }
        CallTypesPlugin::BuiltIn => {
            flags
                .extend(["-Xclang", "-add-plugin", "-Xclang", "kandelo-fncasts"].map(String::from));
        }
    }
    flags
}

/// Compiles a C file so that its calls through any function pointer drop the
/// arguments the function doesn't take, as calls through an unprototyped one
/// do (docs/sdk-workarounds.md, `extra-arguments`). Links ignore it, since
/// build systems pass their compiler flags there too.
pub const DROP_EXTRA_ARGUMENTS_FLAG: &str = "-fkandelo-drop-extra-arguments";

/// What the plugin takes for [`DROP_EXTRA_ARGUMENTS_FLAG`].
pub const DROP_EXTRA_ARGUMENTS_PLUGIN_FLAGS: [&str; 4] =
    ["-Xclang", "-plugin-arg-kandelo-fncasts", "-Xclang", "drop-extra-arguments"];

/// Does this invocation's own sanitizer request include CFI? The plugin
/// deletes CFI type tests after recording them, which would silently remove
/// a check the caller asked for, so such compiles go without facts.
pub fn requests_cfi(args: &[String]) -> bool {
    args.iter().any(|arg| {
        arg.strip_prefix("-fsanitize=")
            .is_some_and(|kinds| kinds.split(',').any(|kind| kind.starts_with("cfi")))
    })
}

pub const DEFAULT_MAIN_THREAD_STACK_SIZE: u64 = 8 * 1024 * 1024;
/// libc links the member defining this symbol only when an executable's link
/// requested its stack size. musl then makes that size the default for new
/// threads, as it does on Linux with the `PT_GNU_STACK` size
/// `-z stack-size=` writes (libc/musl-overlay/src/env/__libc_start_main.c).
pub const STACK_SIZE_REQUESTED_SYMBOL: &str = "__kandelo_stack_size_requested";
/// The most memory a program may use when its link does not say, with
/// `--max-memory=`: one page under 4 GiB, all that a Node host allows, so the
/// host decides rather than the link.
pub const DEFAULT_MAX_MEMORY_SIZE: u64 = 65_535 * 65_536;
/// The largest main-thread stack.
pub const MAX_MAIN_THREAD_STACK_SIZE: u64 = 1024 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum ParsedStackSize {
    Valid(u64),
    Invalid,
    Overflow,
}

fn all_chars(value: &str, allowed: impl Fn(char) -> bool) -> bool {
    !value.is_empty() && value.chars().all(allowed)
}

fn parse_lld_stack_size(value: &str) -> ParsedStackSize {
    // Match LLVM 21's radix-0 integer grammar exactly. Invalid spellings are
    // left for wasm-ld to reject so the compiler driver never rewrites input.
    let (digits, radix): (&str, u32) = if (value.starts_with("0x") || value.starts_with("0X"))
        && all_chars(&value[2..], |c| c.is_ascii_hexdigit())
    {
        (&value[2..], 16)
    } else if (value.starts_with("0b") || value.starts_with("0B"))
        && all_chars(&value[2..], |c| c == '0' || c == '1')
    {
        (&value[2..], 2)
    } else if value.starts_with("0o") && all_chars(&value[2..], |c| ('0'..='7').contains(&c)) {
        (&value[2..], 8)
    } else if value.starts_with('0') && value[1..].chars().all(|c| ('0'..='7').contains(&c)) {
        (if value.len() == 1 { "0" } else { &value[1..] }, 8)
    } else if value.starts_with(|c: char| ('1'..='9').contains(&c))
        && value.chars().all(|c| c.is_ascii_digit())
    {
        (value, 10)
    } else {
        return ParsedStackSize::Invalid;
    };

    let trimmed = digits.trim_start_matches('0');
    let significant = if trimmed.is_empty() { "0" } else { trimmed };
    let max_digits = match radix {
        2 => 31,
        8 => 11,
        10 => 10,
        _ => 8,
    };
    if significant.len() > max_digits {
        return ParsedStackSize::Overflow;
    }
    let parsed = u64::from_str_radix(significant, radix).expect("digits already checked");
    if parsed > MAX_MAIN_THREAD_STACK_SIZE {
        return ParsedStackSize::Overflow;
    }
    ParsedStackSize::Valid(parsed)
}

pub const MAX_RESPONSE_FILE_EXPANSIONS: usize = 4096;
pub const MAX_RESPONSE_FILE_TOKENS: usize = 1024 * 1024;
pub const MAX_RESPONSE_FILE_CHARACTERS: usize = 64 * 1024 * 1024;

pub struct ResponseFileContents {
    pub contents: String,
    /// Canonical identity used only while this file is active in the expansion stack.
    pub identity: String,
}

/// Reads one response file; `Ok(None)` when it cannot be read.
pub type ResponseFileReader<'a> = dyn FnMut(&str) -> Result<Option<ResponseFileContents>> + 'a;

fn is_gnu_response_whitespace(c: char) -> bool {
    c == ' ' || c == '\t' || c == '\r' || c == '\n'
}

/// Match LLVM's POSIX TokenizeGNUCommandLine response-file grammar.
pub fn tokenize_gnu_response_file(source: &str) -> Vec<String> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let chars: Vec<char> = source.chars().collect();
    let len = chars.len();
    let mut tokens = Vec::new();
    let mut token = String::new();
    // Quotes can start an empty argument; payload length alone loses it.
    let mut token_started = false;

    let mut i = 0;
    while i < len {
        if !token_started {
            while i < len && is_gnu_response_whitespace(chars[i]) {
                i += 1;
            }
            if i == len {
                break;
            }
        }

        let c = chars[i];
        if !is_gnu_response_whitespace(c) {
            token_started = true;
        }
        if c == '\\' && i + 1 < len {
            i += 1;
            token.push(chars[i]);
            i += 1;
            continue;
        }

        if c == '\'' || c == '"' {
            let quote = c;
            i += 1;
            while i < len && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < len {
                    i += 1;
                }
                token.push(chars[i]);
                i += 1;
            }
            if i == len {
                break;
            }
            i += 1;
            continue;
        }

        if is_gnu_response_whitespace(c) {
            if token_started {
                tokens.push(std::mem::take(&mut token));
                token_started = false;
            }
            i += 1;
            continue;
        }

        token.push(c);
        i += 1;
    }

    if token_started {
        tokens.push(token);
    }
    tokens
}

/// `value` as a JSON string literal, for error messages that name a path.
pub fn json_quote(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn expand_response_files(
    args: &[String],
    read_response_file: &mut ResponseFileReader<'_>,
) -> Result<Vec<String>> {
    enum WorkItem {
        Argument(String),
        Leave(String),
    }
    let mut expanded = Vec::new();
    let mut active_files: HashSet<String> = HashSet::new();
    let mut work: Vec<WorkItem> = args.iter().rev().cloned().map(WorkItem::Argument).collect();

    let mut file_expansions = 0;
    let mut examined_tokens = args.len();
    let mut decoded_characters = 0;
    if examined_tokens > MAX_RESPONSE_FILE_TOKENS {
        return Err(format!(
            "response-file expansion exceeds the {MAX_RESPONSE_FILE_TOKENS}-token safety limit"
        ));
    }

    while let Some(item) = work.pop() {
        let arg = match item {
            WorkItem::Leave(identity) => {
                active_files.remove(&identity);
                continue;
            }
            WorkItem::Argument(arg) => arg,
        };
        if !arg.starts_with('@') || arg.len() == 1 {
            expanded.push(arg);
            continue;
        }
        let path = &arg[1..];
        let Some(response_file) = read_response_file(path)? else {
            return Err(format!(
                "cannot inspect response file {} before linking",
                json_quote(path)
            ));
        };
        if response_file.identity.is_empty() {
            return Err(format!(
                "response file {} has no canonical identity",
                json_quote(path)
            ));
        }
        if active_files.contains(&response_file.identity) {
            return Err(format!(
                "recursive response file {} cannot be inspected safely",
                json_quote(path)
            ));
        }

        file_expansions += 1;
        if file_expansions > MAX_RESPONSE_FILE_EXPANSIONS {
            return Err(format!(
                "response-file expansion exceeds the {MAX_RESPONSE_FILE_EXPANSIONS}-file safety limit"
            ));
        }
        // Characters are counted as UTF-16 code units, like the limit's
        // original JavaScript definition.
        decoded_characters += response_file.contents.encode_utf16().count();
        if decoded_characters > MAX_RESPONSE_FILE_CHARACTERS {
            return Err(format!(
                "response-file expansion exceeds the {MAX_RESPONSE_FILE_CHARACTERS}-character safety limit"
            ));
        }

        let nested = tokenize_gnu_response_file(&response_file.contents);
        examined_tokens += nested.len();
        if examined_tokens > MAX_RESPONSE_FILE_TOKENS {
            return Err(format!(
                "response-file expansion exceeds the {MAX_RESPONSE_FILE_TOKENS}-token safety limit"
            ));
        }

        active_files.insert(response_file.identity.clone());
        work.push(WorkItem::Leave(response_file.identity));
        work.extend(nested.into_iter().rev().map(WorkItem::Argument));
    }

    Ok(expanded)
}

/// Apply the SDK's stack-size floor when no explicit request is present, and
/// otherwise honour the caller's explicit request verbatim — even below the
/// floor (see `requested_stack_size`).
pub fn main_thread_stack_size(
    linker_args: &[String],
    read_response_file: Option<&mut ResponseFileReader<'_>>,
) -> Result<u64> {
    Ok(requested_stack_size(linker_args, read_response_file)?
        .unwrap_or(DEFAULT_MAIN_THREAD_STACK_SIZE))
}

/// The caller's own `-z stack-size=` request, if it made one, resolved the
/// same way repeated operands resolve in wasm-ld itself: last one wins.
/// Callers pass the exact argv emitted for wasm-ld by Clang's `-###` trace.
/// That keeps Clang's option classification and ordering in Clang itself
/// instead of duplicating its driver option table here.
pub fn requested_stack_size(
    linker_args: &[String],
    read_response_file: Option<&mut ResponseFileReader<'_>>,
) -> Result<Option<u64>> {
    let mut result = None;

    let mut consider = |value: &str| -> Result<()> {
        match parse_lld_stack_size(value) {
            ParsedStackSize::Overflow => Err(format!(
                "stack-size={value} exceeds the SDK's {MAX_MAIN_THREAD_STACK_SIZE}-byte stack limit"
            )),
            ParsedStackSize::Invalid => Ok(()),
            ParsedStackSize::Valid(requested) => {
                if requested < DEFAULT_MAIN_THREAD_STACK_SIZE {
                    // HONOUR IT, LOUDLY. Absence of a request gets the floor (a
                    // default); an explicit smaller request is a choice. The
                    // warning is informational. The shadow-stack check raises
                    // SIGSEGV at the overflow; the default only reserves the
                    // capacity Linux programs usually assume.
                    eprintln!(
                        "wasm32posix: stack-size={requested} is below the SDK floor of \
                         {DEFAULT_MAIN_THREAD_STACK_SIZE}. Honouring it. Overflow of this \
                         stack raises SIGSEGV; the stack does not grow."
                    );
                }
                result = Some(requested);
                Ok(())
            }
        }
    };

    let lld_args = match read_response_file {
        Some(reader) => expand_response_files(linker_args, reader)?,
        None => linker_args.to_vec(),
    };
    let mut i = 0;
    while i < lld_args.len() {
        let arg = &lld_args[i];
        if arg == "--" {
            break;
        }
        if arg == "-z" {
            i += 1;
            if let Some(value) = lld_args.get(i).and_then(|v| v.strip_prefix("stack-size=")) {
                consider(value)?;
            }
            i += 1;
            continue;
        }
        if let Some(value) = arg.strip_prefix("-zstack-size=") {
            consider(value)?;
        }
        i += 1;
    }

    Ok(result)
}

/// The lowest function-table index an executable gives a function. musl's
/// `SIG_DFL`, `SIG_IGN` and `SIG_HOLD` are the function pointers 0, 1 and 2,
/// and the host dispatches signal handlers by table index, so those slots
/// stay empty.
pub const MIN_FUNCTION_TABLE_BASE: u64 = 3;

/// The function-table base an executable link uses: the caller's last
/// `--table-base` request, or `MIN_FUNCTION_TABLE_BASE`. A language runtime
/// that gives low values a non-pointer meaning raises the base so that no
/// function lands there; Swift's runtime, for one, treats every value below
/// 4096 as an extra inhabitant of a pointer. Like `main_thread_stack_size`,
/// this reads the exact argv Clang's `-###` trace emits for wasm-ld, with
/// response files already expanded.
///
/// wasm-ld keeps the last occurrence and reads it as a decimal integer. The
/// SDK appends its own `--table-base` after the caller's arguments, so a
/// request it cannot read is an error here rather than silently replaced.
pub fn function_table_base(linker_args: &[String]) -> Result<u64> {
    let mut result = MIN_FUNCTION_TABLE_BASE;
    let mut i = 0;
    while i < linker_args.len() {
        let arg = &linker_args[i];
        if arg == "--" {
            break;
        }
        let value = if arg == "--table-base" || arg == "-table-base" {
            i += 1;
            Some(linker_args.get(i).map(String::as_str).unwrap_or(""))
        } else {
            arg.strip_prefix("--table-base=")
                .or_else(|| arg.strip_prefix("-table-base="))
        };
        if let Some(value) = value {
            let requested = value
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| value.parse::<u32>().ok())
                .flatten()
                .ok_or_else(|| format!("--table-base={value} is not a decimal table index"))?;
            if u64::from(requested) < MIN_FUNCTION_TABLE_BASE {
                return Err(format!(
                    "--table-base={requested} would place functions in the table slots \
                     reserved for SIG_DFL, SIG_IGN and SIG_HOLD; the lowest base is \
                     {MIN_FUNCTION_TABLE_BASE}"
                ));
            }
            result = u64::from(requested);
        }
        i += 1;
    }
    Ok(result)
}

/// The generated link-time allowance (see `host_imports_allowance`).
pub const HOST_IMPORTS_ALLOWANCE_FILE: &str = "kandelo-link-imports.txt";

/// Path of the link-time allowance inside a glue directory.
pub fn host_imports_allowance(glue_dir: &str) -> String {
    join(glue_dir, HOST_IMPORTS_ALLOWANCE_FILE)
}

pub fn join(dir: &str, name: &str) -> String {
    crate::node_path::join(&[dir, name])
}

/// `None` omits the stack-size or table-base flag entirely instead of
/// falling back to the default. The driver's provisional link trace uses
/// that to take an uncontaminated measurement of the caller's own
/// `-z stack-size=` and `--table-base` requests: wasm-ld resolves repeated
/// operands last-one-wins, so injecting even the default value would
/// override a genuine caller request in the same measurement trace.
pub fn link_flags(
    _arch: WasmArch,
    host_imports_file: &str,
    main_thread_stack_size_bytes: Option<u64>,
    stack_size_requested: bool,
    function_table_base: Option<u64>,
) -> Vec<String> {
    let mut flags: Vec<String> = [
        "-nostdlib",
        // Reactor link mode leaves constructor ownership with musl. The host
        // still enters through the explicitly exported `_start` below.
        "-Wl,--no-entry",
        "-Wl,--export=_start",
        "-Wl,--export=__heap_base",
        "-Wl,--import-memory",
        "-Wl,--shared-memory",
    ]
    .map(String::from)
    .to_vec();
    // An executable may leave undefined only what the host supplies:
    // The generated union of base imports and explicit extension symbols.
    // Module/name/signature admission below rejects a symbol placed in the
    // wrong namespace. Anything else is a link error, so
    // configure checks report missing functions as missing and no program
    // ships a call that traps at run time.
    flags.push(format!("-Wl,--allow-undefined-file={host_imports_file}"));
    // Reserve an 8 MiB main-thread shadow stack by default (see
    // main_thread_stack_size and docs/sdk-guide.md): wasm-ld's default is
    // ~64 KiB. Overflow is caught by the shadow-stack check, not a guard page.
    if let Some(size) = main_thread_stack_size_bytes {
        flags.push(format!("-Wl,-z,stack-size={size}"));
    }
    // A requested size is also new threads' default, as on Linux; the SDK's
    // floor is not (see STACK_SIZE_REQUESTED_SYMBOL).
    if stack_size_requested {
        flags.push(format!("-Wl,-u,{STACK_SIZE_REQUESTED_SYMBOL}"));
    }
    if let Some(base) = function_table_base {
        flags.push(format!("-Wl,--table-base={base}"));
    }
    flags.extend(
        [
            "-Wl,--global-base=1114112",
            "-Wl,--export-table",
            "-Wl,--growable-table",
            "-Wl,--export=__wasm_init_tls",
            "-Wl,--export=__tls_base",
            "-Wl,--export=__tls_size",
            "-Wl,--export=__tls_align",
            "-Wl,--export=__stack_pointer",
            // The shadow-stack guard. `-u` pulls the stackless trampoline
            // (and the libc notes it references) into every executable.
            // Side modules import these from the main module.
            "-Wl,-u,__kandelo_stack_overflow",
            "-Wl,--export=__stack_limit",
            "-Wl,--export=__stack_base",
            "-Wl,--export=__stack_check_suspend",
            "-Wl,--export=__kandelo_stack_overflow",
            "-Wl,--export=__wasm_thread_init",
            // A program that can load modules reaches the symbols -rdynamic
            // selects through its dynamic symbol index (table slots and
            // addresses), so wasm-ld does not also export them. Every guest
            // thread instantiates the program, and engines create an object
            // per export per instance. The explicit exports above stay.
            "-Wl,--kandelo-table-bound-dynsym",
            // `__abi_version` is exported by libc/glue/channel_syscall.c itself
            // (`export_name`, `used`, `retain`), so no linker flag is needed.
        ]
        .map(String::from),
    );
    flags
}

/// Compile position-independent code, as `-fPIC` does, and give `-shared`
/// links the smaller form that only programs with loader version 3 can open
/// (docs/sdk-guide.md, "Programs that share libraries"). Every `-shared`
/// link builds a library that programs can be linked against.
pub const SHARED_LIBRARIES_FLAG: &str = "-fkandelo-shared-libraries";

/// `-fkandelo-link-default=static`: programs link the library being built
/// statically unless they say otherwise. Without it they take its shared form
/// over its archive, as other systems' linkers do.
pub const LINK_DEFAULT_PREFIX: &str = "-fkandelo-link-default=";

/// `-fkandelo-link=[<library>:](shared|static)[,...]`: how a program links one
/// library, named as in `-l`, or all of them, over the libraries' defaults.
/// The choice for one library wins.
pub const LINK_PREFIX: &str = "-fkandelo-link=";

/// The visibility a compile gets unless the caller chooses one: Unix default
/// visibility, as on macOS, Linux and the BSDs.
///
/// Clang gives WebAssembly symbols hidden visibility unless told otherwise.
/// Hidden, -rdynamic and -Wl,--export-dynamic, which export
/// default-visibility symbols, exported nothing a plugin could call, and a
/// shared library offered nothing its default-visibility code defines. An
/// executable's code is the same either way: only its export set under
/// --export-dynamic changes. wasm-ld imports a library's own weak functions
/// (C++ inline and template functions), so that a program can replace them;
/// the loader binds each to the library's own when nothing before it in the
/// search order has one. A caller's own -fvisibility, later on the command
/// line, wins.
pub fn default_visibility_flags() -> Vec<String> {
    vec!["-fvisibility=default".to_string()]
}

/// Link flags for building shared Wasm libraries (.so side modules).
pub fn shared_link_flags(parsed: &ParsedArgs) -> Vec<String> {
    let mut flags = [
        // Side modules keep --allow-undefined: their undefined symbols are
        // resolved against the main program by the dynamic loader at dlopen,
        // a real dynamic-linking boundary.
        "-nostdlib",
        "-Wl,--experimental-pic",
        "-Wl,--shared",
        "-Wl,--shared-memory",
        // Shared memory needs these features, which the linker reads from the
        // object files. A library may have none: Python's libpython3.so only
        // names the library that holds the code. -Xlinker keeps the comma.
        "-Xlinker",
        "--extra-features=atomics,bulk-memory",
        "-Wl,--kandelo-side-dynsym",
        "-Wl,--allow-undefined",
        // The host gives each thread its own thread-local block through these.
        // They are the loader's, not symbols the library offers.
        "-Wl,--export-if-defined=__wasm_init_tls",
        "-Wl,--export-if-defined=__tls_base",
        "-Wl,--export-if-defined=__tls_size",
        "-Wl,--export-if-defined=__tls_align",
    ]
    .to_vec();
    // Every shared library can be opened with dlopen and linked against, as
    // on other systems. Its interface is every symbol it does not hide.
    flags.push("-Wl,--export-dynamic");
    if parsed.shared_libraries {
        flags.extend([
            // A library's own strong definitions bind inside it, which leaves
            // the loader fewer symbols to bind in every process.
            // WHY not for every library: no Unix linker does this unasked. A
            // library with its own copy of the C++ runtime would no longer
            // share type information with its program, which then could not
            // catch the library's exceptions.
            "-Wl,--Bsymbolic",
            // No Wasm export for each function the symbol index already lists.
            // WHY not for every library: programs that import loader version 1
            // or 2 find a library's functions only by their exports
            // (docs/program-extensions.md).
            "-Wl,--kandelo-table-bound-dynsym",
        ]);
    }
    let mut flags: Vec<String> = flags.into_iter().map(String::from).collect();
    let default = parsed.link_default.as_deref().unwrap_or("shared");
    flags.push(format!("-Wl,--kandelo-link-default={default}"));
    flags
}

/// The link's choices of how to link its libraries ([`LINK_PREFIX`]).
pub fn link_choice_flags(parsed: &ParsedArgs) -> Vec<String> {
    parsed.link_choices.iter().map(|choice| format!("-Wl,--kandelo-link={choice}")).collect()
}

/// [SDK-WORKAROUND: elf-link-flags] Flags build systems pass for ELF, or for
/// libraries musl keeps in libc (docs/sdk-workarounds.md).
const IGNORED_EXACT: &[&str] = &[
    // The SDK's own lld links everything.
    "-fuse-ld=lld",
    "-lpthread",
    "-fPIE",
    "-pie",
    "-lrt",
    "-lresolv",
    "-lm",
    "-lcrypt",
    "-lutil",
    // -lgcc_s: WebAssembly has no shared libgcc; unwinder/intrinsic symbols
    // come from the compiler runtime. A bare -lc is NOT ignored: the SDK
    // preserves and orders explicit -lc after the syscall glue.
    "-lgcc_s",
    // wasm-ld rejects --start-group/--end-group, and resolves archive members
    // regardless of command-line order. Meson emits them.
    "-Wl,--start-group",
    "-Wl,--end-group",
    // ncurses asks GNU ld for statistics. LLVM's ELF linker accepts the option
    // and prints none; its WebAssembly linker rejects it.
    "-Wl,-stats",
    "-Wl,--stats",
    // Kandelo's linker already does what these ask for, or they describe how
    // an ELF file is laid out. A library's undefined symbols are the loader's
    // to find, so `--no-undefined` has nothing to check yet.
    "-Wl,--enable-new-dtags",
    "-Wl,--disable-new-dtags",
    "-Wl,--eh-frame-hdr",
    "-Wl,--sort-common",
    "-Wl,--no-undefined",
    "-Wl,--allow-shlib-undefined",
    "-Wl,--no-allow-shlib-undefined",
    "-Wl,--copy-dt-needed-entries",
    "-Wl,--no-copy-dt-needed-entries",
    "-Wl,-Bsymbolic",
    "-Wl,-z,defs",
    "-Wl,-z,lazy",
    "-Wl,-z,noexecstack",
    "-Wl,-z,text",
    "-Wl,-z,relro",
    "-Wl,-z,now",
    "-Wl,-z,nocopyreloc",
];

const IGNORED_PREFIXES: &[&str] = &[
    "-Wl,-rpath,",
    "-Wl,-rpath-link,",
    "-Wl,-soname,",
];

const WARN_FLAGS: &[&str] = &["-dynamiclib"];

/// Target spellings that name this SDK's own target. Configure scripts pass
/// Kandelo's GNU host, its older `-unknown-kandelo` spelling or the Linux
/// musl aliases. D, Swift and Zig name the Kandelo target itself; their build
/// systems pass it to the C compiler for runtime sources.
fn is_equivalent_wasm_target(value: &str, arch: WasmArch) -> bool {
    value == target_triple(arch)
        || value == arch.kandelo_host_triple()
        || value == format!("{}-unknown-kandelo", arch.as_str())
        || value == format!("{}-unknown-linux-musl", arch.as_str())
        || value == format!("{}-linux-musl", arch.as_str())
        || value == format!("{}-kandelo-musl", arch.as_str())
}

/// Libraries a shared library leaves to the program: a copy of libc or the C++
/// runtime inside the library would have its own heap, `errno` and exception
/// state. ncurses names libc in the same argument as its soname.
const PROGRAM_LIBRARIES: &[&str] = &["-lc", "-lc++", "-lc++abi", "-lstdc++"];

/// Options that keep a compiler from adding the C++ library to a link.
pub const NO_CXX_LIBRARY: &[&str] = &["-nostdlib", "-nodefaultlibs", "-nostdlib++"];

/// What is left of one `-Wl,` argument of a program link, or of a library that
/// programs link against. A library's name and a run path mean what they mean
/// on other systems.
///
/// Build systems put several options in one argument; zlib passes
/// `-Wl,-soname,libz.so.1,--version-script,zlib.map`. So each option is
/// dropped or kept by itself.
fn shared_library_linker_options(options: &[&str], library: bool) -> Vec<String> {
    let mut kept: Vec<&str> = Vec::new();
    let mut options = options.iter().copied();
    while let Some(option) = options.next() {
        let (name, value) = linker_option(option);
        let takes_value = LINKER_OPTIONS_WITH_VALUES.contains(&name);
        if !option.starts_with('-') || !takes_value {
            if library && PROGRAM_LIBRARIES.contains(&option) {
                continue;
            }
            if !IGNORED_EXACT.contains(&format!("-Wl,{option}").as_str()) {
                kept.push(option);
            }
            continue;
        }
        let Some(value) = value.or_else(|| options.next()) else {
            kept.push(option);
            continue;
        };
        match name {
            "soname" | "h" if library => kept.extend(["-soname", value]),
            "rpath" | "R" => kept.extend(["-rpath", value]),
            "version-script" => kept.extend(["--version-script", value]),
            "z" if !IGNORED_EXACT.contains(&format!("-Wl,-z,{value}").as_str()) => {
                kept.extend(["-z", value]);
            }
            _ => {}
        }
    }
    kept.into_iter().map(String::from).collect()
}

/// Linker options this driver reads whose value may be the next word.
const LINKER_OPTIONS_WITH_VALUES: &[&str] =
    &["soname", "h", "rpath", "R", "rpath-link", "version-script", "z"];

/// A linker option's name, and its value when both are one word: `-soname=x`,
/// `-znodelete`, `-hlibpython3.15.so.1.0`.
fn linker_option(option: &str) -> (&str, Option<&str>) {
    let name = option.trim_start_matches('-');
    for (letter, prefix) in [("z", "-z"), ("h", "-h"), ("R", "-R")] {
        let value = option.strip_prefix(prefix).filter(|value| !value.is_empty());
        if value.is_some() && option != "-help" {
            return (letter, value);
        }
    }
    name.split_once('=').map_or((name, None), |(name, value)| (name, Some(value)))
}

/// The linker words one compiler argument carries, and how many arguments
/// that took: `-Wl,a,b`, or `-Xlinker a`, which CMake writes for `LINKER:`.
///
/// The linker reads a value from the next word, whichever argument it came
/// in: krb5 passes `-Wl,-rpath -Wl,/lib`, and names its version script as if
/// it were an input, `-Wl,--version-script binutils.versions`.
fn linker_words(args: &[String]) -> Option<(Vec<&str>, usize)> {
    let one = |args: &'_ [String]| match args {
        [first, ..] if first.starts_with("-Wl,") => Some(1),
        [first, _, ..] if first == "-Xlinker" => Some(2),
        _ => None,
    };
    let mut used = one(args)?;
    let mut words: Vec<&str> = split_linker_argument(&args[used - 1]);
    // The words before the last may themselves be values: -rpath,-z.
    let mut wants_value = false;
    for word in &words {
        let (name, value) = linker_option(word);
        wants_value = !wants_value
            && word.starts_with('-')
            && value.is_none()
            && LINKER_OPTIONS_WITH_VALUES.contains(&name);
    }
    if wants_value {
        // The compiler's own options do not reach the linker.
        let input = args.get(used).filter(|next| !next.starts_with('-')).map(|_| 1);
        if let Some(more) = one(&args[used..]).or(input) {
            used += more;
            words.extend(split_linker_argument(&args[used - 1]));
        }
    }
    Some((words, used))
}

/// `-Wl,a,b` is two words. The argument after `-Xlinker` is one, commas and
/// all, and so is an input.
fn split_linker_argument(arg: &str) -> Vec<&str> {
    match arg.strip_prefix("-Wl,") {
        Some(words) => words.split(',').collect(),
        None => vec![arg],
    }
}

pub struct FilterResult {
    pub filtered: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn filter_args(args: &[String], arch: WasmArch) -> FilterResult {
    let mut filtered = Vec::new();
    let mut warnings = Vec::new();
    let prefix = tool_prefix(arch);
    let library = args.iter().any(|arg| arg == "-shared");

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some(value) = arg.strip_prefix("--target=") {
            if is_equivalent_wasm_target(value, arch) {
                i += 1;
                continue;
            }
        }
        if (arg == "--target" || arg == "-target")
            && i + 1 < args.len()
            && is_equivalent_wasm_target(&args[i + 1], arch)
        {
            i += 2;
            continue;
        }
        if let Some((words, used)) = linker_words(&args[i..]) {
            let kept = shared_library_linker_options(&words, library);
            if kept.iter().any(|word| word.contains(',')) || arg == "-Xlinker" {
                for word in kept {
                    filtered.extend(["-Xlinker".to_string(), word]);
                }
            } else if !kept.is_empty() {
                filtered.push(format!("-Wl,{}", kept.join(",")));
            }
            i += used;
            continue;
        }
        if library && PROGRAM_LIBRARIES.contains(&arg.as_str()) {
            i += 1;
            continue;
        }
        // Clang links libc++ for -lstdc++ on systems whose C++ library that is,
        // such as macOS and the BSDs, unless the caller asks for no standard
        // libraries. PHP and others name -lstdc++ on every system.
        let names_libstdcxx =
            if arg == "-l" { args.get(i + 1).is_some_and(|name| name == "stdc++") } else { arg == "-lstdc++" };
        if names_libstdcxx && !args.iter().any(|a| NO_CXX_LIBRARY.contains(&a.as_str())) {
            filtered.extend(["-lc++", "-lc++abi"].map(String::from));
            i += if arg == "-l" { 2 } else { 1 };
            continue;
        }
        if IGNORED_EXACT.contains(&arg.as_str())
            || IGNORED_PREFIXES.iter().any(|p| arg.starts_with(p))
        {
            i += 1;
            continue;
        }
        // -rdynamic: export the executable's symbols to the modules it
        // loads. wasm-ld spells that --export-dynamic; it exports
        // default-visibility symbols, which compile_flags makes the default.
        if arg == "-rdynamic" {
            filtered.push("-Wl,--export-dynamic".into());
            i += 1;
            continue;
        }
        // The driver hands it to the plugin (build_clang_args_internal).
        if arg == DROP_EXTRA_ARGUMENTS_FLAG {
            i += 1;
            continue;
        }
        // A fat object also holds ordinary code, for a linker that can't read
        // bitcode. Clang writes them for ELF only, and rejects the flag for
        // other formats. Wasm-ld always reads bitcode.
        if arg == "-ffat-lto-objects" {
            warnings.push(format!(
                "{prefix}-cc: warning: {arg} is ignored: WebAssembly objects compiled with -flto hold only LLVM \
                 bitcode, which every link accepts"
            ));
            i += 1;
            continue;
        }
        if WARN_FLAGS.contains(&arg.as_str()) {
            warnings.push(format!(
                "{prefix}-cc: warning: {arg} is not supported for Wasm targets (ignored)"
            ));
            i += 1;
            continue;
        }
        filtered.push(arg.clone());
        i += 1;
    }

    FilterResult { filtered, warnings }
}

#[derive(Debug, Default, Clone)]
pub struct ParsedArgs {
    pub compile_only: bool,
    pub preprocess_only: bool,
    /// Clang's `cpp` mode, which preprocesses like `-E` but reads a file of
    /// any name as C, and standard input when no file is named.
    pub cpp_mode: bool,
    pub assembly_only: bool,
    pub shared: bool,
    /// `-r`: the link writes an object for a later link, not a program.
    pub relocatable: bool,
    pub pic: bool,
    /// [`SHARED_LIBRARIES_FLAG`]. It implies `pic`.
    pub shared_libraries: bool,
    /// [`LINK_DEFAULT_PREFIX`]'s value.
    pub link_default: Option<String>,
    /// [`LINK_PREFIX`]'s choices, in order.
    pub link_choices: Vec<String>,
    pub link_dl: bool,
    /// `-flto-jobs=`: how many ThinLTO jobs a link runs at once.
    pub lto_jobs: Option<String>,
    pub thread_slots: Option<i64>,
    /// `--kandelo-fiction` selections, unvalidated (`crate::fictions`).
    pub fictions: Vec<String>,
    pub output_file: Option<String>,
    pub source_files: Vec<String>,
    pub object_files: Vec<String>,
    pub archive_files: Vec<String>,
    /// Is there an input that clang translates, but not from C, C++ or
    /// Objective-C: assembly, LLVM's IR or a header? Each is in `other_args`.
    pub other_inputs: bool,
    /// Is one of them assembly?
    pub assembly_inputs: bool,
    pub other_args: Vec<String>,
    /// Arguments forwarded to clang, in the exact order supplied by the caller.
    pub forwarded_args: Vec<String>,
}

const HEADER_EXTS: &[&str] = &[".h", ".hh", ".hpp", ".hxx", ".h++", ".H"];
const ASSEMBLY_EXTS: &[&str] = &[".s", ".S", ".sx", ".asm"];
const IR_EXTS: &[&str] = &[".ll", ".bc"];
const ARCHIVE_EXTS: &[&str] = &[".a"];

// Flags that consume the next argument as a value (not a file path).
const FLAGS_WITH_VALUE: &[&str] = &[
    "-MT",
    "-MF",
    "-MQ",
    "-MJ",
    "-isystem",
    "-include",
    "-imacros",
    "-idirafter",
    "-iprefix",
    "-iwithprefix",
    "-iwithprefixbefore",
    "-isysroot",
    "-target",
    "-arch",
    "-x",
    "-D",
    "-U",
    "-I",
    "-L",
    "-F",
];

/// The text from the last `.` on, or the whole argument when it has none.
fn extension(arg: &str) -> &str {
    match arg.rfind('.') {
        Some(index) => &arg[index..],
        None => arg,
    }
}

pub fn parse_args(args: &[String]) -> Result<ParsedArgs> {
    let mut result = ParsedArgs::default();
    // What `-x` says the files after it hold.
    let mut forced: Option<&str> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-c" {
            result.compile_only = true;
        } else if arg == "-shared" {
            result.shared = true;
        } else if arg == "-r" {
            result.relocatable = true;
            result.forwarded_args.push(arg.to_string());
        } else if arg == "-fPIC" {
            result.pic = true;
        } else if arg == SHARED_LIBRARIES_FLAG {
            result.shared_libraries = true;
            result.pic = true;
        } else if let Some(value) = arg.strip_prefix(LINK_DEFAULT_PREFIX) {
            if !matches!(value, "shared" | "static") {
                return Err(format!("{LINK_DEFAULT_PREFIX} takes shared or static, not {value:?}"));
            }
            result.link_default = Some(value.to_string());
        } else if let Some(value) = arg.strip_prefix(LINK_PREFIX) {
            for choice in value.split(',') {
                let how = choice.rsplit_once(':').map_or(choice, |(_, how)| how);
                if !matches!(how, "shared" | "static") {
                    return Err(format!(
                        "{LINK_PREFIX} takes [<library>:](shared|static), not {choice:?}"
                    ));
                }
                result.link_choices.push(choice.to_string());
            }
        } else if arg == "-static" {
            // Clang does not pass it on for WebAssembly.
            result.link_choices.push("static".into());
            result.other_args.push(arg.to_string());
            result.forwarded_args.push(arg.to_string());
        } else if arg == "-ldl" {
            result.link_dl = true;
        } else if let Some(jobs) = arg.strip_prefix("-flto-jobs=") {
            result.lto_jobs = Some(jobs.to_string());
        } else if arg == "--kandelo-thread-slots" || arg == "--wasm-posix-thread-slots" {
            i += 1;
            result.thread_slots = Some(parse_thread_slot_declaration(
                args.get(i).map(String::as_str),
                arg,
            )?);
        } else if let Some(value) = arg.strip_prefix("--kandelo-thread-slots=") {
            result.thread_slots = Some(parse_thread_slot_declaration(
                Some(value),
                "--kandelo-thread-slots",
            )?);
        } else if let Some(value) = arg.strip_prefix("--wasm-posix-thread-slots=") {
            result.thread_slots = Some(parse_thread_slot_declaration(
                Some(value),
                "--wasm-posix-thread-slots",
            )?);
        } else if arg == crate::fictions::FLAG {
            i += 1;
            match args.get(i) {
                Some(value) => result.fictions.push(value.clone()),
                None => return Err(format!("{arg} requires a fiction selection")),
            }
        } else if let Some(value) = arg
            .strip_prefix(crate::fictions::FLAG)
            .and_then(|rest| rest.strip_prefix('='))
        {
            result.fictions.push(value.to_string());
        } else if arg == "-E" {
            result.preprocess_only = true;
        } else if arg == "--driver-mode=cpp" {
            result.preprocess_only = true;
            result.cpp_mode = true;
        } else if arg == "-S" {
            result.assembly_only = true;
        } else if arg == "-o" {
            i += 1;
            result.output_file = args.get(i).cloned();
        } else if arg.starts_with("-o") && arg.len() > 2 {
            result.output_file = Some(arg[2..].to_string());
        } else if FLAGS_WITH_VALUE.contains(&arg) || OPAQUE_FLAGS_WITH_VALUE.contains(&arg) {
            // Flag that takes the next arg as its value — keep both as otherArgs.
            if arg == "-x" {
                forced = args
                    .get(i + 1)
                    .map(String::as_str)
                    .filter(|&language| language != "none");
            }
            result.other_args.push(arg.to_string());
            result.forwarded_args.push(arg.to_string());
            i += 1;
            if let Some(value) = args.get(i) {
                result.other_args.push(value.clone());
                result.forwarded_args.push(value.clone());
            }
        } else if arg == "-" || !arg.starts_with(['-', '@']) {
            let ext = extension(arg);
            let assembly = match forced {
                Some(language) => language.starts_with("assembler"),
                None => ASSEMBLY_EXTS.contains(&ext),
            };
            let source = match forced {
                Some(language) => !assembly && language != "ir" && !language.ends_with("header"),
                None => {
                    (C_INPUT_EXTS.contains(&ext) || CXX_INPUT_EXTS.contains(&ext))
                        && !HEADER_EXTS.contains(&ext)
                }
            };
            let other = match forced {
                Some(_) => !source,
                None => HEADER_EXTS.contains(&ext) || IR_EXTS.contains(&ext),
            };
            if assembly || other {
                result.other_inputs = true;
                result.assembly_inputs |= assembly;
                result.other_args.push(arg.to_string());
            } else if source {
                result.source_files.push(arg.to_string());
            } else if ARCHIVE_EXTS.contains(&ext) {
                result.archive_files.push(arg.to_string());
            } else {
                // Any other name is a link input, as for every Unix compiler:
                // Makefiles name a shared library's objects `.lo`, `.os` or
                // `.xo`, and readline names them `history.so`.
                result.object_files.push(arg.to_string());
            }
            result.forwarded_args.push(arg.to_string());
        } else {
            if let Some(language) = arg.strip_prefix("-x") {
                forced = Some(language).filter(|&language| language != "none");
            }
            result.other_args.push(arg.to_string());
            result.forwarded_args.push(arg.to_string());
        }
        i += 1;
    }

    Ok(result)
}

pub fn needs_linking(parsed: &ParsedArgs) -> bool {
    if parsed.compile_only || parsed.preprocess_only || parsed.assembly_only {
        return false;
    }
    if parsed
        .other_args
        .iter()
        .any(|arg| arg.starts_with("-Wl,@") || arg.starts_with('@'))
    {
        return true;
    }
    !parsed.source_files.is_empty()
        || !parsed.object_files.is_empty()
        || !parsed.archive_files.is_empty()
        || parsed.other_inputs
}

pub const THREAD_SLOT_USE_HOST_DEFAULT: i64 = -1;
pub const THREAD_SLOT_NONE: i64 = 0;

pub fn thread_slot_declaration_define(value: i64) -> String {
    format!("-DWASM_POSIX_THREAD_SLOT_DECL={value}")
}

const MAX_SAFE_INTEGER: i128 = (1 << 53) - 1;

pub fn parse_thread_slot_declaration(value: Option<&str>, flag: &str) -> Result<i64> {
    let value = match value {
        Some(value) if !value.is_empty() => value,
        _ => return Err(format!("{flag} requires -1, 0, or a positive integer")),
    };
    let invalid = || format!("{flag} must be -1, 0, or a positive integer");
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(invalid());
    }
    let parsed: i128 = value.parse().map_err(|_| invalid())?;
    if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&parsed)
        || parsed < THREAD_SLOT_USE_HOST_DEFAULT as i128
    {
        return Err(invalid());
    }
    Ok(parsed as i64)
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// JavaScript's `\s` class.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// Every position at which `needle` occurs in `text`.
fn occurrences<'a>(text: &'a [char], needle: &'a [char]) -> impl Iterator<Item = usize> + 'a {
    (0..text.len().saturating_sub(needle.len() - 1))
        .filter(move |&i| text.len() >= i + needle.len() && &text[i..i + needle.len()] == needle)
}

fn word_starts_at(text: &[char], at: usize) -> bool {
    at == 0 || !is_word_char(text[at - 1])
}

fn skip_spaces(text: &[char], mut at: usize) -> usize {
    while at < text.len() && is_js_space(text[at]) {
        at += 1;
    }
    at
}

/// The source patterns that make a program's thread use uncertain:
/// `pthread_create`, `thrd_create`, `\bclone\s*\(`, `std::thread`,
/// `#include\s*<thread>`, `\bdlopen\b`, `__wasm_dlopen`.
fn suggests_threads_or_dynamic_linking(text: &str) -> bool {
    if [
        "pthread_create",
        "thrd_create",
        "std::thread",
        "__wasm_dlopen",
    ]
    .iter()
    .any(|literal| text.contains(literal))
    {
        return true;
    }
    let chars: Vec<char> = text.chars().collect();
    let clone: Vec<char> = "clone".chars().collect();
    if occurrences(&chars, &clone).any(|at| {
        word_starts_at(&chars, at) && chars.get(skip_spaces(&chars, at + clone.len())) == Some(&'(')
    }) {
        return true;
    }
    let include: Vec<char> = "#include".chars().collect();
    let thread: Vec<char> = "<thread>".chars().collect();
    if occurrences(&chars, &include).any(|at| {
        let rest = skip_spaces(&chars, at + include.len());
        chars.len() >= rest + thread.len() && chars[rest..rest + thread.len()] == thread[..]
    }) {
        return true;
    }
    let dlopen: Vec<char> = "dlopen".chars().collect();
    occurrences(&chars, &dlopen).any(|at| {
        let end = at + dlopen.len();
        word_starts_at(&chars, at) && (end == chars.len() || !is_word_char(chars[end]))
    })
}

fn raw_args_suggest_threads_or_dynamic_linking(args: &[String]) -> bool {
    args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "-pthread" | "-lpthread" | "-ldl" | "-shared" | "-dynamiclib" | "-rdynamic"
        ) || arg.starts_with("-Wl,-rpath")
            || arg.starts_with("-Wl,-soname")
            || arg.starts_with("-Wl,--export-dynamic")
    })
}

fn has_uncertain_link_input(parsed: &ParsedArgs) -> bool {
    if !parsed.object_files.is_empty() || !parsed.archive_files.is_empty() || parsed.other_inputs {
        return true;
    }
    parsed.other_args.iter().any(|arg| {
        arg.starts_with("-l")
            || arg.starts_with("-Wl,")
            || arg.starts_with('@')
    })
}

pub fn infer_thread_slot_declaration(
    parsed: &ParsedArgs,
    raw_args: &[String],
    read_file: &dyn Fn(&str) -> Option<String>,
) -> i64 {
    if let Some(slots) = parsed.thread_slots {
        return slots;
    }
    if parsed.shared || parsed.link_dl {
        return THREAD_SLOT_USE_HOST_DEFAULT;
    }
    if raw_args_suggest_threads_or_dynamic_linking(raw_args) || has_uncertain_link_input(parsed) {
        return THREAD_SLOT_USE_HOST_DEFAULT;
    }
    if parsed.source_files.is_empty() {
        return THREAD_SLOT_USE_HOST_DEFAULT;
    }
    for source in &parsed.source_files {
        match read_file(source) {
            None => return THREAD_SLOT_USE_HOST_DEFAULT,
            Some(text) if suggests_threads_or_dynamic_linking(&text) => {
                return THREAD_SLOT_USE_HOST_DEFAULT;
            }
            Some(_) => {}
        }
    }
    THREAD_SLOT_NONE
}

/// Read a source file as UTF-8 text (invalid sequences replaced), or `None`.
pub fn read_text_file(path: &str) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn stack_size_grammar_matches_llvm_radix_zero() {
        assert_eq!(parse_lld_stack_size("0"), ParsedStackSize::Valid(0));
        assert_eq!(parse_lld_stack_size("017"), ParsedStackSize::Valid(15));
        assert_eq!(parse_lld_stack_size("0o17"), ParsedStackSize::Valid(15));
        assert_eq!(parse_lld_stack_size("0O17"), ParsedStackSize::Invalid);
        assert_eq!(parse_lld_stack_size("0x10"), ParsedStackSize::Valid(16));
        assert_eq!(parse_lld_stack_size("0b101"), ParsedStackSize::Valid(5));
        assert_eq!(
            parse_lld_stack_size("1048576"),
            ParsedStackSize::Valid(1048576)
        );
        assert_eq!(parse_lld_stack_size("08"), ParsedStackSize::Invalid);
        assert_eq!(parse_lld_stack_size("1k"), ParsedStackSize::Invalid);
        assert_eq!(parse_lld_stack_size(""), ParsedStackSize::Invalid);
        assert_eq!(parse_lld_stack_size("0x"), ParsedStackSize::Invalid);
        assert_eq!(
            parse_lld_stack_size("0x40000001"),
            ParsedStackSize::Overflow
        );
        assert_eq!(
            parse_lld_stack_size("99999999999"),
            ParsedStackSize::Overflow
        );
        assert_eq!(
            parse_lld_stack_size("0x0000000040000000"),
            ParsedStackSize::Valid(1 << 30)
        );
    }

    #[test]
    fn tokenizer_matches_gnu_grammar() {
        assert_eq!(
            tokenize_gnu_response_file("\u{feff} a 'b c' \"d\\\"e\" f\\ g\n"),
            strings(&["a", "b c", "d\"e", "f g"])
        );
        assert_eq!(
            tokenize_gnu_response_file("'unterminated"),
            strings(&["unterminated"])
        );
        assert_eq!(tokenize_gnu_response_file("x\\"), strings(&["x\\"]));
    }

    #[test]
    fn tokenizer_preserves_empty_quoted_arguments() {
        assert_eq!(
            tokenize_gnu_response_file(r#"-I "" source.c '' 'a'"" ""b '' ''"#),
            strings(&["-I", "", "source.c", "", "a", "b", "", ""])
        );
        assert_eq!(tokenize_gnu_response_file(r#""""#), strings(&[""]));
        assert_eq!(tokenize_gnu_response_file("  \n\t"), Vec::<String>::new());
    }

    #[test]
    fn last_stack_request_wins() {
        let args = strings(&["-z", "stack-size=16777216", "-zstack-size=9437184"]);
        assert_eq!(main_thread_stack_size(&args, None).unwrap(), 9437184);
        assert_eq!(
            main_thread_stack_size(&[], None).unwrap(),
            DEFAULT_MAIN_THREAD_STACK_SIZE
        );
        let after_terminator = strings(&["--", "-zstack-size=9437184"]);
        assert_eq!(
            main_thread_stack_size(&after_terminator, None).unwrap(),
            DEFAULT_MAIN_THREAD_STACK_SIZE
        );
    }

    #[test]
    fn thread_patterns() {
        assert!(suggests_threads_or_dynamic_linking("x = clone (f);"));
        assert!(!suggests_threads_or_dynamic_linking("x = myclone(f);"));
        assert!(suggests_threads_or_dynamic_linking("#include  <thread>"));
        assert!(suggests_threads_or_dynamic_linking(
            "void *h = dlopen(p, 0);"
        ));
        assert!(!suggests_threads_or_dynamic_linking("my_dlopen_x(p);"));
        assert!(!suggests_threads_or_dynamic_linking(
            "int main(void) { return 0; }"
        ));
        assert!(suggests_threads_or_dynamic_linking("dlopen"));
    }

    #[test]
    fn thread_slot_values() {
        assert_eq!(parse_thread_slot_declaration(Some("-1"), "f").unwrap(), -1);
        assert_eq!(parse_thread_slot_declaration(Some("007"), "f").unwrap(), 7);
        assert!(parse_thread_slot_declaration(Some("-2"), "f").is_err());
        assert!(parse_thread_slot_declaration(Some("1.5"), "f").is_err());
        assert!(parse_thread_slot_declaration(Some("9007199254740992"), "f").is_err());
        assert!(parse_thread_slot_declaration(None, "f").is_err());
    }

    #[test]
    fn a_file_with_an_unknown_name_is_a_link_input() {
        let parsed = parse_args(&strings(&["main.c", "lib.a", "x.o", "c", "dir.d/file"])).unwrap();
        assert_eq!(parsed.source_files, strings(&["main.c"]));
        assert_eq!(parsed.archive_files, strings(&["lib.a"]));
        assert_eq!(parsed.object_files, strings(&["x.o", "c", "dir.d/file"]));
        for input in ["module.xo", "history.so", "../lib/libz.so.1.3", "x.lo"] {
            let parsed = parse_args(&strings(&["-shared", "-o", "x", input])).unwrap();
            assert_eq!(parsed.object_files, strings(&[input]));
            assert!(needs_linking(&parsed));
        }
    }

    #[test]
    fn a_value_of_an_option_is_not_an_input() {
        for option in ["-Xlinker", "-Xclang", "-mllvm", "-u", "-z", "-T", "-e"] {
            let parsed = parse_args(&strings(&[option, "value"])).unwrap();
            assert!(!needs_linking(&parsed), "{option}");
            assert_eq!(parsed.forwarded_args, strings(&[option, "value"]));
        }
        assert!(!needs_linking(
            &parse_args(&strings(&["--version"])).unwrap()
        ));
    }

    #[test]
    fn dash_x_names_what_the_files_after_it_hold() {
        let sources = |args: &[&str]| parse_args(&strings(args)).unwrap().source_files;
        assert_eq!(sources(&["-x", "c", "-"]), strings(&["-"]));
        assert_eq!(
            sources(&["-xc++", "prog", "-x", "none", "x.o"]),
            strings(&["prog"])
        );
        for (args, assembly) in [
            (&["-x", "assembler-with-cpp", "start"][..], true),
            (&["start.S"], true),
            (&["-x", "ir", "prog"], false),
            (&["prog.ll"], false),
            (&["-x", "c++-header", "all.h"], false),
        ] {
            let parsed = parse_args(&strings(args)).unwrap();
            assert!(
                parsed.source_files.is_empty() && parsed.object_files.is_empty(),
                "{args:?}"
            );
            assert!(needs_linking(&parsed), "{args:?}");
            assert_eq!(parsed.assembly_inputs, assembly, "{args:?}");
        }
    }

    #[test]
    fn a_library_leaves_libc_and_statistics_out_of_a_grouped_linker_option() {
        // ncurses' command for a shared library.
        let link = |extra: &[&str]| {
            let mut args = strings(extra);
            args.push("-Wl,-soname,libncursesw.so.6,-stats,-lc".into());
            filter_args(&args, WasmArch::Wasm32).filtered
        };
        assert!(link(&["-shared"]).contains(&"-Wl,-soname,libncursesw.so.6".to_string()));
        // A program's own request for libc stays.
        assert_eq!(link(&[]), strings(&["-Wl,-lc"]));
    }

    #[test]
    fn short_names_of_the_soname_and_run_path_options_are_understood() {
        // Python joins the name to the letter; `-h` and `-R` are ELF linkers'
        // older spellings of -soname and -rpath.
        let link = |arg: &str| filter_args(&strings(&["-shared", arg]), WasmArch::Wasm32).filtered;
        for arg in ["-Wl,-hlibpython3.15.so.1.0", "-Wl,-h,libpython3.15.so.1.0"] {
            assert_eq!(link(arg)[1], "-Wl,-soname,libpython3.15.so.1.0");
        }
        for arg in ["-Wl,-R/usr/local/lib", "-Wl,-R,/usr/local/lib"] {
            assert_eq!(link(arg)[1], "-Wl,-rpath,/usr/local/lib");
        }
        assert_eq!(link("-Wl,-help")[1], "-Wl,-help");
    }
}
