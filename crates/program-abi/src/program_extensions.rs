//! Explicitly requested, independently versioned program interfaces.
//!
//! These namespaces are not additions to the frozen base ABI's `env` imports.
//! A module import is a required extension declaration: the host must reject
//! unknown versions, names, kinds or signatures before instantiation. Existing
//! base programs request none. Never accept a new interface under an old name.
pub const RESERVED_MODULE_PREFIX: &str = "kandelo.";

pub mod stack_v1 {
    pub const MODULE: &str = "kandelo.stack.v1";
    pub const IMPORT: &str = "__kandelo_stack_capture_v1";
    /// (pointer, capacity:u32, maximum_frames:u32) -> i32. A positive return
    /// is the packet length; errors are negative values and do not set errno.
    pub const MAX_PACKET_BYTES: u32 = 65536;
    pub const MAX_FRAMES: u32 = 128;
    pub const MAX_NAME_BYTES: u32 = 4096;
    pub const MAX_FILE_BYTES: u32 = 16384;
    pub const MAGIC: u32 = u32::from_le_bytes(*b"KSTK");
    pub const VERSION: u16 = 1;
    pub const HEADER_BYTES: u32 = 48;
    pub const FRAME_HEADER_BYTES: u32 = 32;
    pub const FLAG_TRUNCATED: u16 = 1;
    pub const FLAG_MODULE_UNRESOLVED: u16 = 2;
    pub const FRAME_HAS_PC: u32 = 1;
    pub const FRAME_HAS_NAME: u32 = 2;
    pub const FRAME_HAS_SOURCE: u32 = 4;
    pub const FRAME_MODULE_KNOWN: u32 = 8;
    pub const UNKNOWN_FUNCTION: u32 = u32::MAX;
    pub const INVALID_ARGUMENT: i32 = -22;
    pub const INVALID_ADDRESS: i32 = -14;
    pub const BUFFER_TOO_SMALL: i32 = -105;

    /// All unsigned wire constants, also rendered into the host. Offsets are
    /// fixed-width little-endian byte positions.
    pub const WIRE: &[(&str, u32)] = &[
        ("MAX_PACKET_BYTES", MAX_PACKET_BYTES),
        ("MAX_FRAMES", MAX_FRAMES),
        ("MAX_NAME_BYTES", MAX_NAME_BYTES),
        ("MAX_FILE_BYTES", MAX_FILE_BYTES),
        ("MAGIC", MAGIC),
        ("VERSION", VERSION as u32),
        ("HEADER_BYTES", HEADER_BYTES),
        ("FRAME_HEADER_BYTES", FRAME_HEADER_BYTES),
        ("FLAG_TRUNCATED", FLAG_TRUNCATED as u32),
        ("FLAG_MODULE_UNRESOLVED", FLAG_MODULE_UNRESOLVED as u32),
        ("FRAME_HAS_PC", FRAME_HAS_PC),
        ("FRAME_HAS_NAME", FRAME_HAS_NAME),
        ("FRAME_HAS_SOURCE", FRAME_HAS_SOURCE),
        ("FRAME_MODULE_KNOWN", FRAME_MODULE_KNOWN),
        ("UNKNOWN_FUNCTION", UNKNOWN_FUNCTION),
        ("VERSION_OFFSET", 4),
        ("FLAGS_OFFSET", 6),
        ("COUNT_OFFSET", 8),
        ("LENGTH_OFFSET", 12),
        ("MODULE_HASH_OFFSET", 16),
        ("FRAME_FLAGS_OFFSET", 4),
        ("FRAME_PC_OFFSET", 8),
        ("FRAME_LINE_OFFSET", 16),
        ("FRAME_COLUMN_OFFSET", 20),
        ("FRAME_NAME_LENGTH_OFFSET", 24),
        ("FRAME_FILE_LENGTH_OFFSET", 28),
    ];
    pub const ERRORS: &[(&str, i32)] = &[
        ("INVALID_ARGUMENT", INVALID_ARGUMENT),
        ("INVALID_ADDRESS", INVALID_ADDRESS),
        ("BUFFER_TOO_SMALL", BUFFER_TOO_SMALL),
    ];
}

/// Stack capture with inlined functions.
///
/// v2 has v1's signature, limits, errors and packet layout; only the header
/// version and one frame flag differ. A record with `FRAME_INLINED` is a
/// function that was inlined into the next record: the two describe the same
/// engine frame (same function index and PC). Records stay innermost first,
/// so an engine frame with inlined code is its innermost inlined function's
/// record, the outer inlined ones, then the engine frame's own record.
/// `maximum_frames` and `MAX_FRAMES` count records, and an engine frame's
/// records are never split by truncation.
///
/// WHY a new version: v1's meanings are immutable, and a v1 reader treats
/// every record as its own engine frame. v1 stays served unchanged beside v2.
pub mod stack_v2 {
    pub use super::stack_v1::{
        BUFFER_TOO_SMALL, ERRORS, FLAG_MODULE_UNRESOLVED, FLAG_TRUNCATED, FRAME_HAS_NAME,
        FRAME_HAS_PC, FRAME_HAS_SOURCE, FRAME_HEADER_BYTES, FRAME_MODULE_KNOWN, HEADER_BYTES,
        INVALID_ADDRESS, INVALID_ARGUMENT, MAGIC, MAX_FILE_BYTES, MAX_FRAMES, MAX_NAME_BYTES,
        MAX_PACKET_BYTES, UNKNOWN_FUNCTION,
    };
    pub const MODULE: &str = "kandelo.stack.v2";
    pub const IMPORT: &str = "__kandelo_stack_capture_v2";
    pub const VERSION: u16 = 2;
    pub const FRAME_INLINED: u32 = 16;

    /// All unsigned wire constants, also rendered into the host and the Rust
    /// std backend: v1's, with this version and `FRAME_INLINED`.
    pub const WIRE: &[(&str, u32)] = &[
        ("MAX_PACKET_BYTES", MAX_PACKET_BYTES),
        ("MAX_FRAMES", MAX_FRAMES),
        ("MAX_NAME_BYTES", MAX_NAME_BYTES),
        ("MAX_FILE_BYTES", MAX_FILE_BYTES),
        ("MAGIC", MAGIC),
        ("VERSION", VERSION as u32),
        ("HEADER_BYTES", HEADER_BYTES),
        ("FRAME_HEADER_BYTES", FRAME_HEADER_BYTES),
        ("FLAG_TRUNCATED", FLAG_TRUNCATED as u32),
        ("FLAG_MODULE_UNRESOLVED", FLAG_MODULE_UNRESOLVED as u32),
        ("FRAME_HAS_PC", FRAME_HAS_PC),
        ("FRAME_HAS_NAME", FRAME_HAS_NAME),
        ("FRAME_HAS_SOURCE", FRAME_HAS_SOURCE),
        ("FRAME_MODULE_KNOWN", FRAME_MODULE_KNOWN),
        ("FRAME_INLINED", FRAME_INLINED),
        ("UNKNOWN_FUNCTION", UNKNOWN_FUNCTION),
        ("VERSION_OFFSET", 4),
        ("FLAGS_OFFSET", 6),
        ("COUNT_OFFSET", 8),
        ("LENGTH_OFFSET", 12),
        ("MODULE_HASH_OFFSET", 16),
        ("FRAME_FLAGS_OFFSET", 4),
        ("FRAME_PC_OFFSET", 8),
        ("FRAME_LINE_OFFSET", 16),
        ("FRAME_COLUMN_OFFSET", 20),
        ("FRAME_NAME_LENGTH_OFFSET", 24),
        ("FRAME_FILE_LENGTH_OFFSET", 28),
    ];

    #[cfg(test)]
    mod tests {
        /// v2 differs from v1 only in its version and the added flag.
        #[test]
        fn v2_wire_is_v1_with_its_version_and_the_inlined_flag() {
            let (v1, v2) = (super::super::stack_v1::WIRE, super::WIRE);
            let value = |wire: &[(&str, u32)], key: &str| {
                wire.iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| *value)
            };
            assert_eq!(
                (value(v1, "VERSION"), value(v2, "VERSION")),
                (Some(1), Some(2))
            );
            assert_eq!(
                (value(v1, "FRAME_INLINED"), value(v2, "FRAME_INLINED")),
                (None, Some(16))
            );
            let shared = |(name, _): &&(&str, u32)| *name != "VERSION" && *name != "FRAME_INLINED";
            assert!(v1.iter().filter(shared).eq(v2.iter().filter(shared)));
            // The new flag is a bit no v1 frame flag uses.
            let flags = super::FRAME_HAS_PC
                | super::FRAME_HAS_NAME
                | super::FRAME_HAS_SOURCE
                | super::FRAME_MODULE_KNOWN;
            assert_eq!(flags & super::FRAME_INLINED, 0);
            assert!(super::FRAME_INLINED.is_power_of_two());
        }
    }
}

/// The kernel message ring, read the way `klogctl(type, buf, len)` reads it.
///
/// WHY an extension and not a base syscall: musl's `klogctl` issues
/// `SYS_syslog` (304), which the frozen base program surface does not
/// declare, and adding it would change the digest every supported program
/// carries. A program that calls `klogctl` imports this instead, so it is
/// refused on a host that cannot serve it rather than handed a silent answer,
/// and programs that never call it keep their base identity.
pub mod klog_v1 {
    pub const MODULE: &str = "kandelo.klog.v1";
    pub const IMPORT: &str = "__kandelo_klogctl_v1";
    /// (buffer: pointer, capacity: u32, action: i32) -> i32. The arguments are
    /// `klogctl`'s, reordered to the extension family's (pointer, i32, i32)
    /// shape. A non-negative return is `klogctl`'s result; an error is a
    /// negative errno and does not set the caller's `errno`.
    pub const ERRORS: &[(&str, i32)] = &[
        ("INVALID_ARGUMENT", -22),
        ("INVALID_ADDRESS", -14),
        ("PERMISSION_DENIED", -1),
    ];
}

/// GPU contexts, command-stream submission, fence waits, context status and
/// fence export (Rust GPU slice 5, ruling G7).
///
/// WHY an extension: the base program surface is frozen, and a new GPU
/// interface must not change the digest every supported program carries.
/// Only a program that links the GL driver (the SDK's libEGL and
/// libGLESv2) imports this, so it is refused on a host that cannot serve it
/// instead of failing at first use.
///
/// Its first version, `kandelo.kgpu.v1` (`__kandelo_kgpu_v1`, extension
/// request 604), was retired by the Rust GPU switch and is no longer an
/// extension: a program importing it is refused at admission like any
/// unknown version, and request 604 is never reused. v2 is frozen when the
/// Rust GPU branch merges: a later change is a v3, never a new meaning
/// under this name.
pub mod kgpu_v2 {
    pub const MODULE: &str = "kandelo.kgpu.v2";
    pub const IMPORT: &str = "__kandelo_kgpu_v2";
    /// (arg: pointer, size: i32, op: i32) -> i32. `size` must equal the op's
    /// struct size. A non-negative return is the op's result; an error is a
    /// negative errno and does not set the caller's `errno`. Each error's
    /// meaning for the driver is in `docs/program-extensions.md`.
    pub const ERRORS: &[(&str, i32)] = &[
        ("PERMISSION_DENIED", -1),
        ("NOT_FOUND", -2),
        ("INTERRUPTED", -4),
        ("IO_ERROR", -5),
        ("ARGUMENT_LIST_TOO_LONG", -7),
        ("BAD_DESCRIPTOR", -9),
        ("TRY_AGAIN", -11),
        ("NO_MEMORY", -12),
        ("ACCESS_DENIED", -13),
        ("INVALID_ADDRESS", -14),
        ("NO_DEVICE", -19),
        ("INVALID_ARGUMENT", -22),
        ("TOO_MANY_FILES", -24),
        ("NO_SPACE", -28),
        ("TIMED_OUT", -62),
        ("OVERFLOW", -75),
        ("NOT_SUPPORTED", -95),
    ];
}

/// Kernel-owned memory groups: create one, open one, select one for the
/// caller's next exec, inspect one, stop one.
///
/// WHY an extension: memory groups are a Kandelo addition to POSIX, and the
/// base program surface is frozen. Only a program that manages groups (the
/// `kandelo-memgroup` utility, or a launcher of its own) imports this, so it
/// is refused on a host that cannot serve it instead of failing at first
/// use, and every other program keeps its base identity.
///
/// The ops and their records are in `wasm_posix_shared::memgroup`, from
/// which `<kandelo/memgroup.h>` is generated.
pub mod memgroup_v1 {
    pub const MODULE: &str = "kandelo.memgroup.v1";
    pub const IMPORT: &str = "__kandelo_memgroup_v1";
    /// (arg: pointer, size: i32, op: i32) -> i32. `size` must equal the op's
    /// record size. A non-negative return is the op's result (a descriptor
    /// for `CREATE` and `OPEN`, zero otherwise); an error is a negative
    /// errno and does not set the caller's `errno`. Each error's meaning is
    /// in `docs/program-extensions.md`.
    pub const ERRORS: &[(&str, i32)] = &[
        ("PERMISSION_DENIED", -1),
        ("NOT_FOUND", -2),
        ("NO_PROCESS", -3),
        ("BAD_DESCRIPTOR", -9),
        ("TRY_AGAIN", -11),
        ("NO_MEMORY", -12),
        ("ACCESS_DENIED", -13),
        ("INVALID_ADDRESS", -14),
        ("BUSY", -16),
        ("EXISTS", -17),
        ("INVALID_ARGUMENT", -22),
        ("TOO_MANY_FILES", -24),
        ("NOT_SUPPORTED", -95),
    ];
}

/// Host-owned loader entry points accepted for previously linked ABI-56
/// artifacts. New SDK links use the process-owned loader.
pub const ABI56_LOADER_IMPORTS: &[&str] = &[
    "__wasm_dlclose",
    "__wasm_dlerror",
    "__wasm_dlopen",
    "__wasm_dlopen_commit",
    "__wasm_dlopen_main",
    "__wasm_dlopen_next",
    "__wasm_dlopen_prepare",
    "__wasm_dlsym",
];

/// Worker-local mapping transport. No POSIX scopes or handles
/// are part of the transport. The packet fields are fixed-width offsets.
pub mod loader_v1 {
    pub const MODULE: &str = "kandelo.loader.v1";
    pub const IMPORT: &str = "__kandelo_map_module_v1";
    pub const INSPECT: u32 = 1;
    pub const MAP: u32 = 2;
    pub const ADVANCE: u32 = 3;
    pub const RETIRE: u32 = 4;
    /// `[buffer, capacity, 0, 0]`: copy the reason the host refused this
    /// Worker's last MAP or ADVANCE into `buffer` (NUL-terminated,
    /// truncated to `capacity`) and clear it. Returns the copied length,
    /// or zero when no refusal is pending. Additive within ABI 56: libc
    /// keeps its generic message when an older host answers -EINVAL.
    pub const REASON: u32 = 5;
    /// `[module, 0, 0, 0]`: write the calling thread's thread-local block
    /// base for the mapped module into field 1 and return zero, or
    /// -ENOENT when this thread has no block for it. dlsym of a
    /// thread-local symbol adds the symbol's offset to it. Additive
    /// within ABI 56.
    pub const TLS_BASE: u32 = 6;
    /// The most import rows, or needed libraries, one library may have: the
    /// WebAssembly JavaScript API's limit on a module's imports. An older
    /// libc refuses more than 8192.
    pub const MAX_IMPORTS: u32 = 1_000_000;
    /// The largest library file: the WebAssembly JavaScript API's limit on a
    /// module's size. An older libc refuses more than 64 MiB.
    pub const MAX_LIBRARY_BYTES: u32 = 1 << 30;
    pub const BIND_DIRECT: u32 = 1;
    pub const BIND_FUNCTION_POINTER: u32 = 2;
    pub const BIND_DATA: u32 = 3;
    pub const BIND_WEAK: u32 = 0x80;
    /// `env` functions of a side module that its activation supplies
    /// rather than the program: fork instrumentation's `fork` entry and
    /// its runtime (`ACTIVATION_FUNCTION_PREFIX`).
    pub const ACTIVATION_FUNCTIONS: &[&str] = &["fork"];
    pub const ACTIVATION_FUNCTION_PREFIX: &str = "__wpk_fork_";
    /// The export of a program's loader (libc/glue/dlopen.c) that supplies a
    /// side module's `fork` in a program without the fork entry: it fails with
    /// `ENOSYS`. Hosts refuse the module in a program without this export.
    pub const FORK_STAND_IN: &str = "__kandelo_fork_unavailable";
    /// `GOT.mem` addresses the loader supplies itself: a module's own DSO
    /// handle (C++ `__cxa_atexit` registrations name it), which is the
    /// module's memory base, never a program symbol.
    pub const LOADER_DATA: &[&str] = &["__dso_handle"];
    /// `env` imports the loader takes from the program's own exports, not
    /// through a binding row: the SDK's shadow-stack guard
    /// (crates/stack-check), which adds them to every side module that
    /// adjusts its shadow stack. Every SDK executable exports them
    /// (kandelo-cc's link flags), and each thread's own instance supplies
    /// its own stack window. WHY not binding rows: the program's dynamic
    /// symbol index (sdk/lld patch) leaves `__kandelo_` names out as
    /// private platform hooks and lists no globals, so a row for
    /// `__kandelo_stack_overflow` never resolved and every guarded side
    /// module failed to load ("unresolved side module binding").
    pub const PROGRAM_EXPORTS: &[&str] =
        &["__kandelo_stack_overflow", "__stack_base", "__stack_check_suspend", "__stack_limit"];

    /// How the loader binds a side module's import from the program that
    /// maps it: the binding row INSPECT answers, or `None` when the
    /// loader, the activation or the engine supplies it (memory, table,
    /// `__memory_base`, ...) or the loader takes it from the program's
    /// exports (`PROGRAM_EXPORTS`). The one definition of which imports a
    /// program must provide: the host's INSPECT reads the same constants
    /// (generated into `host/src/generated/program-extensions.ts`), and
    /// the build's export check (`xtask side-module-imports`) calls this.
    pub fn program_binding(module: &str, name: &str, function: bool, global: bool) -> Option<u32> {
        match module {
            "env" if function
                && !ACTIVATION_FUNCTIONS.contains(&name)
                && !name.starts_with(ACTIVATION_FUNCTION_PREFIX)
                && !PROGRAM_EXPORTS.contains(&name) => Some(BIND_DIRECT),
            "GOT.func" if global => Some(BIND_FUNCTION_POINTER),
            "GOT.mem" if global && !LOADER_DATA.contains(&name) => Some(BIND_DATA),
            _ => None,
        }
    }
    pub const WIRE: &[(&str, u32)] = &[
        ("INSPECT", INSPECT),
        ("MAP", MAP),
        ("ADVANCE", ADVANCE),
        ("RETIRE", RETIRE),
        ("REASON", REASON),
        ("TLS_BASE", TLS_BASE),
        ("MAX_IMPORTS", MAX_IMPORTS),
        ("MAX_LIBRARY_BYTES", MAX_LIBRARY_BYTES),
        ("BIND_DIRECT", BIND_DIRECT),
        ("BIND_FUNCTION_POINTER", BIND_FUNCTION_POINTER),
        ("BIND_DATA", BIND_DATA),
        ("BIND_WEAK", BIND_WEAK),
    ];
}

/// Worker-local mapping transport, version 2: v1's signature, actions,
/// request words and binding kinds, with three differences.
///
/// 1. An executable's dynamic symbols are reached only through its
///    dynamic symbol index. A v2 executable is linked with
///    `--kandelo-table-bound-dynsym` (sdk/lld), so a symbol with an index
///    row is not also a Wasm export, and the host binds an import the
///    executable provides to the function in the row's table slot. It
///    never looks an executable symbol up by export name.
/// 2. INSPECT rows name their import module: the kind word, then the
///    module (`u32` length plus one, bytes, NUL), then the name in the
///    same form. Rows cover v1's `env` and `GOT.*` imports plus function
///    imports from any other module that is not a `kandelo.` extension
///    ([`program_binding`]).
/// 3. A library's dynamic symbol index may declare the import modules it
///    provides (`INDEX_MAGIC_V2`, `--kandelo-provide-import-module` in
///    sdk/lld). Libc resolves a row from a module other than `env` only
///    against libraries that declare it.
///
/// WHY a new version: v1's meanings are immutable, and a host that binds
/// v1 executable symbols by export name cannot load a table-bound
/// executable's side modules. v1 stays served unchanged beside v2 for
/// existing artifacts. Removal condition for v1: no supported package
/// artifact imports `kandelo.loader.v1`.
pub mod loader_v2 {
    pub use super::loader_v1::{
        ACTIVATION_FUNCTIONS, ACTIVATION_FUNCTION_PREFIX, ADVANCE, BIND_DATA, BIND_DIRECT,
        BIND_FUNCTION_POINTER, BIND_WEAK, FORK_STAND_IN, INSPECT, LOADER_DATA, MAP, MAX_IMPORTS,
        MAX_LIBRARY_BYTES, PROGRAM_EXPORTS, REASON, RETIRE, TLS_BASE,
    };
    pub const MODULE: &str = "kandelo.loader.v2";
    pub const IMPORT: &str = "__kandelo_map_module_v2";

    /// The dynamic symbol index wasm-ld writes (sdk/lld) and libc reads
    /// (libc/glue/dynsym.c): a 16-byte header of four little-endian words
    /// (magic, total size, row count, a fourth word), then 16-byte rows
    /// sorted by name (name offset, kind, 64-bit value), then the names.
    /// `INDEX_MAGIC_V1` indexes have a zero fourth word.
    pub const INDEX_MAGIC_V1: u32 = u32::from_le_bytes(*b"KDS1");
    /// An index whose fourth word is the byte offset of the provided import
    /// module list: a `u32` count, then that many NUL-terminated module
    /// names. wasm-ld writes it only for a link given
    /// `--kandelo-provide-import-module`, so a v1 libc keeps reading every
    /// other library.
    pub const INDEX_MAGIC_V2: u32 = u32::from_le_bytes(*b"KDS2");
    pub const INDEX_HEADER_BYTES: u32 = 16;
    pub const INDEX_ROW_BYTES: u32 = 16;
    pub const INDEX_PROVIDED_MODULES_OFFSET: u32 = 12;

    /// The import module of a side module's ordinary program symbols.
    pub const PROGRAM_MODULE: &str = "env";
    /// The prefix of wasm-ld's relocation modules (`GOT.func`, `GOT.mem`).
    pub const RELOCATION_MODULE_PREFIX: &str = "GOT.";

    /// Whether `module` is one a library can declare it provides: not
    /// `env`, not a `GOT.` relocation module and not a `kandelo.`
    /// extension, which the host supplies itself.
    pub fn is_provided_module(module: &str) -> bool {
        module != PROGRAM_MODULE
            && !module.starts_with(RELOCATION_MODULE_PREFIX)
            && !module.starts_with(super::RESERVED_MODULE_PREFIX)
    }

    /// v1's rule ([`super::loader_v1::program_binding`]), plus a direct
    /// binding for every function import from a provided module
    /// ([`is_provided_module`]), such as N-API's `napi`. The one
    /// definition of which imports a v2 program or library must provide:
    /// INSPECT (`wasm_artifact::library`) and the build's export check
    /// (`xtask side-module-imports`) call this.
    pub fn program_binding(module: &str, name: &str, function: bool, global: bool) -> Option<u32> {
        if function && is_provided_module(module) {
            return Some(BIND_DIRECT);
        }
        super::loader_v1::program_binding(module, name, function, global)
    }

    pub const WIRE: &[(&str, u32)] = &[
        ("INSPECT", INSPECT),
        ("MAP", MAP),
        ("ADVANCE", ADVANCE),
        ("RETIRE", RETIRE),
        ("REASON", REASON),
        ("TLS_BASE", TLS_BASE),
        ("MAX_IMPORTS", MAX_IMPORTS),
        ("MAX_LIBRARY_BYTES", MAX_LIBRARY_BYTES),
        ("BIND_DIRECT", BIND_DIRECT),
        ("BIND_FUNCTION_POINTER", BIND_FUNCTION_POINTER),
        ("BIND_DATA", BIND_DATA),
        ("BIND_WEAK", BIND_WEAK),
        ("INDEX_MAGIC_V1", INDEX_MAGIC_V1),
        ("INDEX_MAGIC_V2", INDEX_MAGIC_V2),
        ("INDEX_HEADER_BYTES", INDEX_HEADER_BYTES),
        ("INDEX_ROW_BYTES", INDEX_ROW_BYTES),
        ("INDEX_PROVIDED_MODULES_OFFSET", INDEX_PROVIDED_MODULES_OFFSET),
    ];

    #[cfg(test)]
    mod tests {
        use super::*;

        /// v2 keeps v1's transport words and adds only the index constants.
        #[test]
        fn v2_wire_is_v1_with_the_index_format() {
            let v1 = super::super::loader_v1::WIRE;
            assert!(v1.iter().all(|entry| WIRE.contains(entry)));
            for (name, _) in WIRE.iter().filter(|entry| !v1.contains(entry)) {
                assert!(name.starts_with("INDEX_"), "{name}");
            }
        }

        /// v2 binds what v1 binds, and function imports from any module
        /// other than `env`, `GOT.*` and the `kandelo.` extensions.
        #[test]
        fn v2_binds_v1_rows_and_provided_module_functions() {
            use super::super::loader_v1;
            for (module, name, function, global) in [
                ("env", "calloc", true, false),
                ("env", "fork", true, false),
                ("env", "__wpk_fork_frame_commit", true, false),
                ("env", "__kandelo_stack_overflow", true, false),
                ("env", "__memory_base", false, true),
                ("GOT.func", "free", false, true),
                ("GOT.mem", "stderr", false, true),
                ("GOT.mem", "__dso_handle", false, true),
            ] {
                assert_eq!(
                    program_binding(module, name, function, global),
                    loader_v1::program_binding(module, name, function, global),
                    "{module}.{name}"
                );
            }
            assert_eq!(program_binding("napi", "napi_create_function", true, false), Some(BIND_DIRECT));
            assert_eq!(loader_v1::program_binding("napi", "napi_create_function", true, false), None);
            // Only functions: a provider module's global or memory has no row.
            assert_eq!(program_binding("napi", "value", false, true), None);
            // The host supplies the extensions and the relocation modules.
            assert_eq!(program_binding(super::MODULE, super::IMPORT, true, false), None);
            assert_eq!(program_binding("kandelo.stack.v2", "__kandelo_stack_capture_v2", true, false), None);
            assert_eq!(program_binding("GOT.other", "f", true, false), None);
            assert!(!is_provided_module("env") && !is_provided_module("GOT.func"));
            assert!(is_provided_module("napi") && is_provided_module("wasi_snapshot_preview1"));
        }
    }
}

/// Version 2, plus libraries the host already compiled.
///
/// A library file has a version: `fcntl(fd, F_KANDELO_FILE_VERSION)`
/// answers the kernel's name for the exact content of an open file. The
/// host keeps one compiled module per version and gives it to every
/// program, so libc asks for the version before it reads the file. A host
/// may hold no module for any version; the caller then reads the file and
/// uses INSPECT and MAP.
///
/// ADVANCE takes a flag in field 1. With `DEFER_CONSTRUCTORS` it finishes
/// without the module's constructors, which the caller runs as ordinary guest
/// code. So every library of a program can be bound before any library code
/// runs, and a constructor may start threads and fork. A binding to a side module's
/// function goes through that module's table slot, as a binding to the
/// executable's does since version 2, so a library need not export the
/// functions it offers.
pub mod loader_v3 {
    pub use super::loader_v2::{
        ADVANCE, INDEX_HEADER_BYTES, INDEX_MAGIC_V1, INDEX_MAGIC_V2, INDEX_PROVIDED_MODULES_OFFSET,
        INDEX_ROW_BYTES, INSPECT, MAP, PROGRAM_MODULE, REASON, RELOCATION_MODULE_PREFIX, RETIRE,
        TLS_BASE, is_provided_module, program_binding,
    };
    pub const MODULE: &str = "kandelo.loader.v3";
    pub const IMPORT: &str = "__kandelo_map_module_v3";
    /// `[version, buffer, capacity, 0]`: answer INSPECT's metadata for the
    /// module of `version`. Returns its byte count and fills the buffer when
    /// it fits, or `-ENOENT` when the host holds no such module.
    pub const INSPECT_VERSION: u32 = 7;
    /// `[version, 0, record, table high water]`: MAP the module of `version`.
    pub const MAP_VERSION: u32 = 8;
    /// `[version, path, path length, 0]`: the bytes last inspected are the
    /// content `version` names of the file at the absolute `path`, so the
    /// host may give their module to other programs. libc calls it when the
    /// version did not change while it read the file. The host checks the
    /// claim against the file and ignores a wrong one.
    pub const NAME_VERSION: u32 = 9;

    /// ADVANCE's field 1: the caller runs the module's constructors itself.
    /// They have a row in its symbol index (`CONSTRUCTORS`). The mapping then
    /// finishes before any code of the module runs.
    pub const DEFER_CONSTRUCTORS: u32 = 1;
    /// The index row of a module's constructors.
    pub const CONSTRUCTORS: &str = "__wasm_call_ctors";

    /// Where libc looks for a library by name after `LD_LIBRARY_PATH` and
    /// the program's run path. The kernel finds the libraries to compile
    /// before a program starts by the same list.
    pub const LIBRARY_PATH: &str = "/lib:/usr/local/lib:/usr/lib";

    /// The constants version 3 adds to [`super::loader_v2::WIRE`].
    pub const ADDED_WIRE: &[(&str, u32)] = &[
        ("INSPECT_VERSION", INSPECT_VERSION),
        ("MAP_VERSION", MAP_VERSION),
        ("NAME_VERSION", NAME_VERSION),
        ("DEFER_CONSTRUCTORS", DEFER_CONSTRUCTORS),
    ];
}

/// The process-owned loaders' mapping imports, newest first. A program
/// imports exactly one (`wasm_artifact::program_extensions` refuses one
/// that mixes them). Code that detects a program able to map modules by
/// its import names reads this list, so a new loader version is never
/// missed by one of them.
pub const PROCESS_LOADER_IMPORTS: &[(&str, &str)] = &[
    (loader_v3::MODULE, loader_v3::IMPORT),
    (loader_v2::MODULE, loader_v2::IMPORT),
    (loader_v1::MODULE, loader_v1::IMPORT),
];

/// Whether an import is a process-owned loader's mapping import, of any
/// version ([`PROCESS_LOADER_IMPORTS`]).
pub fn is_process_loader_import(module: &str, name: &str) -> bool {
    PROCESS_LOADER_IMPORTS
        .iter()
        .any(|(candidate_module, candidate_name)| *candidate_module == module && *candidate_name == name)
}

/// Try a cached result for an ordinary memory32 stat-family request.
///
/// `(path: pointer, output: i32, request: i32) -> i32`. The low bits of
/// request encode the base syscall number, and the remaining bits encode
/// fstatat flags. Only AT_FDCWD can use this interface. One means the
/// existing guest stat record was written, zero means take the ordinary
/// syscall path and the output is untouched.
pub mod stat_cache_v1 {
    pub const MODULE: &str = "kandelo.stat-cache.v1";
    pub const IMPORT: &str = "__kandelo_stat_cache_v1";
    pub const SYSCALL_BITS: u32 = 8;
    pub const SYSCALL_MASK: u32 = (1 << SYSCALL_BITS) - 1;
    pub const FLAGS_MAX: u32 = u32::MAX >> SYSCALL_BITS;
    pub const WIRE: &[(&str, u32)] = &[
        ("SYSCALL_BITS", SYSCALL_BITS),
        ("SYSCALL_MASK", SYSCALL_MASK),
        ("FLAGS_MAX", FLAGS_MAX),
    ];
}

/// Deliver the request a program wrote into its syscall channel.
///
/// `(channel: pointer, flags: i32, reserved: i32) -> i32`. The program fills
/// in its channel as for any request (number, arguments, request flags and
/// any record) and calls the import; on 0 the channel holds the result,
/// exactly as when the program had published `PENDING` and waited itself.
/// How the request reached the kernel (the Worker's in-thread kernel or the
/// kernel Worker) is the host's decision, not the program's. Version 1
/// defines no flags; nonzero `flags` or `reserved` answers
/// `INVALID_ARGUMENT` without touching the channel. The import never returns
/// when the host retires the calling thread. The host's implementation
/// never calls back into the program, so the call is a leaf for fork
/// instrumentation. See docs/program-extensions.md.
pub mod syscall_submit_v1 {
    pub const MODULE: &str = "kandelo.syscall-submit.v1";
    pub const IMPORT: &str = "__kandelo_syscall_submit_v1";
    pub const INVALID_ARGUMENT: i32 = -22;
    pub const ERRORS: &[(&str, i32)] = &[("INVALID_ARGUMENT", INVALID_ARGUMENT)];
}

/// Version 1's interface, with the kernel owning SA_RESTART and the
/// handler's signal mask.
///
/// Same signature and flags as version 1. A program that imports version 2
/// ends each caught handler with `rt_sigreturn(ending, nr, a1, a2,
/// a4_nonzero)`:
///
/// - `SIGRETURN_RETURNED`: the handler returned at the end of a call that
///   did not complete with `EINTR`. The kernel restores the pre-handler
///   signal mask.
/// - `SIGRETURN_INTERRUPTED`: the handler returned, and the call it
///   interrupted completed with `EINTR`. The remaining arguments describe
///   that call: its number, first and second arguments, and whether its
///   fourth argument was nonzero. The kernel restores the mask and returns
///   `SIGRETURN_RESTART` when `SA_RESTART` applies to the call; the program
///   then submits the same request again, after its own cancellation
///   checks. A restarted `ppoll` is submitted with the time it has left.
/// - `SIGRETURN_ABANDONED`: the handler left by longjmp, siglongjmp or an
///   exception. The handler's mask stays in place, as when such an exit
///   skips sigreturn on other Unix systems.
///
/// `SIGRETURN_V1` (zero) is version 1's rt_sigreturn, after which the
/// program decides restart and restores the mask with `sigprocmask`. The
/// kernel tells the two apart by this argument alone. See
/// docs/program-extensions.md.
pub mod syscall_submit_v2 {
    pub const MODULE: &str = "kandelo.syscall-submit.v2";
    pub const IMPORT: &str = "__kandelo_syscall_submit_v2";
    pub const INVALID_ARGUMENT: i32 = super::syscall_submit_v1::INVALID_ARGUMENT;
    pub const ERRORS: &[(&str, i32)] = &[("INVALID_ARGUMENT", INVALID_ARGUMENT)];
    pub const SIGRETURN_V1: u32 = 0;
    pub const SIGRETURN_RETURNED: u32 = 1;
    pub const SIGRETURN_ABANDONED: u32 = 2;
    pub const SIGRETURN_INTERRUPTED: u32 = 3;
    /// `rt_sigreturn`'s result when the interrupted call runs again.
    pub const SIGRETURN_RESTART: u32 = 1;
    pub const WIRE: &[(&str, u32)] = &[
        ("SIGRETURN_RETURNED", SIGRETURN_RETURNED),
        ("SIGRETURN_ABANDONED", SIGRETURN_ABANDONED),
        ("SIGRETURN_INTERRUPTED", SIGRETURN_INTERRUPTED),
        ("SIGRETURN_RESTART", SIGRETURN_RESTART),
    ];
}

/// A program that polls for signals while it computes (`crates/signal-polls`),
/// so that it receives one without a system call of its own.
///
/// Each thread's *poll word* follows its channel, at `WORD_OFFSET`. It holds
/// the channel's address, or zero if the kernel has something for the thread:
/// a signal, a stop, or that the thread is to leave. A poll that finds zero
/// calls the program's export `POLL`, which stores the address again and then
/// makes a system call. The call is where the thread hears what there is.
/// Zero may come without a reason, and the program must go on after it.
///
/// Importing `DECLARATION` says all this of the program, so that the kernel clears
/// the word. Nothing calls it.
///
/// WHY an extension: a program built before it has loops without polls, and
/// the kernel then need not look for a thread to tell.
pub mod signal_poll_v1 {
    pub const MODULE: &str = "kandelo.signal-poll.v1";
    /// `() -> ()`.
    pub const DECLARATION: &str = "__kandelo_signal_poll_v1";
    pub const FUNCTIONS: &[(&str, &[u8], &[u8])] = &[(DECLARATION, &[], &[])];
    /// `() -> ()`.
    pub const POLL: &str = "__kandelo_signal_poll";
    /// A 64-bit integer, of which a memory32 program reads the low half.
    pub const WORD_OFFSET: usize = 65616;

    /// The declared signature of one function of this interface.
    pub fn function(name: &str) -> Option<(&'static [u8], &'static [u8])> {
        (name == DECLARATION).then_some((&[], &[]))
    }
}

/// Negotiates ordinary channel requests for process-shared POSIX objects.
pub mod psync_v1 {
    pub const MODULE: &str = "kandelo.psync.v1";
    pub const IMPORT: &str = "__kandelo_psync_v1";
    pub const MAGIC: u32 = u32::from_le_bytes(*b"KSYN");
    pub const VERSION: u32 = 1;
    pub const PACKET_BYTES: u32 = 12;
    pub const MAGIC_OFFSET: u32 = 0;
    pub const VERSION_OFFSET: u32 = 4;
    pub const REQUEST_OFFSET: u32 = 8;
    pub const WIRE: &[(&str, u32)] = &[
        ("MAGIC", MAGIC),
        ("VERSION", VERSION),
        ("PACKET_BYTES", PACKET_BYTES),
        ("MAGIC_OFFSET", MAGIC_OFFSET),
        ("VERSION_OFFSET", VERSION_OFFSET),
        ("REQUEST_OFFSET", REQUEST_OFFSET),
    ];
    pub const ERRORS: &[(&str, i32)] = &[
        ("INVALID_ARGUMENT", -22),
        ("INVALID_ADDRESS", -14),
        ("BUFFER_TOO_SMALL", -105),
    ];
    pub const SEM_INIT: u32 = 1;
    pub const SEM_DESTROY: u32 = 2;
    pub const SEM_WAIT: u32 = 3;
    pub const SEM_TRYWAIT: u32 = 4;
    pub const SEM_TIMEDWAIT: u32 = 5;
    pub const SEM_POST: u32 = 6;
    pub const SEM_GETVALUE: u32 = 7;
    pub const MUTEX_INIT: u32 = 0x10;
    pub const MUTEX_DESTROY: u32 = 0x11;
    pub const MUTEX_LOCK: u32 = 0x12;
    pub const MUTEX_TRYLOCK: u32 = 0x13;
    pub const MUTEX_UNLOCK: u32 = 0x14;
    pub const MUTEX_CONSISTENT: u32 = 0x15;
    pub const COND_INIT: u32 = 0x20;
    pub const COND_DESTROY: u32 = 0x21;
    pub const COND_WAIT: u32 = 0x22;
    pub const COND_SIGNAL: u32 = 0x23;
    pub const COND_BROADCAST: u32 = 0x24;
    pub const COND_SEQUENCE: u32 = 0x25;
    pub const COND_WAIT_PRIVATE: u32 = 0x26;
    pub const RWLOCK_INIT: u32 = 0x30;
    pub const RWLOCK_DESTROY: u32 = 0x31;
    pub const RWLOCK_RDLOCK: u32 = 0x32;
    pub const RWLOCK_TRYRDLOCK: u32 = 0x33;
    pub const RWLOCK_WRLOCK: u32 = 0x34;
    pub const RWLOCK_TRYWRLOCK: u32 = 0x35;
    pub const RWLOCK_UNLOCK: u32 = 0x36;
    pub const BARRIER_INIT: u32 = 0x40;
    pub const BARRIER_DESTROY: u32 = 0x41;
    pub const BARRIER_WAIT: u32 = 0x42;
    pub const SPIN_INIT: u32 = 0x50;
    pub const SPIN_DESTROY: u32 = 0x51;
    pub const SPIN_LOCK: u32 = 0x52;
    pub const SPIN_TRYLOCK: u32 = 0x53;
    pub const SPIN_UNLOCK: u32 = 0x54;
    pub const MUTEX_TYPE_NORMAL: u32 = 0;
    pub const MUTEX_TYPE_RECURSIVE: u32 = 1;
    pub const MUTEX_TYPE_ERRORCHECK: u32 = 2;
    pub const MUTEX_ATTR_ROBUST: u32 = 4;
    pub const COND_WAIT_BYTES: u32 = 24;
    pub const COND_WAIT_MUTEX_OFFSET: u32 = 0;
    pub const COND_WAIT_MUTEX_ATTR_OFFSET: u32 = 8;
    pub const COND_WAIT_DEADLINE_OFFSET: u32 = 16;
    pub const COND_SEQUENCE_BYTES: u32 = 8;
    pub const COND_WAIT_PRIVATE_BYTES: u32 = 16;
    pub const COND_WAIT_PRIVATE_SEQUENCE_OFFSET: u32 = 0;
    pub const COND_WAIT_PRIVATE_DEADLINE_OFFSET: u32 = 8;
    pub const BARRIER_SERIAL: u32 = 1;
    pub const ERRNO_EOWNERDEAD: u32 = 130;
    pub const ERRNO_ENOTRECOVERABLE: u32 = 131;
    pub const COND_USE_ATTRIBUTE_CLOCK: u32 = u32::MAX;
    pub const PTHREAD_FIELDS: &[(&str, u32)] = &[
        ("MUTEX_TYPE_NORMAL", MUTEX_TYPE_NORMAL),
        ("MUTEX_TYPE_RECURSIVE", MUTEX_TYPE_RECURSIVE),
        ("MUTEX_TYPE_ERRORCHECK", MUTEX_TYPE_ERRORCHECK),
        ("MUTEX_ATTR_ROBUST", MUTEX_ATTR_ROBUST),
        ("COND_WAIT_BYTES", COND_WAIT_BYTES),
        ("COND_WAIT_MUTEX_OFFSET", COND_WAIT_MUTEX_OFFSET),
        ("COND_WAIT_MUTEX_ATTR_OFFSET", COND_WAIT_MUTEX_ATTR_OFFSET),
        ("COND_WAIT_DEADLINE_OFFSET", COND_WAIT_DEADLINE_OFFSET),
        ("COND_SEQUENCE_BYTES", COND_SEQUENCE_BYTES),
        ("COND_WAIT_PRIVATE_BYTES", COND_WAIT_PRIVATE_BYTES),
        ("COND_WAIT_PRIVATE_SEQUENCE_OFFSET", COND_WAIT_PRIVATE_SEQUENCE_OFFSET),
        ("COND_WAIT_PRIVATE_DEADLINE_OFFSET", COND_WAIT_PRIVATE_DEADLINE_OFFSET),
        ("BARRIER_SERIAL", BARRIER_SERIAL),
        ("ERRNO_EOWNERDEAD", ERRNO_EOWNERDEAD),
        ("ERRNO_ENOTRECOVERABLE", ERRNO_ENOTRECOVERABLE),
        ("COND_USE_ATTRIBUTE_CLOCK", COND_USE_ATTRIBUTE_CLOCK),
    ];
    pub const OPERATIONS: &[(&str, u32)] = &[
        ("SEM_INIT", SEM_INIT),
        ("SEM_DESTROY", SEM_DESTROY),
        ("SEM_WAIT", SEM_WAIT),
        ("SEM_TRYWAIT", SEM_TRYWAIT),
        ("SEM_TIMEDWAIT", SEM_TIMEDWAIT),
        ("SEM_POST", SEM_POST),
        ("SEM_GETVALUE", SEM_GETVALUE),
        ("MUTEX_INIT", MUTEX_INIT),
        ("MUTEX_DESTROY", MUTEX_DESTROY),
        ("MUTEX_LOCK", MUTEX_LOCK),
        ("MUTEX_TRYLOCK", MUTEX_TRYLOCK),
        ("MUTEX_UNLOCK", MUTEX_UNLOCK),
        ("MUTEX_CONSISTENT", MUTEX_CONSISTENT),
        ("COND_INIT", COND_INIT),
        ("COND_DESTROY", COND_DESTROY),
        ("COND_WAIT", COND_WAIT),
        ("COND_SIGNAL", COND_SIGNAL),
        ("COND_BROADCAST", COND_BROADCAST),
        ("COND_SEQUENCE", COND_SEQUENCE),
        ("COND_WAIT_PRIVATE", COND_WAIT_PRIVATE),
        ("RWLOCK_INIT", RWLOCK_INIT),
        ("RWLOCK_DESTROY", RWLOCK_DESTROY),
        ("RWLOCK_RDLOCK", RWLOCK_RDLOCK),
        ("RWLOCK_TRYRDLOCK", RWLOCK_TRYRDLOCK),
        ("RWLOCK_WRLOCK", RWLOCK_WRLOCK),
        ("RWLOCK_TRYWRLOCK", RWLOCK_TRYWRLOCK),
        ("RWLOCK_UNLOCK", RWLOCK_UNLOCK),
        ("BARRIER_INIT", BARRIER_INIT),
        ("BARRIER_DESTROY", BARRIER_DESTROY),
        ("BARRIER_WAIT", BARRIER_WAIT),
        ("SPIN_INIT", SPIN_INIT),
        ("SPIN_DESTROY", SPIN_DESTROY),
        ("SPIN_LOCK", SPIN_LOCK),
        ("SPIN_TRYLOCK", SPIN_TRYLOCK),
        ("SPIN_UNLOCK", SPIN_UNLOCK),
    ];
    pub const SEMAPHORE_REQUEST_ARGS: &[&str] = &[
        "opcode:u32", "object:pointer", "initial_value:u32", "clock_id:i32",
        "absolute_deadline:timespec_pointer", "reserved:zero",
    ];
    pub const PTHREAD_REQUEST_ARGS: &[&str] = &[
        "opcode:u32", "object:pointer", "attributes:u32", "clock_id:u32",
        "payload:pointer", "reserved:zero",
    ];
    pub const PTHREAD_OPERATION_ERRORS: &[(&str, &[&str])] = &[
        ("MUTEX_INIT", &["EBUSY"]),
        ("MUTEX_DESTROY", &["EBUSY"]),
        ("MUTEX_LOCK", &["EDEADLK", "EAGAIN", "ETIMEDOUT", "EOWNERDEAD", "ENOTRECOVERABLE"]),
        ("MUTEX_TRYLOCK", &["EBUSY", "EAGAIN", "EOWNERDEAD", "ENOTRECOVERABLE"]),
        ("MUTEX_UNLOCK", &["EPERM"]),
        ("MUTEX_CONSISTENT", &["EPERM"]),
        ("COND_INIT", &["EBUSY"]),
        ("COND_DESTROY", &["EBUSY"]),
        ("COND_WAIT", &["EPERM", "ETIMEDOUT", "EOWNERDEAD", "ENOTRECOVERABLE"]),
        ("COND_SIGNAL", &[]),
        ("COND_BROADCAST", &[]),
        ("COND_SEQUENCE", &[]),
        ("COND_WAIT_PRIVATE", &["EINTR", "ETIMEDOUT"]),
        ("RWLOCK_INIT", &["EBUSY"]),
        ("RWLOCK_DESTROY", &["EBUSY"]),
        ("RWLOCK_RDLOCK", &["EAGAIN", "ETIMEDOUT"]),
        ("RWLOCK_TRYRDLOCK", &["EBUSY", "EAGAIN"]),
        ("RWLOCK_WRLOCK", &["ETIMEDOUT"]),
        ("RWLOCK_TRYWRLOCK", &["EBUSY"]),
        ("RWLOCK_UNLOCK", &["EPERM"]),
        ("BARRIER_INIT", &["EBUSY"]),
        ("BARRIER_DESTROY", &["EBUSY"]),
        ("BARRIER_WAIT", &[]),
        ("SPIN_INIT", &["EBUSY"]),
        ("SPIN_DESTROY", &["EBUSY"]),
        ("SPIN_LOCK", &[]),
        ("SPIN_TRYLOCK", &["EBUSY"]),
        ("SPIN_UNLOCK", &["EPERM"]),
    ];
    /// Request errors are negative values from the base ABI errno table.
    pub const REQUEST_COMMON_ERRORS: &[&str] = &["EINVAL", "EFAULT", "ENOMEM", "ENOSYS"];
    pub const SEMAPHORE_OPERATION_ERRORS: &[(&str, &[&str])] = &[
        ("SEM_INIT", &["EBUSY"]),
        ("SEM_DESTROY", &["EBUSY"]),
        ("SEM_WAIT", &["EINTR"]),
        ("SEM_TRYWAIT", &["EAGAIN"]),
        ("SEM_TIMEDWAIT", &["EINTR", "ETIMEDOUT"]),
        ("SEM_POST", &["EOVERFLOW"]),
        ("SEM_GETVALUE", &[]),
    ];
}

/// The grouped SDK delegates private frame allocation to the actual kernel.
/// This required namespace is independent of both the base ABI and the physical
/// memory layout namespace; no ordinary executable requests it.
pub mod memory_group_growth_v1 {
    pub const MODULE: &str = "kandelo.memory-group-growth.v1";
    pub const IMPORT: &str = "__kandelo_memory_group_grow_v1";
    pub const VERSION: u32 = 1;
}

/// Report a synchronous fault without requiring space on the faulting stack.
pub mod stack_fault_v1 {
    pub const MODULE: &str = "kandelo.stack-fault.v1";
    pub const IMPORT: &str = "__kandelo_stack_fault_v1";
}

/// Fork-continuation tables owned without table imports.
///
/// WHY: an imported table takes the lowest table indices, which moves the
/// program's own function table from index 0. Some engines compile
/// `call_indirect` through a nonzero table much more slowly (Chromium's
/// baseline tier), so every C function-pointer call paid for the two
/// ABI-56 fork tables, `env.__wpk_fork_resume_table` and
/// `env.__wpk_fork_ref_gc_transit`. A module importing this interface
/// defines and exports its own resume table instead, and reaches the
/// host-owned Wasm-GC transit slots through function imports, which do not
/// shift table indices. Programs built before it keep the `env` tables.
pub mod fork_tables_v1 {
    pub const MODULE: &str = "kandelo.fork-tables.v1";
    /// `(type_diagnostic: i32) -> i32`. The process-wide resume slot of the
    /// next replay frame, or 0 when none is selected. The slot indexes the
    /// caller's own exported [`RESUME_TABLE_EXPORT`], which the host keeps
    /// identical to every other activation's resume table.
    pub const RESUME_PEEK: &str = "__kandelo_fork_resume_peek_v1";
    /// `(slot: i32) -> anyref`. Read one transaction-local Wasm-GC transit slot.
    pub const GC_TRANSIT_GET: &str = "__kandelo_fork_gc_transit_get_v1";
    /// `(slot: i32, value: anyref) -> ()`. Write one transit slot.
    pub const GC_TRANSIT_SET: &str = "__kandelo_fork_gc_transit_set_v1";
    /// A module importing [`RESUME_PEEK`] exports a nullable funcref table
    /// with 32-bit indices and no maximum under this name. The host grows it
    /// and fills its slots before the module can fork or replay.
    pub const RESUME_TABLE_EXPORT: &str = "__kandelo_fork_resume_table_v1";

    /// The value types of each function, in the binary shorthand encoding:
    /// i32 `0x7f`, nullable `anyref` `0x6e`.
    pub const I32: u8 = 0x7f;
    pub const ANYREF: u8 = 0x6e;
    pub const FUNCTIONS: &[(&str, &[u8], &[u8])] = &[
        (RESUME_PEEK, &[I32], &[I32]),
        (GC_TRANSIT_GET, &[I32], &[ANYREF]),
        (GC_TRANSIT_SET, &[I32, ANYREF], &[]),
    ];

    /// The declared signature of one function of this interface.
    pub fn function(name: &str) -> Option<(&'static [u8], &'static [u8])> {
        FUNCTIONS
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(_, params, results)| (*params, *results))
    }
}

/// Frame storage for programs whose saved frames are resumed by generated
/// code (`wasm-fork-instrument --resume on-demand`).
///
/// WHY an extension: an on-demand program carries no replay code. Its
/// capture saves frames as replay programs do, but nothing in the program
/// reads them back: the host generates continuation code from the
/// program's resume map and calls it. Importing frame storage from this
/// module declares that contract, so admission accepts the program's
/// on-demand capability bit only beside it, and a host that cannot generate
/// resume code refuses the program before instantiation. A module importing
/// this interface imports none of the replay frame imports
/// (`env.__wpk_fork_frame_reserve/commit/next/peek`,
/// `kandelo.fork-tables.v1.__kandelo_fork_resume_peek_v1`).
pub mod fork_resume_v1 {
    pub const MODULE: &str = "kandelo.fork-resume.v1";
    /// `(size: P) -> P`, P being the process memory's pointer type (i32 for
    /// 32-bit memory, i64 for 64-bit memory). Reserve a frame payload of
    /// `size` bytes in the current fork capture and return its address, a
    /// multiple of 8. With
    /// bit 0 set, frame storage is exhausted and this is the last frame the
    /// capture can hold (the host keeps room for one frame of the resume
    /// map's largest payload): the frame saves and commits itself as usual,
    /// then calls `RESUME_IN_PLACE` instead of continuing the unwind.
    pub const FRAME_RESERVE: &str = "__kandelo_fork_frame_reserve_v1";
    /// `(payload: P) -> ()`. Commit the frame reserved at `payload`.
    pub const FRAME_COMMIT: &str = "__kandelo_fork_frame_commit_v1";
    /// `() -> ()`. End the capture at the frame just committed. Either its
    /// storage ran out there, and the host turns the capture into a failed
    /// fork, or the frame is a fork sink (a boundary in
    /// `kandelo.wpk_fork.boundaries`, whose callers never unwind), and the
    /// host forks. Then it puts, in slot 0 of the table the program exports
    /// as `IN_PLACE_TABLE`, a function `() -> R` (R being the committing
    /// function's results) that resumes that frame and every frame below it,
    /// with the fork returning its result (`-ENOMEM` when storage ran out).
    /// The frame calls it through `call_indirect` and returns its results.
    pub const RESUME_IN_PLACE: &str = "__kandelo_fork_resume_in_place_v1";
    /// A funcref table of at least one slot.
    pub const IN_PLACE_TABLE: &str = "__kandelo_fork_resume_in_place";
    /// `(sites: P, count: i32) -> i32`. Imported only by a program that links
    /// the SDK's guest-local continuations. `sites` is `count` pairs of
    /// little-endian u32: the activation and call ordinals of saved frames
    /// this instance has no resume code for. The host generates it, puts one
    /// function per pair, in order, in new consecutive slots of the table
    /// exported as `CONTINUATION_SITES_TABLE`, and returns the first slot.
    /// Each function has type `() -> R`, R being the results of the frame's
    /// function.
    pub const CONTINUATION_SITES: &str = "__kandelo_continuation_sites_v1";
    /// A growable funcref table. Slot 0 is the program's own.
    pub const CONTINUATION_SITES_TABLE: &str = "__kandelo_continuation_sites";

    /// The value types of each function, in the binary shorthand encoding,
    /// with [`POINTER`] standing for the process memory's pointer type: see
    /// [`pointer_type`]. The process has one memory, 32- or 64-bit.
    pub const I32: u8 = 0x7f;
    pub const I64: u8 = 0x7e;
    /// Not a value type: the pointer type of the process memory.
    pub const POINTER: u8 = 0x00;
    pub const FUNCTIONS: &[(&str, &[u8], &[u8])] = &[
        (FRAME_RESERVE, &[POINTER], &[POINTER]),
        (FRAME_COMMIT, &[POINTER], &[]),
        (RESUME_IN_PLACE, &[], &[]),
        (CONTINUATION_SITES, &[POINTER, I32], &[I32]),
    ];

    /// The value type [`POINTER`] stands for in a process whose memory has
    /// `pointer_width`-byte pointers (4 or 8), or `None` for another width.
    pub fn pointer_type(pointer_width: u32) -> Option<u8> {
        match pointer_width {
            4 => Some(I32),
            8 => Some(I64),
            _ => None,
        }
    }

    /// The declared signature of one function of this interface.
    pub fn function(name: &str) -> Option<(&'static [u8], &'static [u8])> {
        FUNCTIONS
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(_, params, results)| (*params, *results))
    }
}

/// Declares that the module's resume map has the layout of
/// `WPK_FORK_RESUME_MAP_VERSION`. Without it the map is of version 6.
///
/// WHY: the map's layout is part of `fork_resume_v1`, the
/// `continuation_resume` versions and `continuation_library_v1`. A host reads
/// the map only when a frame resumes, so a host that knows them but not the
/// new layout would run the program until its first fork. It refuses this
/// module before instantiation instead, and one declaration serves all of
/// those interfaces, which otherwise did not change.
pub mod resume_map_v1 {
    pub const MODULE: &str = "kandelo.resume-map.v1";
    /// `() -> ()`. Never called: importing it is the declaration.
    pub const DECLARATION: &str = "__kandelo_resume_map_v1";
    pub const FUNCTIONS: &[(&str, &[u8], &[u8])] = &[(DECLARATION, &[], &[])];

    /// The declared signature of one function of this interface.
    pub fn function(name: &str) -> Option<(&'static [u8], &'static [u8])> {
        FUNCTIONS
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(_, params, results)| (*params, *results))
    }
}

/// Declares that the host gets the module's functions from the exported
/// function `LOOKUP`, not from tables.
///
/// Such a module exports neither `__wpk_fork_function_catalog` nor
/// `WPK_FORK_RESUME_FUNCTIONS_EXPORT`. Its resume map, if it has one, sets
/// `WPK_FORK_RESUME_MAP_FLAG_FUNCTION_INDICES`.
///
/// WHY: each instance filled both tables when it started. A thread or a
/// forked child is an instance, and few of them read a table. WHY a module of
/// its own: a host reads the tables only when a process forks, so a host that
/// did not know the function would run the program until then.
pub mod fork_functions_v1 {
    pub const MODULE: &str = "kandelo.fork-functions.v1";
    /// `() -> ()`. Never called: importing it is the declaration.
    pub const DECLARATION: &str = "__kandelo_fork_functions_v1";
    pub const FUNCTIONS: &[(&str, &[u8], &[u8])] = &[(DECLARATION, &[], &[])];
    /// The module's export `(index: i32) -> funcref`: its function with that
    /// index in its function index space, imports first, or null when it has
    /// fewer. What the host calls while a fork is captured, so it must have
    /// no effect.
    pub const LOOKUP: &str = "__kandelo_fork_function_v1";

    /// The declared signature of one function of this interface.
    pub fn function(name: &str) -> Option<(&'static [u8], &'static [u8])> {
        FUNCTIONS
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(_, params, results)| (*params, *results))
    }
}

/// Resume code for the guest-local continuations of a program that cannot
/// fork (`wasm-fork-instrument --resume on-demand`).
///
/// WHY not `fork_resume_v1`, whose continuation sites import does the same:
/// that interface declares a fork-instrumented program, which must carry the
/// fork capabilities, controls and module state. A program that only uses the
/// SDK's continuations has none of them, so it declares only what it needs.
pub mod continuation_resume_v1 {
    pub const MODULE: &str = "kandelo.continuation-resume.v1";
    /// `(sites: P, count: i32) -> i32`, P being the process memory's pointer
    /// type. The contract of `fork_resume_v1::CONTINUATION_SITES`, for the
    /// table this program exports as `SITES_TABLE`.
    pub const SITES: &str = "__kandelo_continuation_resume_sites_v1";
    /// A growable funcref table. Slot 0 is the program's own.
    pub const SITES_TABLE: &str = super::fork_resume_v1::CONTINUATION_SITES_TABLE;
    /// Value types as in `fork_resume_v1::FUNCTIONS`.
    pub const FUNCTIONS: &[(&str, &[u8], &[u8])] = &[(
        SITES,
        &[super::fork_resume_v1::POINTER, super::fork_resume_v1::I32],
        &[super::fork_resume_v1::I32],
    )];

    /// The declared signature of one function of this interface.
    pub fn function(name: &str) -> Option<(&'static [u8], &'static [u8])> {
        FUNCTIONS
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(_, params, results)| (*params, *results))
    }
}

/// Resume code for guest-local continuations that brings back one saved
/// function at a time: a resume runs only the innermost one, and each of its
/// callers when it returns or throws. A program that can fork declares this
/// beside `fork_resume_v1`; one that cannot declares it alone. The instrumenter
/// now produces `continuation_resume_v3`.
///
/// WHY a new version: what a program does for its resume code to work (its
/// resume map's layout and the functions the map names) is part of the
/// extension's version. `continuation_resume_v1` and
/// `fork_resume_v1::CONTINUATION_SITES` bring back every saved function at
/// once, and hosts keep serving programs built for them.
pub mod continuation_resume_v2 {
    pub const MODULE: &str = "kandelo.continuation-resume.v2";
    /// `(sites: P, count: i32) -> i32`, as `continuation_resume_v1::SITES`.
    /// The slots receive functions that follow the resume map's
    /// `WPK_FORK_RESUME_MAP_FLAG_FRAME_CONTINUATIONS` contract.
    pub const SITES: &str = "__kandelo_continuation_resume_sites_v2";
    /// A growable funcref table. Slot 0 is the program's own.
    pub const SITES_TABLE: &str = super::fork_resume_v1::CONTINUATION_SITES_TABLE;
    /// Value types as in `fork_resume_v1::FUNCTIONS`.
    pub const FUNCTIONS: &[(&str, &[u8], &[u8])] = &[(
        SITES,
        &[super::fork_resume_v1::POINTER, super::fork_resume_v1::I32],
        &[super::fork_resume_v1::I32],
    )];

    /// The declared signature of one function of this interface.
    pub fn function(name: &str) -> Option<(&'static [u8], &'static [u8])> {
        FUNCTIONS
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(_, params, results)| (*params, *results))
    }
}

/// Resume code for guest-local continuations, one saved function at a time as
/// in `continuation_resume_v2`, whose stacks may hold functions of side
/// modules. A request therefore names the module instance its sites belong to.
pub mod continuation_resume_v3 {
    use super::fork_resume_v1::{I32, POINTER};

    pub const MODULE: &str = "kandelo.continuation-resume.v3";
    /// `(activation: i32, sites: P, count: i32) -> i32`:
    /// `continuation_resume_v2::SITES` for functions of one module instance.
    /// Activation 0 is the program; any other is the side module that
    /// imported it as `continuation_library_v1::ACTIVATION`.
    pub const SITES: &str = "__kandelo_continuation_resume_sites_v3";
    /// A growable funcref table. Slot 0 is the program's own.
    pub const SITES_TABLE: &str = super::fork_resume_v1::CONTINUATION_SITES_TABLE;
    /// Value types as in `fork_resume_v1::FUNCTIONS`.
    pub const FUNCTIONS: &[(&str, &[u8], &[u8])] = &[(SITES, &[I32, POINTER, I32], &[I32])];

    /// The declared signature of one function of this interface.
    pub fn function(name: &str) -> Option<(&'static [u8], &'static [u8])> {
        FUNCTIONS
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(_, params, results)| (*params, *results))
    }
}

/// What a side module's functions need to be on the stack of a guest-local
/// continuation that suspends: the frame storage of the program's
/// continuation provider, and what resumed code continues through.
///
/// A program that imports `continuation_resume_v3` and can load side modules
/// exports each of these under the same name, except `ACTIVATION`, which the
/// host defines, and `SITES_TABLE`, which every such program exports. The host
/// binds a side module's imports to those exports. In a program that does not
/// export the functions, `KIND` is a global that stays zero, and they are never
/// called. A program whose continuations resume by replay exports only `KIND`,
/// which tells the host that it has them.
pub mod continuation_library_v1 {
    use super::fork_resume_v1::I32;

    pub const MODULE: &str = "kandelo.continuation-library.v1";
    /// Immutable i32: the process-unique, non-zero ID of this instance.
    pub const ACTIVATION: &str = "__kandelo_continuation_library_activation_v1";
    /// Mutable i32: non-zero while a continuation's frames, not a fork's, are
    /// being saved or read.
    pub const KIND: &str = "__kandelo_continuation_library_kind_v1";
    /// Mutable i32: the address of the record of the suspending
    /// continuation. Its first word is the address of the frame being saved.
    pub const RECORD: &str = "__kandelo_continuation_library_record_v1";
    /// Mutable i32: the node of the saved frame that resumed code restores.
    pub const CURSOR: &str = "__kandelo_continuation_library_cursor_v1";
    pub const SITES_TABLE: &str = super::fork_resume_v1::CONTINUATION_SITES_TABLE;
    pub const RESERVE: &str = "__kandelo_continuation_library_reserve_v1";
    pub const COMMIT: &str = "__kandelo_continuation_library_commit_v1";
    pub const VECTOR_BEGIN: &str = "__kandelo_continuation_library_vector_begin_v1";
    pub const VECTOR_APPEND: &str = "__kandelo_continuation_library_vector_append_v1";
    pub const VECTOR_FINISH: &str = "__kandelo_continuation_library_vector_finish_v1";
    pub const VECTOR_GET: &str = "__kandelo_continuation_library_vector_get_v1";
    pub const RESTORED: &str = "__kandelo_continuation_library_restored_v1";
    pub const LEAVE: &str = "__kandelo_continuation_library_leave_v1";
    /// The encode and decode functions of each reference type.
    pub const CODECS: [(&str, &str); 4] = [
        (
            "__kandelo_continuation_library_encode_funcref_v1",
            "__kandelo_continuation_library_decode_funcref_v1",
        ),
        (
            "__kandelo_continuation_library_encode_externref_v1",
            "__kandelo_continuation_library_decode_externref_v1",
        ),
        (
            "__kandelo_continuation_library_encode_exnref_v1",
            "__kandelo_continuation_library_decode_exnref_v1",
        ),
        (
            "__kandelo_continuation_library_encode_anyref_v1",
            "__kandelo_continuation_library_decode_anyref_v1",
        ),
    ];
    /// The i32 globals, and whether each is mutable.
    pub const GLOBALS: &[(&str, bool)] = &[
        (ACTIVATION, false),
        (KIND, true),
        (RECORD, true),
        (CURSOR, true),
    ];
    const FUNCREF: u8 = 0x70;
    const EXTERNREF: u8 = 0x6f;
    const EXNREF: u8 = 0x69;
    const ANYREF: u8 = 0x6e;
    /// Name, parameter types and result types, as in
    /// `fork_resume_v1::FUNCTIONS`. The interface is wasm32 only, as the
    /// continuation provider is.
    pub const FUNCTIONS: &[(&str, &[u8], &[u8])] = &[
        // (activation, payload size) -> payload address
        (RESERVE, &[I32, I32], &[I32]),
        (COMMIT, &[I32], &[]),
        (VECTOR_BEGIN, &[I32], &[I32]),
        (VECTOR_APPEND, &[I32, I32], &[]),
        (VECTOR_FINISH, &[I32], &[I32]),
        (VECTOR_GET, &[I32, I32], &[I32]),
        (RESTORED, &[], &[]),
        (LEAVE, &[], &[I32]),
        (CODECS[0].0, &[FUNCREF], &[I32]),
        (CODECS[0].1, &[I32], &[FUNCREF]),
        (CODECS[1].0, &[EXTERNREF], &[I32]),
        (CODECS[1].1, &[I32], &[EXTERNREF]),
        (CODECS[2].0, &[EXNREF], &[I32]),
        (CODECS[2].1, &[I32], &[EXNREF]),
        (CODECS[3].0, &[ANYREF], &[I32]),
        (CODECS[3].1, &[I32], &[ANYREF]),
    ];

    /// The declared signature of one function of this interface.
    pub fn function(name: &str) -> Option<(&'static [u8], &'static [u8])> {
        FUNCTIONS
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(_, params, results)| (*params, *results))
    }

    /// Whether `name` is a global of this interface.
    pub fn is_global(name: &str) -> bool {
        GLOBALS.iter().any(|(candidate, _)| *candidate == name)
    }
}

/// A synchronous CLOCK_REALTIME reading from the process worker's host.
pub mod clock_v1 {
    pub const MODULE: &str = "kandelo.clock.v1";
    pub const IMPORT: &str = "__kandelo_clock_gettime_v1";
    /// Signed little-endian 64-bit seconds and nanoseconds.
    pub const TIMESPEC_BYTES: u32 = 16;
    pub const ERRORS: &[(&str, i32)] = &[
        ("INVALID_ADDRESS", -14),
        ("INVALID_ARGUMENT", -22),
        ("UNAVAILABLE", -38),
    ];
}

/// Every implemented extension, by module and its single function import.
/// Each has the signature `(pointer, i32, i32) -> i32`.
pub const EXTENSIONS: &[(&str, &str)] = &[
    (stack_v1::MODULE, stack_v1::IMPORT),
    (stack_v2::MODULE, stack_v2::IMPORT),
    (klog_v1::MODULE, klog_v1::IMPORT),
    (kgpu_v2::MODULE, kgpu_v2::IMPORT),
    (loader_v1::MODULE, loader_v1::IMPORT),
    (loader_v2::MODULE, loader_v2::IMPORT),
    (loader_v3::MODULE, loader_v3::IMPORT),
    (stat_cache_v1::MODULE, stat_cache_v1::IMPORT),
    (psync_v1::MODULE, psync_v1::IMPORT),
    (stack_fault_v1::MODULE, stack_fault_v1::IMPORT),
    (clock_v1::MODULE, clock_v1::IMPORT),
    (memgroup_v1::MODULE, memgroup_v1::IMPORT),
    (syscall_submit_v1::MODULE, syscall_submit_v1::IMPORT),
    (syscall_submit_v2::MODULE, syscall_submit_v2::IMPORT),
];

/// The function import a known extension module supplies.
pub fn extension_import(module: &str) -> Option<&'static str> {
    EXTENSIONS
        .iter()
        .find(|(candidate, _)| *candidate == module)
        .map(|(_, import)| *import)
}

/// Whether a name is one of the extension functions, imported from any module.
pub fn is_extension_import_name(name: &str) -> bool {
    name == memory_group_growth_v1::IMPORT
        || fork_tables_v1::function(name).is_some()
        || fork_resume_v1::function(name).is_some()
        || continuation_resume_v1::function(name).is_some()
        || continuation_resume_v2::function(name).is_some()
        || continuation_resume_v3::function(name).is_some()
        || resume_map_v1::function(name).is_some()
        || fork_functions_v1::function(name).is_some()
        || signal_poll_v1::function(name).is_some()
        || continuation_library_v1::function(name).is_some()
        || continuation_library_v1::is_global(name)
        || EXTENSIONS.iter().any(|(_, import)| *import == name)
}

/// Independently versioned trusted-group memory layout. Not a base env import.
/// Ordinary hosts reject this required memory namespace until their explicit
/// grouped backend is available. The kernel owns the shared allocation bitmap.
#[path = "memory_group_layout.rs"]
pub mod memory_group_v3;

#[cfg(test)]
mod memory_group_layout_tests {
    use super::memory_group_v3 as g;
    #[test]
    fn physical_pool_metadata_cannot_overlap_wait_nodes_or_root_controls() {
        let ranges=[(g::CONTROL,g::CONTROL+16),(g::WAIT_HEADER,g::WAIT_HEADER+24),
            (g::BITMAP,g::BITMAP+g::BITMAP_BYTES),(g::WAIT_NODES,g::PAGE_BYTES)];
        for pair in ranges.windows(2) {assert!(pair[0].1<=pair[1].0);}
        assert_eq!(g::MAXIMUM_PAGES,g::BITMAP_BYTES*8);
        assert!(g::ROOT_GROW_LOCK+4<=g::ROOT_RUN);
        assert!(g::ROOT_RUN+4<=g::ROOT_HEADER_BYTES);
        assert!((g::MAXIMUM_PAGES as u64)*(g::PAGE_BYTES as u64)<=u32::MAX as u64+1);
    }
}
