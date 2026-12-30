//! What the dynamic linker has to know of a shared library.
//!
//! A JavaScript host links a library as it links a program, so it gets the
//! same facts of it (`host_facts`), and more: where the library goes in memory
//! and in the function table, what it needs of others, and what may run while
//! it is instantiated. libc reads a record of its own before it maps the
//! library ([`Library::record`]).

use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use wasm_posix_program_abi::program_extensions::{loader_v3 as loader, memory_group_growth_v1, memory_group_v3};
use wasmparser::{BinaryReader, DataKind, Dylink0Subsection, Export, ExportSectionReader, ExternalKind, KnownCustom, Parser, Payload, SymbolFlags};

use crate::condense::{Condensed, Cursor, EXPORT, START, Source, condense_library, put_var_u32};
use crate::facts::{ArtifactFacts, DescriptorKind, FactsError, read_artifact_facts};
use crate::host_facts::{self, list, text};
use crate::program_extensions;

const SYMBOL_INDEX: &str = "kandelo.dynsym.v1";
/// The names of the libraries that an executable was linked against, each
/// followed by a zero (sdk/lld).
pub(crate) const LINKED_LIBRARIES: &str = "kandelo.dynlink";
/// What the data segment about those libraries begins with, which libc reads
/// (docs/program-extensions.md, "Programs linked against libraries").
pub(crate) const PROGRAM_LIBRARIES_MAGIC: &[u8] = b"KDL1";
/// Where that segment has the offset of the run path.
const RUN_PATH_FIELD: usize = 16;
/// wasm-ld's start function of a module with passive data.
const INIT_MEMORY: &str = "__wasm_init_memory";
const ADDED_START: &str = "__kandelo_deferred_start";

/// Custom sections that only this module reads, of a library.
pub(crate) const SECTIONS: [&str; 2] = ["dylink.0", SYMBOL_INDEX];

/// Why libc cannot map a file, as `dlopen`'s errno.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It is no shared library, or needs or imports too much.
    Invalid,
    /// It is no library for this program, or has no symbol index.
    NotExecutable,
}

#[derive(Debug, Default)]
struct Dylink<'a> {
    memory_size: u32,
    memory_align: u32,
    table_size: u32,
    table_align: u32,
    needed: Vec<&'a str>,
    thread_locals: Vec<&'a str>,
    weak: BTreeSet<&'a str>,
}

/// The answers about one library.
#[derive(Debug)]
pub struct Library {
    /// `{"program":{…},"memorySize":0,"memoryAlign":0,"tableSize":0,
    /// "tableAlign":0,"needed":[…],"tlsExports":[…],"weakImports":[…],
    /// "bindings":[[index into imports,kind],…],"exports":[[name,kind,own],…],
    /// "extensionFailures":[…],"refusals":[text or null,…],"activeSegment":null,
    /// "start":null}`.
    ///
    /// `program` is what [`host_facts`] says of a program, without a verdict.
    /// `own` is 1 for a function that the library defines, not one that it
    /// passes on. `start` is `{"function":0,"export":name or null,
    /// "initializesMemory":bool,"deferred":name,"edits":[[from,to,[bytes]],…]}`:
    /// the edits give the library without its start section, and its start
    /// function the export `deferred`.
    pub facts: String,
    /// What libc's loader (`libc/glue/dlopen.c`) reads before it maps the
    /// library: its counts, dependencies, the rows that the program or other
    /// libraries bind, and the symbol index.
    pub record: Result<Vec<u8>, Refusal>,
}

/// Read the library `source`, for a kernel with the ABI `contract`.
///
/// Without a contract, the library is not judged by it (a kernel of a test).
pub fn read(source: &(impl Source + ?Sized), contract: Option<&[u8]>) -> Result<Library, FactsError> {
    let copy = condense_library(source)?;
    let module = &copy.module[..];
    let facts = read_artifact_facts(module)?;
    let mut dylink = None;
    let mut indexes = Vec::new();
    let mut start = None;
    let exports: Vec<Export<'_>> = if copy.exports.is_empty() {
        Vec::new()
    } else {
        ExportSectionReader::new(BinaryReader::new(&copy.exports, 0))
            .and_then(|section| section.into_iter().collect()).map_err(malformed)?
    };
    let mut active_segment = None;
    for payload in Parser::new(0).parse_all(module) {
        match payload.map_err(malformed)? {
            Payload::CustomSection(section) if section.name() == SYMBOL_INDEX => indexes.push(section.data()),
            Payload::CustomSection(section) => {
                if let (None, KnownCustom::Dylink0(reader)) = (&dylink, section.as_known()) {
                    dylink = Some(read_dylink(reader)?);
                }
            }
            Payload::StartSection { func, .. } => start = Some(func),
            Payload::DataSection(section) => {
                for (index, segment) in section.into_iter().enumerate() {
                    if !matches!(segment.map_err(malformed)?.kind, DataKind::Passive) {
                        active_segment.get_or_insert(index);
                    }
                }
            }
            _ => {}
        }
    }
    let Some(dylink) = dylink else {
        return Err(FactsError("not a shared library (no dylink.0 section)".into()));
    };
    let bindings = bindings(&facts, &dylink);
    let too_many = |count: usize| count > loader::MAX_IMPORTS as usize;
    let record = match indexes[..] {
        _ if too_many(dylink.needed.len()) || too_many(bindings.len()) => Err(Refusal::Invalid),
        [] => Err(Refusal::NotExecutable),
        [index] => Ok(record(&facts, &dylink, &bindings, index)),
        _ => Err(Refusal::Invalid),
    };

    let mut out = String::from("{\"program\":");
    let grouped = crate::read_custom_section(module, memory_group_v3::SECTION).is_some();
    let abi = crate::read_abi_version(module);
    out.push_str(&host_facts::library(&facts, abi, grouped));
    let _ = write!(out, ",\"memorySize\":{},\"memoryAlign\":{},\"tableSize\":{},\"tableAlign\":{},\"needed\":",
        dylink.memory_size, dylink.memory_align, dylink.table_size, dylink.table_align);
    list(&mut out, &dylink.needed, |out, name| text(out, name));
    out.push_str(",\"tlsExports\":");
    list(&mut out, &dylink.thread_locals, |out, name| text(out, name));
    out.push_str(",\"weakImports\":");
    list(&mut out, &dylink.weak.iter().collect::<Vec<_>>(), |out, name| text(out, name));
    out.push_str(",\"bindings\":");
    list(&mut out, &bindings, |out, (import, kind)| { let _ = write!(out, "[{import},{kind}]"); });
    let imported = facts.function_import_entries.len() as u32;
    out.push_str(",\"exports\":");
    list(&mut out, &exports, |out, export| {
        out.push('[');
        text(out, export.name);
        let own = export.kind == ExternalKind::Func && export.index >= imported;
        let _ = write!(out, ",{},{}]", DescriptorKind::from_external(export.kind).code(), u8::from(own));
    });
    // What the host has not is another question: it knows what it has.
    let every: Vec<&str> = program_extensions::IMPLEMENTED.iter().copied()
        .chain([memory_group_v3::MODULE, memory_group_growth_v1::MODULE]).collect();
    out.push_str(",\"extensionFailures\":");
    list(&mut out, &program_extensions::describe_failures(&facts, &every), |out, failure| text(out, failure));
    // Of another version first: that says what to do.
    let mut refusals = match contract.and_then(|_| crate::policy::version_failure(module, abi, contract)) {
        Some(failure) => core::array::from_fn(|_| Some(alloc::format!("the library {failure}"))),
        None => crate::loading::refusals(&facts, abi),
    };
    // libc runs the constructors, and finds them by their row alone.
    let constructs = exports.iter().any(|export| export.name == loader::CONSTRUCTORS);
    if constructs && indexes.iter().any(|index| !names(index, loader::CONSTRUCTORS)) {
        refusals = core::array::from_fn(|_| Some(UNNAMED_CONSTRUCTORS.into()));
    }
    out.push_str(",\"refusals\":");
    list(&mut out, &refusals, |out, refusal| match refusal {
        Some(refusal) => text(out, refusal),
        None => out.push_str("null"),
    });
    match active_segment {
        Some(index) => { let _ = write!(out, ",\"activeSegment\":{index},\"start\":"); }
        None => out.push_str(",\"activeSegment\":null,\"start\":"),
    }
    match start {
        Some(function) => describe_start(&mut out, function, &exports, &copy)?,
        None => out.push_str("null"),
    }
    out.push('}');
    Ok(Library { facts: out, record })
}

const UNNAMED_CONSTRUCTORS: &str =
    "its symbol index does not name its constructors, so they would not run; rebuild it with the current SDK";

/// Whether a symbol index has a row for `name`. Its names stand after its rows,
/// each with a zero after it.
fn names(index: &[u8], name: &str) -> bool {
    index.split(|byte| *byte == 0).any(|text| text == name.as_bytes())
}

/// What an executable was linked against.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Linked<'a> {
    pub libraries: Vec<&'a [u8]>,
    /// Its run path (`-Wl,-rpath`): directories joined with `:`.
    pub run_path: &'a [u8],
}

pub fn linked(module: &[u8]) -> Linked<'_> {
    let names = crate::read_custom_section(module, LINKED_LIBRARIES).unwrap_or_default();
    let libraries: Vec<&[u8]> = names.split(|byte| *byte == 0).filter(|name| !name.is_empty()).collect();
    let run_path = if libraries.is_empty() { None } else { run_path(module) };
    Linked { libraries, run_path: run_path.unwrap_or_default() }
}

fn run_path(module: &[u8]) -> Option<&[u8]> {
    let segment = Parser::new(0).parse_all(module).flatten().find_map(|payload| match payload {
        Payload::DataSection(section) => section.into_iter().flatten().map(|segment| segment.data)
            .find(|data| data.starts_with(PROGRAM_LIBRARIES_MAGIC)),
        _ => None,
    })?;
    let field = segment.get(RUN_PATH_FIELD..RUN_PATH_FIELD + 4)?;
    let offset = u32::from_le_bytes(field.try_into().ok()?) as usize;
    segment.get(offset..).filter(|_| offset != 0)?.split(|byte| *byte == 0).next()
}

/// What a library needs before a program can load it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Needs {
    pub libraries: Vec<Vec<u8>>,
    /// Its run paths, each directories joined with `:`.
    pub run_paths: Vec<Vec<u8>>,
}

/// Read that from a library, without the rest of the file: the facts of LLVM's
/// library take a second to read.
pub fn needs(source: &(impl Source + ?Sized)) -> Result<Needs, FactsError> {
    const NEEDED: u8 = 2;
    const RUNTIME_PATH: u8 = 5;
    /// More than any library has, and little enough for the kernel to read.
    const MOST_BYTES: u32 = 64 * 1024;
    let no_library = || FactsError("not a shared library (no dylink.0 section)".into());
    let mut cursor = Cursor::after_header(source);
    if cursor.byte()? != 0 {
        return Err(no_library());
    }
    let length = cursor.var_u32()?;
    let end = cursor.at().saturating_add(length as usize);
    let name = cursor.var_u32()?;
    if name != SECTIONS[0].len() as u32 || cursor.take(name)? != SECTIONS[0].as_bytes() {
        return Err(no_library());
    }
    let mut needs = Needs::default();
    while cursor.at() < end {
        let list = match cursor.byte()? {
            NEEDED => &mut needs.libraries,
            RUNTIME_PATH => &mut needs.run_paths,
            _ => {
                let length = cursor.var_u32()?;
                cursor.skip(length)?;
                continue;
            }
        };
        let length = cursor.var_u32()?;
        if length > MOST_BYTES {
            return Err(FactsError("a shared library needs too much".into()));
        }
        let mut names = BinaryReader::new(cursor.take(length)?, 0);
        for _ in 0..names.read_var_u32().map_err(malformed)? {
            list.push(names.read_string().map_err(malformed)?.into());
        }
    }
    Ok(needs)
}

/// See [`Library::facts`].
fn describe_start(
    out: &mut String, function: u32, exports: &[Export<'_>], copy: &Condensed,
) -> Result<(), FactsError> {
    let section = |id| copy.sections.iter().find(|section| section.id == id);
    let start = section(START).ok_or_else(|| FactsError("no start section".into()))?;
    let is_start = |export: &&Export<'_>| export.kind == ExternalKind::Func && export.index == function;
    let export = exports.iter().find(is_start).map(|export| export.name);
    let _ = write!(out, "{{\"function\":{function},\"export\":");
    match export {
        Some(name) => text(out, name),
        None => out.push_str("null"),
    }
    let initializes = exports.iter().filter(is_start).any(|export| export.name == INIT_MEMORY);
    let _ = write!(out, ",\"initializesMemory\":{initializes},\"deferred\":");
    let mut added = String::from(ADDED_START);
    while exports.iter().any(|export| export.name == added) {
        added.push('_');
    }
    text(out, export.unwrap_or(&added));
    // What stands in place of a part of the file: from, to, and the bytes.
    let mut edits: Vec<(usize, usize, Vec<u8>)> = Vec::new();
    if export.is_none() {
        let mut entry = Vec::new();
        put_var_u32(added.len() as u32, &mut entry);
        entry.extend(added.as_bytes());
        entry.push(0);
        put_var_u32(function, &mut entry);
        let mut count = Vec::new();
        put_var_u32(exports.len() as u32 + 1, &mut count);
        let mut head = alloc::vec![EXPORT];
        // An export section stands right before a start section, so a library
        // without one gets it there.
        let (from, first, end) = match section(EXPORT) {
            Some(old) => (old.start, old.contents + old.count_bytes, old.end),
            None => (start.start, start.start, start.start),
        };
        put_var_u32((count.len() + (end - first) + entry.len()) as u32, &mut head);
        head.extend(count);
        edits.push((from, first, head));
        edits.push((end, end, entry));
    }
    edits.push((start.start, start.end, Vec::new()));
    out.push_str(",\"edits\":");
    list(out, &edits, |out, (from, to, bytes)| {
        let _ = write!(out, "[{from},{to},");
        list(out, bytes, |out, byte| { let _ = write!(out, "{byte}"); });
        out.push(']');
    });
    out.push('}');
    Ok(())
}

fn malformed(error: wasmparser::BinaryReaderError) -> FactsError {
    FactsError(alloc::format!("malformed shared library: {error}"))
}

fn read_dylink<'a>(reader: wasmparser::Dylink0SectionReader<'a>) -> Result<Dylink<'a>, FactsError> {
    let mut dylink = Dylink::default();
    for subsection in reader {
        match subsection.map_err(malformed)? {
            Dylink0Subsection::MemInfo(info) => {
                (dylink.memory_size, dylink.memory_align) = (info.memory_size, info.memory_alignment);
                (dylink.table_size, dylink.table_align) = (info.table_size, info.table_alignment);
            }
            Dylink0Subsection::Needed(names) => dylink.needed.extend(names),
            Dylink0Subsection::ExportInfo(exports) => dylink.thread_locals.extend(
                exports.iter().filter(|export| export.flags.contains(SymbolFlags::TLS)).map(|export| export.name)),
            Dylink0Subsection::ImportInfo(imports) => dylink.weak.extend(
                imports.iter().filter(|import| {
                    // The binding is a number, of which weak is 1.
                    import.flags & (SymbolFlags::BINDING_WEAK | SymbolFlags::BINDING_LOCAL) == SymbolFlags::BINDING_WEAK
                }).map(|import| import.field)),
            _ => {}
        }
    }
    Ok(dylink)
}

/// The imports that libc finds for the library, by their place among all
/// imports, and how each is bound (`loader_v3::program_binding`).
fn bindings(facts: &ArtifactFacts, dylink: &Dylink<'_>) -> Vec<(usize, u32)> {
    facts.import_descriptors.iter().enumerate().filter_map(|(index, import)| {
        let kind = loader::program_binding(&import.module, &import.name,
            import.kind == DescriptorKind::Function, import.kind == DescriptorKind::Global)?;
        let weak = if dylink.weak.contains(import.name.as_str()) { loader::BIND_WEAK } else { 0 };
        Some((index, kind | weak))
    }).collect()
}

fn record(
    facts: &ArtifactFacts, dylink: &Dylink<'_>, bindings: &[(usize, u32)], index: &[u8],
) -> Vec<u8> {
    let word = |out: &mut Vec<u8>, value: usize| out.extend((value as u32).to_le_bytes());
    let name = |out: &mut Vec<u8>, name: &str| {
        word(out, name.len() + 1);
        out.extend(name.as_bytes());
        out.push(0);
    };
    let mut out = Vec::new();
    word(&mut out, bindings.len());
    word(&mut out, index.len());
    word(&mut out, dylink.needed.len());
    for needed in &dylink.needed {
        name(&mut out, needed);
    }
    for (import, kind) in bindings {
        let import = &facts.import_descriptors[*import];
        word(&mut out, *kind as usize);
        name(&mut out, &import.module);
        name(&mut out, &import.name);
    }
    out.extend(index);
    out
}
