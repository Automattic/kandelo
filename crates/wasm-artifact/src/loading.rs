//! Which shared libraries a program may load, by how both were built for
//! `fork` and for guest-local continuations.
//!
//! A program and a library are read apart from each other: programs share a
//! library that was read once. So the program says which rules hold for what
//! it loads ([`Role`], [`contract`]), and the library what it answers under
//! each of them ([`refusals`]). A host looks the answer up.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use wasm_posix_program_abi::abi;
use wasm_posix_program_abi::program_extensions::{fork_resume_v1, loader_v1};

use crate::facts::{ArtifactFacts, DescriptorKind};
use crate::fork_contract::{WrongClaim, claimed_capabilities, describe_facts_fork_contract_failures};

/// The section with the contract that a main program makes with the libraries
/// it may load. `wasm-fork-instrument` writes it.
pub const CONTRACT_SECTION: &str = "kandelo.wpk_fork.dlopen_contract";
const MODE_TRACED: &str = "traced-entries";
const MODE_ALL: &str = "assume-all-entries-fork-returning";

/// What a program does with the fork instrumentation of its libraries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Role {
    /// Nothing: it cannot save the state of a library.
    None = 0,
    /// It is instrumented but imports no fork entry. `wasm-fork-instrument`
    /// then gave it only its table barriers and module state
    /// (docs/fork-instrumentation.md, "Fork sinks and compiler facts"), because
    /// it can load libraries. An instrumented library can be loaded, and its
    /// instrumentation does nothing: nothing in the process can fork. The
    /// `fork` of a library is a function of the program's loader that fails
    /// with `ENOSYS` ([`loader_v1::FORK_STAND_IN`]).
    NonForking = 1,
    /// A library may fork.
    Forking = 2,
    /// The same as `NonForking`, but linked before the loader had that function.
    NoForkStandIn = 3,
}

const ROLES: [Role; 4] = [Role::None, Role::NonForking, Role::Forking, Role::NoForkStandIn];

fn imports_function(facts: &ArtifactFacts, module: &str, name: &str) -> bool {
    facts.import_descriptors.iter().any(|import| {
        import.module == module && import.name == name && import.kind == DescriptorKind::Function
    })
}

fn has(facts: &ArtifactFacts, flag: u8) -> bool {
    claimed_capabilities(facts).ok().flatten().is_some_and(|flags| flags & flag != 0)
}

/// The role of a program that has the fork runtime (`instrumented`) or not.
pub fn role(facts: &ArtifactFacts, instrumented: bool) -> Role {
    if has(facts, abi::WPK_FORK_CAP_DYLINK_MAIN) {
        Role::Forking
    } else if instrumented && !imports_function(facts, "kernel", "kernel_fork") {
        if facts.function_exports.contains_key(loader_v1::FORK_STAND_IN) { Role::NonForking } else { Role::NoForkStandIn }
    } else {
        Role::None
    }
}

/// Whether a program may load no library at all.
///
/// Each thread's Worker has a function table of its own. In a program that can
/// start threads, the table barriers of the fork instrumentation bring it up to
/// date before the thread calls through a pointer into a library that another
/// thread loaded. Without them that call finds an empty slot. A program that
/// cannot start threads has one table.
pub fn refuses_libraries(facts: &ArtifactFacts, instrumented: bool) -> bool {
    !instrumented && imports_function(facts, "kernel", "kernel_clone")
}

/// Whether generated code resumes the frames that a fork saved, and not the
/// module's own.
pub fn resumes_on_demand(facts: &ArtifactFacts) -> bool {
    has(facts, abi::WPK_FORK_CAP_ON_DEMAND_RESUME)
}

/// What a program asks of the libraries that it loads.
///
/// WHY: the instrumenter rebuilds in a fork child only the frames that it
/// proved a child can return through. For a program that can load libraries it
/// assumes by default (`--side-modules=traced-entries`) that no library's code
/// returns through a fork child into the program's frames. That keeps the
/// instrumented set small, and is made true here. A library reaches a function
/// whose fork child returns to its caller ("fork-returning", as `fork` itself
/// and a function that makes a daemon) only if it imports it, or gets a pointer
/// to it from the program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contract<'a> {
    /// A pointer to a fork-returning function is taken, so any library may get it.
    pub refuses_all: bool,
    /// The fork-returning functions that no library may import.
    pub names: Vec<&'a str>,
}

/// The words after "it imports <name>, ".
pub const NAMED: &str = "whose fork child can return through frames that were not instrumented for \
    side-module callers. Rebuild the main program with wasm-fork-instrument \
    --side-modules=assume-all-entries-fork-returning to load libraries that can do this.";
pub const ANY: &str = "refused by the main program's fork contract: one of its fork-returning \
    functions is address-taken, so any side module could call it and return through a fork child \
    into frames that were not instrumented. Rebuild the main program with wasm-fork-instrument \
    --side-modules=assume-all-entries-fork-returning to load libraries that can do this.";

/// The contract of a program, or `None` if it asks nothing.
///
/// The section is UTF-8 text, a record in each line with a tab between its
/// fields: `v1`, then `mode`, `address-taken` (0 or 1) and any number of
/// `fork-returning`.
pub fn contract(facts: &ArtifactFacts) -> Result<Option<Contract<'_>>, String> {
    let fail = |what: String| Err(format!("{CONTRACT_SECTION}: {what}"));
    let text = match &facts.library_contracts[..] {
        [] => return Ok(None),
        [text] => text,
        _ => return fail("duplicated section".into()),
    };
    let Ok(text) = core::str::from_utf8(text) else { return fail("not UTF-8".into()) };
    let mut lines = text.split('\n').filter(|line| !line.is_empty());
    match lines.next() {
        Some("v1") => {}
        version => return fail(format!("unsupported version {:?}", version.unwrap_or_default())),
    }
    let (mut mode, mut address_taken, mut names) = (None, None, Vec::new());
    for line in lines {
        match line.split_once('\t').unwrap_or((line, "")) {
            ("mode", value @ (MODE_TRACED | MODE_ALL)) => mode = Some(value),
            ("mode", value) => return fail(format!("unknown mode {value:?}")),
            ("address-taken", "0") => address_taken = Some(false),
            ("address-taken", "1") => address_taken = Some(true),
            ("address-taken", _) => return fail("address-taken must be 0 or 1".into()),
            ("fork-returning", "") => return fail("empty fork-returning name".into()),
            ("fork-returning", name) => names.push(name),
            (key, _) => return fail(format!("unknown record {key:?}")),
        }
    }
    match (mode, address_taken) {
        (Some(MODE_ALL), Some(_)) => Ok(None),
        (Some(_), Some(refuses_all)) => Ok(Some(Contract { refuses_all, names })),
        _ => fail("missing mode or address-taken record".into()),
    }
}

/// The functions that a fork child never returns through ("sinks"), by the
/// place that the instrumenter gave them, and the case of
/// `wpk_fork_resume_sink` that starts each. The frames above a sink are never
/// saved, so a child whose outermost saved frame is one starts there. A program
/// whose frames generated code resumes has no such entry, and `u32::MAX` here.
///
/// "KFSB", u16 version 1, u16 0, u32 count, then two u32 for each.
pub fn boundaries(facts: &ArtifactFacts) -> Result<Vec<(u32, u32)>, String> {
    let section = abi::WPK_FORK_BOUNDARIES_SECTION;
    let bytes = match &facts.boundary_descriptors[..] {
        [] => return Ok(Vec::new()),
        [bytes] => bytes,
        several => return Err(format!("has {} {section} sections, expected exactly one", several.len())),
    };
    let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    if bytes.len() < 12 || !bytes.starts_with(b"KFSB\x01\0\0\0") {
        return Err(format!("{section} has a malformed header"));
    }
    if (word(8) as usize).checked_mul(8).and_then(|size| size.checked_add(12)) != Some(bytes.len()) {
        return Err(format!("{section} has a malformed length"));
    }
    Ok((12..bytes.len()).step_by(8).map(|at| (word(at), word(at + 4))).collect())
}

/// What the library answers programs of each [`Role`], first those that do not
/// suspend guest-local continuations and then those that do: why it cannot be
/// loaded, or `None`. `declared` is its ABI version.
pub fn refusals(facts: &ArtifactFacts, declared: Option<i32>) -> [Option<String>; 2 * ROLES.len()] {
    let missing: Vec<&str> = abi::WPK_FORK_REQUIRED_EXPORTS.iter().map(|required| required.name)
        .filter(|name| !facts.function_exports.contains_key(*name)).collect();
    let instrumented = missing.is_empty();
    let claim = match claimed_capabilities(facts).map_err(describe_claim) {
        Ok(_) if !instrumented && missing.len() != abi::WPK_FORK_REQUIRED_EXPORTS.len() => {
            Err(format!("incomplete wasm-fork-instrument exports; missing {}", missing.join(", ")))
        }
        claim => claim,
    };
    let flags = match claim {
        Ok(flags) => flags.unwrap_or(0),
        Err(failure) => return core::array::from_fn(|_| Some(failure.clone())),
    };
    let library = Library {
        instrumented,
        forks: imports_function(facts, "env", "fork"),
        side_entry: flags & abi::WPK_FORK_CAP_SIDE_ENTRY != 0,
        broken: if instrumented { broken(facts, flags, declared) } else { None },
        // Only these are needed together. `wasm-opt` may remove the other
        // imports of the fork runtime, and all of these from a library that
        // imports `env.fork` and never calls it.
        frames: [abi::WPK_FORK_FRAME_IMPORT_RESERVE, abi::WPK_FORK_FRAME_IMPORT_COMMIT, abi::WPK_FORK_FRAME_IMPORT_NEXT]
            .iter().filter(|name| imports_function(facts, abi::WPK_FORK_FRAME_IMPORT_MODULE, name)).count(),
    };
    core::array::from_fn(|index| {
        library.refusal(ROLES[index % ROLES.len()], index >= ROLES.len()).map(String::from)
    })
}

/// What `dlerror` says of a library with a wrong claim.
fn describe_claim(claim: WrongClaim) -> String {
    let section = abi::WPK_FORK_CAPABILITIES_SECTION;
    match claim {
        WrongClaim::Sections(_) => format!("duplicate {section} custom sections"),
        WrongClaim::Bytes(_) => format!("malformed {section} custom section"),
        WrongClaim::Version(version) => format!(
            "unsupported fork-instrument capability version {version}; expected {}",
            abi::WPK_FORK_CAPABILITIES_VERSION
        ),
        WrongClaim::UnknownFlags(flags) => format!("unknown fork-instrument capability flags 0x{flags:x}"),
        WrongClaim::NoOnDemandResume => format!(
            "{} requires the on-demand resume capability bit 0x{:x}",
            fork_resume_v1::MODULE, abi::WPK_FORK_CAP_ON_DEMAND_RESUME
        ),
    }
}

/// Why nothing can restore the state of an instrumented library.
fn broken(facts: &ArtifactFacts, flags: u8, declared: Option<i32>) -> Option<String> {
    let host = wasm_posix_program_abi::ABI_VERSION;
    if flags & abi::WPK_FORK_CAP_ACTIVATION_STATE_SAFE == 0 {
        return Some("wasm-fork-instrument artifact lacks the ABI 43 activation-state-safe capability; \
                     rebuild the side module".into());
    }
    let Some(version) = declared else {
        return Some("ABI 43 fork-instrumented side module is missing __abi_version; \
                     the activation-state capability epoch cannot be verified".into());
    };
    if i64::from(version) != i64::from(host) {
        return Some(format!(
            "fork-instrumented side module declares ABI {version}, but the host requires ABI {host}"
        ));
    }
    let failures = describe_facts_fork_contract_failures(facts);
    (!failures.is_empty())
        .then(|| format!("invalid ABI 43 fork reconstruction contract: {}", failures.join("; ")))
}

struct Library {
    /// It has the whole fork runtime.
    instrumented: bool,
    /// It imports `fork`.
    forks: bool,
    /// A fork can save frames that a program entered it with.
    side_entry: bool,
    broken: Option<String>,
    /// How many of the three imports that save frames it has.
    frames: usize,
}

impl Library {
    fn refusal(&self, role: Role, suspends: bool) -> Option<&str> {
        // A `fork` that only fails saves nothing.
        let forks = self.forks && role != Role::NonForking;
        if forks && role == Role::NoForkStandIn {
            return Some("this program cannot fork, so it cannot load a library that imports env.fork; \
                         link the program with -ldl to support such libraries");
        }
        if role == Role::Forking && !self.instrumented {
            return Some("fork-capable process requires complete ABI 43 side-boundary instrumentation; \
                         rebuild the side module with wasm-fork-instrument");
        }
        // WHY refused here and not when one suspends: a function without
        // instrumentation has no handler for the unwind, so it would vanish
        // from the continuation's stack unseen, and the program would go on
        // with a wrong result.
        if suspends && !self.instrumented {
            return Some("this program uses fibers (guest-local continuations), so it can only load \
                         libraries prepared with wasm-fork-instrument; rebuild the library with it");
        }
        if self.broken.is_some() {
            return self.broken.as_deref();
        }
        if forks && !self.instrumented {
            return Some("env.fork requires complete side-module instrumentation; \
                         rebuild with wasm-fork-instrument --entry env.fork");
        }
        if forks && !self.side_entry {
            return Some("env.fork requires the versioned side-entry capability; \
                         rebuild with the current wasm-fork-instrument --entry env.fork");
        }
        if role == Role::Forking && !self.side_entry {
            return Some("fork-capable process requires the versioned side-entry boundary capability; \
                         rebuild the side module");
        }
        if !matches!(self.frames, 0 | 3) {
            return Some("incomplete linked fork instrumentation imports; rebuild the module");
        }
        None
    }
}
