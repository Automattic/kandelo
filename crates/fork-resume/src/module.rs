//! Assemble a generated resume module.
use crate::{
    map::ContinuationResume,
    peel::{self, Shape},
    program::{Program, Source},
};
use alloc::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec,
    vec::Vec,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use core::mem;
use wasm_encoder::{
    CodeSection, ElementSection, Elements, Encode, EntityType, ExportKind, ExportSection, Function,
    FunctionSection, GlobalType, ImportSection, Instruction, Module, NameMap, NameSection,
    TypeSection,
    reencode::{Reencode, RoundtripReencoder},
};
use wasm_posix_program_abi::abi;
use wasmparser::{BinaryReader, FunctionBody, ValType};

/// One saved frame to resume: activation `ordinal` of program `program`
/// (an index into the programs passed to [`generate`]) stopped at call
/// `call` (the call ordinal saved in the frame header).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Site {
    pub program: u32,
    pub ordinal: u32,
    pub call: u32,
}

impl Site {
    /// Debug name of this site's continuation.
    fn name(self) -> String {
        format!("resume_{}_{}_{}", self.program, self.ordinal, self.call)
    }
}

/// A generated module. Instantiate it with the imports its
/// `WPK_FORK_RESUME_GENERATED_*` contract names and call its entry export.
pub struct Generated {
    pub bytes: Vec<u8>,
}

// The resume globals come first in the global index space: program k's
// cursor is global k, imported as `resume.cursor.<k>`, the next frame's node
// in that program instance's linked frame chain. The host sets it to the
// outermost node of the instance's chain; each continuation of the program
// takes its payload from there and moves it to the node's previous (next
// inward) node. The depth follows the cursors, imported as `resume.depth`:
// how many continuations have taken their frame, across every program. The
// host sets it to 0; each continuation adds one. Program globals follow.
/// A site whose call goes to more than one next frame tests the depth with
/// up to this many comparisons, then switches to a `br_table`.
const MAX_COMPARISONS: usize = 16;
/// The function body, in bytes, from which [`split`] generates its frames apart.
const LARGE_BODY: usize = 16 << 10;
/// The most frames of large functions that [`split`] cuts out of a stack.
const MAX_LARGE: usize = 32;

/// Where a frame's in-flight call goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// The continuation of unique site `index`.
    Site(usize),
    Leaf,
}

/// Entities of each program the generated code uses, imported on first use
/// and keyed by (program, index), and the types they and the code need.
/// Reencoding maps the indices of the program being peeled, `current`.
pub(crate) struct Imports<'p> {
    programs: Vec<&'p Program>,
    /// Generating continuation sites: the cursor is the program's own
    /// global and the one resume global is the table base.
    linked: bool,
    current: usize,
    /// The program types the module declares. A program has hundreds, and an
    /// engine reads every type a module declares, so only what is used is.
    types: BTreeMap<(u32, u32), u32>,
    /// The type section: recursion groups, and whether each is written as
    /// one, in an order in which a type refers only to its own group and
    /// earlier ones.
    type_groups: Vec<(bool, Vec<wasm_encoder::SubType>)>,
    type_count: u32,
    /// Plain function types, by index, so that equal ones are declared once.
    function_types: Vec<(u32, wasm_encoder::FuncType)>,
    functions: BTreeMap<(u32, u32), u32>,
    /// Program globals, after the resume globals.
    globals: BTreeMap<(u32, u32), u32>,
    tables: BTreeMap<(u32, u32), u32>,
    /// One entry for all programs, which share their memory.
    memories: BTreeMap<(u32, u32), u32>,
    tags: BTreeMap<(u32, u32), u32>,
    /// The host's tag for its own exceptions, before the programs' tags, when
    /// a program links guest-local continuations.
    host_tag: bool,
    pub(crate) declared: BTreeSet<u32>,
    pub(crate) unsupported: Option<&'static str>,
}

/// What a function that resumes on its own uses ([`Shape`]), by
/// generated-module index.
pub(crate) struct Detach {
    pub restored: u32,
    pub leave: u32,
    pub sites: u32,
    pub unwind: u32,
    pub host: u32,
}

fn allocate(map: &mut BTreeMap<(u32, u32), u32>, key: (u32, u32), base: u32) -> u32 {
    let next = base + map.len() as u32;
    *map.entry(key).or_insert(next)
}

impl<'p> Imports<'p> {
    fn new(programs: Vec<&'p Program>, linked: bool) -> Self {
        let host_tag = programs.iter().any(|program| program.by_frame());
        // Frame restore code reaches memory through the program's
        // accessors, so a memory is imported only for copied code that
        // addresses one.
        Self {
            programs,
            linked,
            current: 0,
            types: BTreeMap::new(),
            type_groups: Vec::new(),
            type_count: 0,
            function_types: Vec::new(),
            functions: BTreeMap::new(),
            globals: BTreeMap::new(),
            tables: BTreeMap::new(),
            memories: BTreeMap::new(),
            tags: BTreeMap::new(),
            host_tag,
            declared: BTreeSet::new(),
            unsupported: None,
        }
    }

    /// Peel `program` next: reencoding maps its indices.
    fn enter(&mut self, program: usize) {
        self.current = program;
    }

    fn key(&self, index: u32) -> (u32, u32) {
        (self.current as u32, index)
    }

    /// The current program's cursor global.
    pub(crate) fn cursor(&mut self) -> Result<u32> {
        if self.linked {
            let cursor = self.continuations()?.cursor;
            return self.global_index(cursor).map_err(|error| anyhow!("{error:?}"));
        }
        Ok(self.current as u32)
    }

    /// The depth global, after every program's cursor. A linked site finds
    /// its next frame through the cursor instead.
    pub(crate) fn depth(&self) -> Option<u32> {
        (!self.linked).then_some(self.programs.len() as u32)
    }

    /// What the current program's guest-local continuations resume through.
    fn continuations(&self) -> Result<crate::map::Continuations> {
        self.programs[self.current]
            .named
            .continuations
            .context("the program links no guest-local continuations")
    }

    pub(crate) fn detach(&mut self) -> Result<Detach> {
        let named = self.continuations()?;
        let ContinuationResume::Frame { restored, leave, unwind } = named.resume else {
            bail!("the program's continuations resume a whole stack");
        };
        let error = |error| anyhow!("{error:?}");
        Ok(Detach {
            restored: self.function_index(restored).map_err(error)?,
            leave: self.function_index(leave).map_err(error)?,
            sites: self.table_index(named.sites).map_err(error)?,
            unwind: self.tag_index(unwind).map_err(error)?,
            host: 0,
        })
    }

    fn global_base(&self) -> u32 {
        if self.linked { 1 } else { self.programs.len() as u32 + 1 }
    }

    /// Index of function type `params -> results`, of the current program's
    /// value types.
    pub(crate) fn function_type(&mut self, params: &[ValType], results: &[ValType]) -> u32 {
        let encode = |imports: &mut Self, types: &[ValType]| {
            types
                .iter()
                .map(|&ty| imports.value(ty))
                .collect::<Result<Vec<_>>>()
        };
        // A value type the reencoder refuses is reported where it is used.
        let (Ok(params), Ok(results)) = (encode(self, params), encode(self, results)) else {
            self.unsupported.get_or_insert("a value type the generator cannot encode");
            return 0;
        };
        self.plain_type(wasm_encoder::FuncType::new(params, results))
    }

    /// Index of an already encoded function type that is final, has no
    /// supertype and is a recursion group of its own.
    fn plain_type(&mut self, ty: wasm_encoder::FuncType) -> u32 {
        if let Some((index, _)) = self.function_types.iter().find(|(_, known)| *known == ty) {
            return *index;
        }
        let index = self.type_count;
        self.type_count += 1;
        self.type_groups.push((false, vec![plain(ty.clone())]));
        self.function_types.push((index, ty));
        index
    }

    /// Declare type `ty` of the current program: its recursion group, and
    /// first every group that refers to, directly or not.
    fn declare(&mut self, ty: u32) -> Result<()> {
        let program = self.programs[self.current];
        let mut groups = BTreeMap::new();
        let mut wanted = vec![ty];
        while let Some(ty) = wanted.pop() {
            if self.types.contains_key(&self.key(ty)) {
                continue;
            }
            let (group, explicit) = program.type_group(ty)?;
            if groups.contains_key(&group.start) {
                continue;
            }
            for member in group.clone() {
                let mut references = References(Vec::new());
                references
                    .sub_type(program.types[member as usize].clone())
                    .map_err(|error| anyhow!("{error:?}"))?;
                wanted.extend(references.0.into_iter().filter(|ty| !group.contains(ty)));
            }
            groups.insert(group.start, (group, explicit));
        }
        // A type refers to its own group and earlier ones, so in the
        // program's order each group finds what it refers to declared.
        for (group, explicit) in groups.into_values() {
            let first = self.type_count;
            for member in group.clone() {
                self.types
                    .insert(self.key(member), first + (member - group.start));
            }
            let mut members = Vec::with_capacity(group.len());
            for member in group.clone() {
                members.push(
                    self.sub_type(program.types[member as usize].clone())
                        .map_err(|error| anyhow!("{error:?}"))?,
                );
            }
            if let (
                false,
                [wasm_encoder::SubType {
                    is_final: true,
                    supertype_idx: None,
                    composite_type:
                        wasm_encoder::CompositeType {
                            inner: wasm_encoder::CompositeInnerType::Func(ty),
                            shared: false,
                            descriptor: None,
                            describes: None,
                        },
                }],
            ) = (explicit, &members[..])
            {
                let index = self.plain_type(ty.clone());
                self.types.insert(self.key(group.start), index);
                continue;
            }
            self.type_count += members.len() as u32;
            self.type_groups.push((explicit, members));
        }
        Ok(())
    }

    fn type_section(&mut self) -> TypeSection {
        let mut section = TypeSection::new();
        for (explicit, members) in core::mem::take(&mut self.type_groups) {
            match &members[..] {
                [only] if !explicit => section.ty().subtype(only),
                _ => section.ty().rec(members),
            }
        }
        section
    }

    pub(crate) fn block_type(&mut self, results: &[ValType]) -> Result<wasm_encoder::BlockType> {
        Ok(match results {
            [] => wasm_encoder::BlockType::Empty,
            [ty] => wasm_encoder::BlockType::Result(self.value(*ty)?),
            many => wasm_encoder::BlockType::FunctionType(self.function_type(&[], many)),
        })
    }

    pub(crate) fn value(&mut self, ty: ValType) -> Result<wasm_encoder::ValType> {
        self.val_type(ty).map_err(|error| anyhow!("{error:?}"))
    }

    pub(crate) fn op<'a>(&mut self, op: wasmparser::Operator<'a>) -> Result<Instruction<'a>> {
        let instruction = self.instruction(op).map_err(|error| anyhow!("{error:?}"))?;
        if let Instruction::RefFunc(index) = instruction {
            self.declared.insert(index);
        }
        Ok(instruction)
    }

    /// `host_tag` is the type of the host's tag, when code uses it.
    fn imports(&mut self, host_tag: Option<u32>) -> Result<(ImportSection, u32)> {
        let mut section = ImportSection::new();
        let module = |program: u32| program_module(program);
        let error = |error| anyhow!("{error:?}");
        let sorted = |map: &BTreeMap<(u32, u32), u32>| {
            let mut entries: Vec<(u32, (u32, u32))> = map.iter().map(|(&k, &v)| (v, k)).collect();
            entries.sort_unstable();
            entries
        };
        let functions = sorted(&self.functions);
        for &(_, (program, index)) in &functions {
            // The name is the function's slot in the program's functions
            // table, which holds only what the resume map lists.
            let slot = self.programs[program as usize]
                .named
                .slot(index)
                .with_context(|| {
                    format!(
                        "generated code calls function {index} of program {program}, \
                         which its resume map does not list as callable"
                    )
                })?;
            self.enter(program as usize);
            let ty = self.programs[program as usize].functions[index as usize];
            section.import(
                &module(program),
                &format!("{}{slot}", abi::WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX),
                EntityType::Function(self.type_index(ty).map_err(error)?),
            );
        }
        for (_, (program, index)) in sorted(&self.tables) {
            self.enter(program as usize);
            let ty = self
                .table_type(self.programs[program as usize].tables[index as usize])
                .map_err(error)?;
            section.import(
                &module(program),
                &format!("{}{index}", abi::WPK_FORK_RESUME_TABLE_EXPORT_PREFIX),
                EntityType::Table(ty),
            );
        }
        for (_, (program, index)) in sorted(&self.memories) {
            let ty = self.programs[program as usize]
                .memories
                .get(index as usize)
                .context("program has no memory")?;
            section.import(
                &module(program),
                &format!("{}{index}", abi::WPK_FORK_RESUME_MEMORY_EXPORT_PREFIX),
                EntityType::Memory(RoundtripReencoder.memory_type(*ty).map_err(error)?),
            );
        }
        // The resume globals come first in the global index space. A cursor
        // is a pointer into its program's memory.
        let resume_global = |section: &mut ImportSection, name: &str, val_type, mutable| {
            section.import(
                abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
                name,
                EntityType::Global(GlobalType {
                    val_type,
                    mutable,
                    shared: false,
                }),
            );
        };
        if self.linked {
            resume_global(
                &mut section,
                abi::WPK_FORK_RESUME_GENERATED_BASE_IMPORT,
                wasm_encoder::ValType::I32,
                false,
            );
        } else {
            for (index, program) in self.programs.iter().enumerate() {
                resume_global(
                    &mut section,
                    &cursor_import(index as u32),
                    program.pointer_type()?,
                    true,
                );
            }
            resume_global(
                &mut section,
                abi::WPK_FORK_RESUME_GENERATED_DEPTH_IMPORT,
                wasm_encoder::ValType::I32,
                true,
            );
        }
        for (_, (program, index)) in sorted(&self.globals) {
            self.enter(program as usize);
            let ty = self
                .global_type(self.programs[program as usize].globals[index as usize])
                .map_err(error)?;
            section.import(
                &module(program),
                &format!("{}{index}", abi::WPK_FORK_RESUME_GLOBAL_EXPORT_PREFIX),
                EntityType::Global(ty),
            );
        }
        if let Some(ty) = host_tag {
            section.import(
                abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
                abi::WPK_FORK_RESUME_GENERATED_HOST_TAG_IMPORT,
                EntityType::Tag(wasm_encoder::TagType {
                    kind: wasm_encoder::TagKind::Exception,
                    func_type_idx: ty,
                }),
            );
        }
        for (_, (program, index)) in sorted(&self.tags) {
            self.enter(program as usize);
            let ty = self.programs[program as usize].tags[index as usize];
            section.import(
                &module(program),
                &format!("{}{index}", abi::WPK_FORK_RESUME_TAG_EXPORT_PREFIX),
                EntityType::Tag(wasm_encoder::TagType {
                    kind: wasm_encoder::TagKind::Exception,
                    func_type_idx: self.type_index(ty).map_err(error)?,
                }),
            );
        }
        Ok((section, functions.len() as u32))
    }
}

/// The module program `program`'s entities are imported from.
pub fn program_module(program: u32) -> String {
    format!("{}.{program}", abi::WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE)
}

/// The import name of program `program`'s cursor in
/// `WPK_FORK_RESUME_GENERATED_RESUME_MODULE`.
pub fn cursor_import(program: u32) -> String {
    format!("{}.{program}", abi::WPK_FORK_RESUME_GENERATED_CURSOR_IMPORT)
}

/// Collects the types that what it reencodes refers to.
struct References(Vec<u32>);

impl Reencode for References {
    type Error = core::convert::Infallible;
    fn type_index(&mut self, ty: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        self.0.push(ty);
        Ok(ty)
    }
}

/// A function type as a type section entry of its own.
fn plain(ty: wasm_encoder::FuncType) -> wasm_encoder::SubType {
    wasm_encoder::SubType {
        is_final: true,
        supertype_idx: None,
        composite_type: wasm_encoder::CompositeType {
            inner: wasm_encoder::CompositeInnerType::Func(ty),
            shared: false,
            descriptor: None,
            describes: None,
        },
    }
}

impl Reencode for Imports<'_> {
    type Error = core::convert::Infallible;
    fn type_index(&mut self, ty: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        if !self.types.contains_key(&self.key(ty))
            && self.declare(ty).is_err()
        {
            self.unsupported
                .get_or_insert("a type the program does not have or the generator cannot encode");
            return Ok(0);
        }
        Ok(self.types[&self.key(ty)])
    }
    fn function_index(&mut self, f: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        let key = self.key(f);
        Ok(allocate(&mut self.functions, key, 0))
    }
    fn global_index(&mut self, g: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        let (key, base) = (self.key(g), self.global_base());
        Ok(allocate(&mut self.globals, key, base))
    }
    fn table_index(&mut self, t: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        let key = self.key(t);
        Ok(allocate(&mut self.tables, key, 0))
    }
    fn memory_index(&mut self, m: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        // The programs of one stack are modules of one process and share its
        // memory, so it is imported from the first that needs it. WHY: each
        // further import would make this a multi-memory module, which Safari
        // cannot run before 27.3.
        let known = self.memories.keys().find(|&&(_, index)| index == m).copied();
        let key = known.unwrap_or(self.key(m));
        Ok(allocate(&mut self.memories, key, 0))
    }
    fn tag_index(&mut self, t: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        let key = self.key(t);
        Ok(allocate(&mut self.tags, key, u32::from(self.host_tag)))
    }
    fn data_index(&mut self, d: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        self.unsupported
            .get_or_insert("data segment instructions in resumed code");
        Ok(d)
    }
    fn element_index(&mut self, e: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        self.unsupported
            .get_or_insert("element segment instructions in resumed code");
        Ok(e)
    }
}

/// Generate the resume module for `sites`, a saved stack from outermost to
/// innermost frame. Each continuation calls the next frame's directly; the
/// innermost calls the imported leaf, which returns the result of its
/// in-flight call. A site that recurs is one function, which picks its next
/// frame by depth only when that differs between its frames.
///
/// `programs` are the program instances the frames belong to, each with the
/// source it was loaded from, which this reads the bodies of the functions
/// on the stack from. A frame in one program calls the next frame in
/// another directly: the module imports each program's entities from its
/// own module, `program_module(k)`, and walks each program's frame chain
/// with its own cursor, `cursor_import(k)`.
///
/// The frame of a guest-local continuation's dispatcher resumes the frame
/// below it through the program's site runner, where a later suspend of
/// that continuation stops as it does in the dispatcher.
pub fn generate<S: Source + ?Sized>(
    programs: &[(&Program, &S)],
    sites: &[Site],
) -> Result<Generated> {
    assemble(programs, sites, false)
}

/// Generate one function per site of `sites`, distinct frames of `program`'s
/// guest-local continuations, for its site table. A function restores the
/// frame the program's cursor names, continues it with what its in-flight
/// call returned or threw, and hands its own outcome to the function of its
/// saved caller. So only the innermost frame is brought back when the
/// continuation resumes, each caller follows when control returns to it, and
/// one function serves every saved stack its site appears on.
///
/// In a program instrumented to resume a whole stack
/// ([`ContinuationResume::Stack`]), a function continues with whatever frame
/// its own links to instead: the function in that node's slot, or the suspend
/// function when there is none, which ends the resume. See
/// `WPK_FORK_RESUME_GENERATED_BASE_IMPORT` for the module's interface.
pub fn generate_sites<S: Source + ?Sized>(
    program: &Program,
    source: &S,
    sites: &[Site],
) -> Result<Generated> {
    ensure!(
        sites.iter().all(|site| site.program == 0),
        "continuation sites belong to one program"
    );
    let distinct: BTreeSet<Site> = sites.iter().copied().collect();
    ensure!(distinct.len() == sites.len(), "a continuation site appears twice");
    assemble(&[(program, source)], sites, true)
}

/// Where to cut a saved stack into parts that are generated apart: the place
/// in `sites` of each part's first frame, the first being zero.
///
/// A frame of a large function is a part of its own. A continuation depends
/// only on its site, except for the call to the next frame, which a part makes
/// through its leaf. So a large function's code, once compiled, serves every
/// stack its site appears on, and every process of the program.
///
/// WHY: an interpreter's loop is one large function on most of the program's
/// stacks, each time between other frames. V8 optimizes each copy anew.
/// CPython's `_PyEval_EvalFrameDefault` took it 0.7 seconds and 500 MB a
/// copy, and one `meson setup` made 20 copies of its few sites.
///
/// Each part takes an instance, so a stack with more than [`MAX_LARGE`] large
/// frames, a deep recursion, is generated whole. A part is never cut again.
pub fn split<S: Source + ?Sized>(programs: &[(&Program, &S)], sites: &[Site]) -> Result<Vec<usize>> {
    let mut large = Vec::with_capacity(sites.len());
    for site in sites {
        let &(program, _) = programs
            .get(site.program as usize)
            .with_context(|| format!("resume site names program {}", site.program))?;
        large.push(program.body_length(site.ordinal)? >= LARGE_BODY);
    }
    let mut starts = vec![0];
    if large.iter().filter(|&&large| large).count() > MAX_LARGE {
        return Ok(starts);
    }
    for place in 1..sites.len() {
        if !large[place - 1] && !large[place] {
            continue;
        }
        // A dispatcher's frame calls the frame below it by its function, so
        // they stay together.
        let caller = sites[place - 1];
        let (program, source) = programs[caller.program as usize];
        if !program.enters_continuation(source, caller)? {
            starts.push(place);
        }
    }
    Ok(starts)
}

/// Encoded instructions whose calls of program functions are left out: the
/// functions they reach are numbered when every site has been peeled.
///
/// A list of [`Instruction`]s takes many times the memory of the code, and a
/// stack can have many frames of one large function, such as an interpreter's
/// loop. So only one site's list exists at a time.
#[derive(Default)]
struct Encoded {
    bytes: Vec<u8>,
    /// Where each call goes in `bytes`, and the import it calls.
    calls: Vec<(usize, u32)>,
}

impl Encoded {
    fn new(instructions: &[Instruction<'_>]) -> Self {
        let mut encoded = Self::default();
        for instruction in instructions {
            match instruction {
                Instruction::Call(import) => encoded.calls.push((encoded.bytes.len(), *import)),
                other => other.encode(&mut encoded.bytes),
            }
        }
        encoded
    }

    /// Append the code to `out`, calling `thunks` for the imports.
    fn write(self, out: &mut Function, thunks: &BTreeMap<u32, u32>) {
        let mut start = 0;
        for (end, import) in self.calls {
            out.raw(self.bytes[start..end].iter().copied());
            out.instruction(&Instruction::Call(thunks[&import]));
            start = end;
        }
        out.raw(self.bytes[start..].iter().copied());
    }
}

/// A [`peel::Continuation`] with its code encoded.
struct Body {
    ty: u32,
    locals: Vec<(u32, wasm_encoder::ValType)>,
    before: Encoded,
    after: Encoded,
    results: Vec<ValType>,
    call_results: Vec<ValType>,
}

/// How a dispatcher's frame calls the frame below it.
#[derive(Clone, Copy)]
struct Runner {
    sites: u32,
    run: u32,
}

fn assemble<S: Source + ?Sized>(
    programs: &[(&Program, &S)],
    sites: &[Site],
    linked: bool,
) -> Result<Generated> {
    let program_of = |site: &Site| {
        programs
            .get(site.program as usize)
            .map(|&(program, _)| program)
            .with_context(|| format!("resume site names program {}", site.program))
    };
    let mut read: BTreeMap<(u32, u32), (usize, Vec<u8>)> = BTreeMap::new();
    for site in sites {
        let program = program_of(site)?;
        let function = program.function_of(site.ordinal)?;
        if let alloc::collections::btree_map::Entry::Vacant(entry) =
            read.entry((site.program, function))
        {
            let source = programs[site.program as usize].1;
            entry.insert(program.read_body(source, site.ordinal)?);
        }
    }
    let code_of: BTreeMap<(u32, u32), FunctionBody<'_>> = read
        .iter()
        .map(|(&key, (offset, bytes))| (key, FunctionBody::new(BinaryReader::new(bytes, *offset))))
        .collect();
    let mut imports = Imports::new(programs.iter().map(|&(program, _)| program).collect(), linked);
    let mut bodies: Vec<(Site, Body)> = Vec::new();
    let mut runners: Vec<Option<Runner>> = Vec::new();
    // A function is a site and its shape: a fork can save the same call both
    // in a continuation's outermost function and elsewhere on the stack.
    let mut unique: BTreeMap<(Site, Shape), usize> = BTreeMap::new();
    let by_stack = linked && !programs.iter().all(|(program, _)| program.by_frame());
    let mut shape = if linked && !by_stack { Shape::Saved } else { Shape::Stacked };
    let mut chain = Vec::with_capacity(sites.len());
    for &site in sites {
        let index = match unique.get(&(site, shape)) {
            Some(&index) => index,
            None => {
                let program = program_of(&site)?;
                let activation = program.activation(site.ordinal)?;
                imports.enter(site.program as usize);
                let continuation = peel::continuation(
                    program,
                    &mut imports,
                    &code_of[&(site.program, activation.function)],
                    &activation,
                    site.call,
                    shape,
                )
                .with_context(|| {
                    format!("resume site {}:{}:{}", site.program, site.ordinal, site.call)
                })?;
                let error = |error| anyhow!("{error:?}");
                runners.push(if continuation.enters {
                    ensure!(!linked, "a continuation saved its dispatcher's frame");
                    let named = imports.continuations()?;
                    let dispatcher = named.dispatcher.context("a side module has no dispatcher")?;
                    Some(Runner {
                        sites: imports.table_index(named.sites).map_err(error)?,
                        run: imports.function_index(dispatcher.run).map_err(error)?,
                    })
                } else {
                    None
                });
                unique.insert((site, shape), bodies.len());
                bodies.push((site, Body {
                    ty: continuation.ty,
                    before: Encoded::new(&continuation.before),
                    after: Encoded::new(&continuation.after),
                    locals: continuation.locals,
                    results: continuation.results,
                    call_results: continuation.call_results,
                }));
                bodies.len() - 1
            }
        };
        chain.push(index);
        if !linked {
            // The frame below a dispatcher is a continuation's outermost.
            let outermost = runners[index].is_some() && program_of(&site)?.by_frame();
            shape = if outermost { Shape::Outermost } else { Shape::Stacked };
        }
    }
    if let Some(why) = imports.unsupported {
        bail!("unsupported: {why}");
    }
    let &innermost = chain.last().context("a resume needs at least one frame")?;
    let leaf_results = bodies[innermost].1.call_results.clone();
    imports.enter(bodies[innermost].0.program as usize);
    let leaf_type = imports.function_type(&[], &leaf_results);
    let error = |error| anyhow!("{error:?}");
    let sites_table = if linked {
        let named = imports.continuations()?;
        Some(imports.table_index(named.sites).map_err(error)?)
    } else {
        None
    };
    let link = match (sites_table, by_stack.then(|| imports.continuations()).transpose()?) {
        (Some(sites), Some(named)) => {
            let ContinuationResume::Stack { suspend } = named.resume else {
                bail!("the program's continuations resume one frame at a time");
            };
            Some(Link {
                cursor: imports.cursor()?,
                sites,
                suspend: imports.function_index(suspend).map_err(error)?,
                load: imports
                    .function_index(programs[0].0.named.accessors[0])
                    .map_err(error)?,
            })
        }
        _ => None,
    };

    // Every program function the code uses is imported by now; the leaf
    // follows them, except in linked code, whose leaf is one of them. Then come the call thunks and the continuations.
    //
    // A continuation calls program functions through thunks defined here
    // rather than calling the imports: an engine may reserve more of a
    // function's frame for an import call than for a direct call (V8's
    // Liftoff spills for the import's target and instance), and every
    // frame of the resumed stack would pay for that. The thunk's own frame
    // exists only during the call. `ref.func` and tail calls keep the
    // import, so function identity and tail position are unchanged.
    let program_imports = imports.functions.len() as u32;
    let leaf = program_imports;
    let mut program_functions = vec![(0u32, 0u32); program_imports as usize];
    for (&key, &import) in &imports.functions {
        program_functions[import as usize] = key;
    }
    let mut called = BTreeSet::new();
    if let Some(link) = &link {
        called.extend([link.suspend, link.load]);
    }
    for (_, body) in &bodies {
        called.extend(body.before.calls.iter().chain(&body.after.calls).map(|&(_, import)| import));
    }
    let defined = program_imports + u32::from(!linked);
    let thunks: BTreeMap<u32, u32> = called
        .iter()
        .enumerate()
        .map(|(position, &import)| (import, defined + position as u32))
        .collect();
    let first = defined + thunks.len() as u32;
    let mut next: Vec<Vec<(usize, Next)>> = vec![Vec::new(); bodies.len()];
    for (depth, &index) in chain.iter().enumerate() {
        let target = match chain.get(depth + 1) {
            // A linked site takes its next frame from the cursor.
            _ if linked => break,
            Some(&callee) => {
                if bodies[callee].1.results != bodies[index].1.call_results {
                    bail!(
                        "saved frame {} does not return what frame {depth} called",
                        depth + 1
                    );
                }
                Next::Site(callee)
            }
            None => Next::Leaf,
        };
        next[index].push((depth, target));
    }
    let function = |target: Next| match target {
        Next::Site(index) => first + index as u32,
        Next::Leaf => leaf,
    };
    let mut code = CodeSection::new();
    let mut functions = FunctionSection::new();
    let mut names = NameMap::new();
    for (&import, &thunk) in &thunks {
        let (program, function) = program_functions[import as usize];
        let source = programs[program as usize].0;
        let ty = source.functions[function as usize];
        imports.enter(program as usize);
        functions.function(imports.type_index(ty).map_err(error)?);
        let mut out = Function::new([]);
        for param in 0..source.func_type(ty)?.params().len() as u32 {
            out.instruction(&Instruction::LocalGet(param));
        }
        out.instruction(&Instruction::Call(import));
        out.instruction(&Instruction::End);
        code.function(&out);
        names.append(thunk, &format!("call_{program}_{function}"));
    }
    for (((site, body), next), runner) in bodies.iter_mut().zip(&next).zip(&runners) {
        functions.function(body.ty);
        let mut out = Function::new(body.locals.iter().copied());
        mem::take(&mut body.before).write(&mut out, &thunks);
        imports.enter(site.program as usize);
        let results = imports.block_type(&body.call_results)?;
        if let Some(link) = &link {
            let ty = imports.function_type(&[], &body.call_results);
            link.next(&mut out, ty, body.call_results.is_empty(), &thunks);
        } else if !linked {
            // A frame that resumes on its own already has what its call
            // returned.
            let depth = imports.depth().context("a stack's continuations count their depth")?;
            if runner.is_some() {
                imports.declared.extend(next.iter().map(|&(_, target)| function(target)));
            }
            dispatch(&mut out, next, results, depth, |out, target| match runner {
                Some(runner) => runner.call(out, function(target)),
                None => {
                    out.instruction(&Instruction::Call(function(target)));
                }
            });
        }
        mem::take(&mut body.after).write(&mut out, &thunks);
        code.function(&out);
    }

    let host_tag = imports.host_tag.then(|| {
        imports.function_type(&[ValType::EXTERNREF], &[])
    });
    let (mut import_section, function_imports) = imports.imports(host_tag)?;
    // Everything that refers to a type has its index now.
    let types = imports.type_section();
    if let Some(why) = imports.unsupported {
        bail!("unsupported: {why}");
    }
    debug_assert_eq!(function_imports, program_imports);
    let mut export_section = ExportSection::new();
    if !linked {
        import_section.import(
            abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
            abi::WPK_FORK_RESUME_GENERATED_LEAF_IMPORT,
            EntityType::Function(leaf_type),
        );
        export_section.export(
            abi::WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT,
            ExportKind::Func,
            first + chain[0] as u32,
        );
    }
    // Name the continuations so engine stack traces show the frames.
    for (index, (site, _)) in bodies.iter().enumerate() {
        names.append(first + index as u32, &site.name());
    }
    let mut name_section = NameSection::new();
    name_section.functions(&names);

    let mut module = Module::new();
    module.section(&types);
    module.section(&import_section);
    module.section(&functions);
    module.section(&export_section);
    let mut elements = ElementSection::new();
    if let Some(sites) = sites_table {
        // The base is the first global, before the program's.
        elements.active(
            Some(sites),
            &wasm_encoder::ConstExpr::global_get(0),
            Elements::Functions(Cow::Owned(
                (0..bodies.len() as u32).map(|index| first + index).collect(),
            )),
        );
    }
    if !imports.declared.is_empty() {
        let list: Vec<u32> = imports.declared.iter().copied().collect();
        elements.declared(Elements::Functions(Cow::Owned(list)));
    }
    if !elements.is_empty() {
        module.section(&elements);
    }
    module.section(&code);
    module.section(&name_section);
    Ok(Generated {
        bytes: module.finish(),
    })
}

impl Runner {
    /// Call `function`, the continuation of the frame below a dispatcher,
    /// through the program's site runner. Slot zero of the site table is for
    /// this: the runner reads it before anything else can set it.
    fn call(&self, out: &mut Function, function: u32) {
        out.instruction(&Instruction::I32Const(0));
        out.instruction(&Instruction::RefFunc(function));
        out.instruction(&Instruction::TableSet(self.sites));
        out.instruction(&Instruction::I32Const(0));
        out.instruction(&Instruction::Call(self.run));
    }
}

/// How a linked site finds its next frame. The indices are the module's.
struct Link {
    cursor: u32,
    sites: u32,
    suspend: u32,
    load: u32,
}

impl Link {
    /// Continue with the frame at the cursor, whose function has type `ty`,
    /// or end the resume when there is none. Only a call without results can
    /// have been a call to the suspend function.
    fn next(&self, out: &mut Function, ty: u32, may_end: bool, thunks: &BTreeMap<u32, u32>) {
        if may_end {
            out.instruction(&Instruction::GlobalGet(self.cursor));
            out.instruction(&Instruction::I32Eqz);
            out.instruction(&Instruction::If(wasm_encoder::BlockType::Empty));
            out.instruction(&Instruction::Call(thunks[&self.suspend]));
            out.instruction(&Instruction::Else);
        }
        out.instruction(&Instruction::GlobalGet(self.cursor));
        const { assert!(abi::WPK_FORK_RESUME_NODE_SLOT_OFFSET == 0) };
        out.instruction(&Instruction::Call(thunks[&self.load]));
        out.instruction(&Instruction::CallIndirect {
            type_index: ty,
            table_index: self.sites,
        });
        if may_end {
            out.instruction(&Instruction::End);
        }
    }
}

/// Call the next frame for a site whose frames are at the depths in `next`.
/// The prologue has added this frame to the depth, so the depth is the
/// next frame's.
fn dispatch(
    out: &mut Function,
    next: &[(usize, Next)],
    results: wasm_encoder::BlockType,
    depth_global: u32,
    call: impl Fn(&mut Function, Next),
) {
    // The most common target is the default.
    let mut targets: Vec<(Next, usize)> = Vec::new();
    for &(_, target) in next {
        match targets.iter_mut().find(|(known, _)| *known == target) {
            Some((_, count)) => *count += 1,
            None => targets.push((target, 1)),
        }
    }
    let default = targets
        .iter()
        .max_by_key(|&&(_, count)| count)
        .map(|&(target, _)| target)
        .expect("a site has at least one frame");
    let exceptions: Vec<(usize, Next)> = next
        .iter()
        .copied()
        .filter(|&(_, target)| target != default)
        .collect();
    if exceptions.len() <= MAX_COMPARISONS {
        for &(depth, target) in &exceptions {
            out.instruction(&Instruction::GlobalGet(depth_global));
            out.instruction(&Instruction::I32Const(depth as i32 + 1));
            out.instruction(&Instruction::I32Eq);
            out.instruction(&Instruction::If(results));
            call(out, target);
            out.instruction(&Instruction::Else);
        }
        call(out, default);
        for _ in &exceptions {
            out.instruction(&Instruction::End);
        }
        return;
    }
    // block $done (result R) { block $t[n-1] { ... block $t[0] {
    //   br_table on depth } call t[0]; br $done } ... call t[n-1] }
    let lowest = next.iter().map(|&(depth, _)| depth).min().unwrap_or(0);
    let highest = next.iter().map(|&(depth, _)| depth).max().unwrap_or(0);
    let label = |target: Next| {
        targets
            .iter()
            .position(|&(known, _)| known == target)
            .expect("every target is listed") as u32
    };
    let mut table = vec![label(default); highest - lowest + 1];
    for &(depth, target) in next {
        table[depth - lowest] = label(target);
    }
    out.instruction(&Instruction::Block(results));
    for _ in &targets {
        out.instruction(&Instruction::Block(wasm_encoder::BlockType::Empty));
    }
    out.instruction(&Instruction::GlobalGet(depth_global));
    out.instruction(&Instruction::I32Const(lowest as i32 + 1));
    out.instruction(&Instruction::I32Sub);
    out.instruction(&Instruction::BrTable(Cow::Owned(table), label(default)));
    for (position, &(target, _)) in targets.iter().enumerate() {
        out.instruction(&Instruction::End);
        call(out, target);
        out.instruction(&Instruction::Br((targets.len() - 1 - position) as u32));
    }
    out.instruction(&Instruction::End);
}
