//! Deciding where a program's checks go.
use crate::decode::{self, Seen, Tail, Target, Visitor, malformed};
use crate::graph::{self, Calls};
use crate::read::{Source, Window, leb};
use crate::write::{self, Emit, Piece};
use alloc::{vec, vec::Vec};
use anyhow::{Context, Result, bail, ensure};
use kandelo_program_abi::program_extensions::memory_group_v3;
use kandelo_shared::retirement::{IMPORT_CHANNEL, IMPORT_MEMORY, IMPORT_MODULE};
use wasmparser::{
    BinaryReader, CompositeInnerType, ConstExpr, ElementItems, ElementKind, ElementSectionReader,
    ExportSectionReader, ExternalKind, FunctionBody, FunctionSectionReader, GlobalSectionReader,
    ImportSectionReader, MemorySectionReader, MemoryType, TableInit, TableSectionReader, TypeRef,
    TypeSectionReader, ValType,
};

/// How the checks find the running thread's channel, in whose region the
/// retirement word is.
///
/// Code that never touches memory may come in a module that imports none,
/// such as a small library or generated resume code. With `Address` and
/// `Import`, such a module gets an import of the process memory
/// (`kandelo_shared::retirement::IMPORT_MEMORY`), which moves no index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    /// The program's own `env.__channel_base` import, which the host sets
    /// for each thread. One rewritten module then serves every thread and
    /// process.
    ChannelGlobal,
    /// This channel address, for a module compiled for one thread, such as a
    /// side module.
    Address { channel: u64, memory64: bool },
    /// A new immutable global import
    /// (`kandelo_shared::retirement::IMPORT_CHANNEL`), for a module that
    /// many threads run but that does not import its channel, such as a
    /// shared library or generated fork resume code. The import takes the
    /// index of the module's first own global, which moves behind the last
    /// ([`Scan::globals`]).
    Import { memory64: bool },
    /// None: the module runs in a shared-memory group. Translation already
    /// gave it safe points of its own (`crates/shared-memory-instrument`), so
    /// it only counts and waits. A module that names its group gets this
    /// whatever its host asked for; code that a host generates for such a
    /// program does not name one.
    Grouped,
}

/// Why a module is used as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// It does not import its channel's address ([`Base::ChannelGlobal`]).
    NoChannelBase,
    /// It has nothing to check.
    Nothing,
}

/// Engines refuse a function with more locals or a longer body than this
/// (the limits of the WebAssembly JavaScript API).
const MAX_LOCALS: u32 = 50_000;
const MAX_BODY: usize = 7_654_321;

/// The largest memories an import can declare: 4 GiB, and for memory64 the
/// JavaScript API's limit (crates/kernel/build/program_module.rs).
const MAX_PAGES32: u64 = 65536;
const MAX_PAGES64: u64 = 262144;

/// Where the checks' channel address comes from in the output.
#[derive(Clone, Copy)]
pub(crate) enum Channel {
    Global(u32),
    Address(u64),
}

/// A place in a function body where the rewrite adds something.
pub(crate) struct Point {
    /// The program offset it adds it at.
    pub(crate) at: u32,
    pub(crate) what: What,
}

pub(crate) enum What {
    /// Before an outermost loop, or a wait outside every loop: read the
    /// channel's address, which the checks inside start from.
    Channel,
    /// At a loop's header: check.
    Loop,
    /// Before a call that could close a cycle of calls: check. `direct` says
    /// the graph decides whether it can.
    Call { direct: bool, tail: Tail },
    /// A wait, the next of the plan's list: replace it with slices.
    Wait,
    /// A use of the global that moved, up to the program offset `end`:
    /// replace its index.
    Moved { opcode: u8, end: u32 },
}

pub(crate) struct Wait {
    /// The program offset after the instruction.
    pub(crate) end: u32,
    pub(crate) wide: bool,
    pub(crate) memory: u32,
    pub(crate) offset: u64,
}

/// A function body, by program offsets.
pub(crate) struct Function {
    /// Its size, before the body.
    pub(crate) size: u32,
    /// Its local declarations, after their count.
    pub(crate) groups: u32,
    pub(crate) code: u32,
    pub(crate) end: u32,
    pub(crate) group_count: u32,
    /// The index of the first local the rewrite adds.
    pub(crate) first_local: u32,
    /// Ends of its points and waits in the plan's lists.
    points_end: u32,
    waits_end: u32,
    pub(crate) skipped: bool,
}

/// Bytes outside the Code section that change: `start..end` becomes `bytes`.
pub(crate) struct Splice {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) bytes: Vec<u8>,
}

/// Where a program's checks go.
pub struct Plan {
    pub(crate) length: usize,
    /// None in a memory group.
    pub(crate) channel: Option<Channel>,
    /// The global that counts checks (`write::write_count`).
    pub(crate) counter: u32,
    pub(crate) memory64: bool,
    /// The new index of the global that moved, if one did.
    pub(crate) moved: u32,
    /// The Code section: its first byte, its contents' start, and its end.
    pub(crate) code: [usize; 3],
    pub(crate) functions: Vec<Function>,
    pub(crate) points: Vec<Point>,
    pub(crate) waits: Vec<Wait>,
    pub(crate) splices: Vec<Splice>,
    pub(crate) code_length: u32,
    output: usize,
    checks: usize,
    skipped: usize,
}

impl Plan {
    /// Read `source` and decide where its checks go.
    pub fn new<S: Source + ?Sized>(source: &S, base: &Base) -> Result<Result<Plan, Skip>> {
        Scan::run(source, base)
    }

    /// The rewritten module's length in bytes.
    pub fn output_length(&self) -> usize {
        self.output
    }

    /// How many checks the rewritten module has.
    pub fn checks(&self) -> usize {
        self.checks
    }

    /// Functions left without the checks they need, because the checks would
    /// take them past an engine limit.
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// What the rewrite adds to the function, in order.
    pub(crate) fn points(&self, function: usize) -> &[Point] {
        let start = if function == 0 {
            0
        } else {
            self.functions[function - 1].points_end
        };
        &self.points[start as usize..self.functions[function].points_end as usize]
    }

    pub(crate) fn waits(&self, function: usize) -> &[Wait] {
        let start = if function == 0 {
            0
        } else {
            self.functions[function - 1].waits_end
        };
        &self.waits[start as usize..self.functions[function].waits_end as usize]
    }

    /// Whether the function's body changes. Even one that gets no checks
    /// names the global that moved by its new index.
    pub(crate) fn changes(&self, function: usize) -> bool {
        let points = self.points(function);
        if self.functions[function].skipped {
            points
                .iter()
                .any(|point| matches!(point.what, What::Moved { .. }))
        } else {
            !points.is_empty()
        }
    }

    /// Leave out checks before calls that close no cycle.
    fn drop_unneeded_calls(&mut self, graph: &Calls) {
        let mut checked = graph::checked(graph).into_iter();
        let mut ends = self.functions.iter_mut().map(|f| &mut f.points_end);
        let mut end = ends.next();
        let (mut seen, mut kept) = (0, 0);
        self.points.retain(|point| {
            while let Some(at) = end.take_if(|at| **at == seen) {
                *at = kept;
                end = ends.next();
            }
            seen += 1;
            let keep = !matches!(point.what, What::Call { direct: true, .. })
                || checked.next().unwrap_or(true);
            kept += u32::from(keep);
            keep
        });
        for at in end.into_iter().chain(ends) {
            *at = kept;
        }
    }
}

/// What reading the program collects.
struct Scan<'s, S: ?Sized> {
    window: Window<'s, S>,
    /// Parameter count of each type; 0 for one that is not a function type.
    params: Vec<u32>,
    imported_functions: u32,
    /// Type of each function the program defines.
    functions: Vec<u32>,
    imported_globals: u32,
    /// Whether the rewrite adds a global import, and the new index of the
    /// module's first own global if it has one.
    adds_global: bool,
    moved: Option<u32>,
    channel_global: Option<(u32, ValType)>,
    /// The global that counts checks, once the Global section was read.
    counter: Option<u32>,
    memories: Vec<MemoryType>,
    side_module: bool,
    grouped: bool,
    imports: Option<[usize; 3]>,
    /// Where an Import section would go: before the first section that must
    /// follow one.
    after_imports: Option<usize>,
    /// Where a Global section would go.
    after_globals: Option<usize>,
    splices: Vec<Splice>,
}

impl<'s, S: Source + ?Sized> Scan<'s, S> {
    fn run(source: &'s S, base: &Base) -> Result<Result<Plan, Skip>> {
        let mut scan = Scan {
            window: Window::new(source),
            params: Vec::new(),
            imported_functions: 0,
            functions: Vec::new(),
            imported_globals: 0,
            adds_global: matches!(base, Base::Import { .. }),
            moved: None,
            channel_global: None,
            counter: None,
            memories: Vec::new(),
            side_module: false,
            grouped: false,
            imports: None,
            after_imports: None,
            after_globals: None,
            splices: Vec::new(),
        };
        let length = source.len();
        ensure!(
            u32::try_from(length).is_ok(),
            "the module is larger than 4 GiB"
        );
        ensure!(
            length >= 8 && *scan.window.get(0, 8)? == *b"\0asm\x01\0\0\0",
            "not a core WebAssembly module"
        );
        let mut code = None;
        let mut at = 8;
        while at < length {
            let id = scan.window.get(at, 1)?[0];
            if id > 2 {
                scan.after_imports.get_or_insert(at);
            }
            if (7..=12).contains(&id) {
                scan.after_globals.get_or_insert(at);
            }
            let (size, contents) = scan.window.leb(at + 1)?;
            let end = contents + size as usize;
            ensure!(end <= length, "a section runs past the end of the module");
            if id == 10 {
                ensure!(code.is_none(), "the module has two code sections");
                code = Some([at, contents, end]);
            } else {
                scan.section(id, [at, contents, end])?;
            }
            at = end;
        }
        if scan.grouped && *base != Base::Grouped {
            // Its name for the group can come last. The code is not read yet.
            return Scan::run(source, &Base::Grouped);
        }
        let Some(code) = code else {
            return Ok(Err(Skip::Nothing));
        };
        let memory64 = match (scan.memories.first(), base) {
            (Some(memory), _) => {
                ensure!(memory.shared, "the module's memory is not shared");
                memory.memory64
            }
            (None, Base::ChannelGlobal) => return Ok(Err(Skip::NoChannelBase)),
            // Without a memory there is nothing to wait on.
            (None, Base::Grouped) => return Ok(Err(Skip::Nothing)),
            (None, Base::Address { memory64, .. } | Base::Import { memory64 }) => *memory64,
        };
        let mut imports = Vec::new();
        if scan.memories.is_empty() {
            // Shared, with the largest maximum, which every process memory
            // is within.
            let mut memory = vec![2, if memory64 { 7 } else { 3 }, 0];
            memory.leb(if memory64 { MAX_PAGES64 } else { MAX_PAGES32 });
            imports.push((IMPORT_MEMORY, memory));
        }
        let channel = match base {
            Base::ChannelGlobal => match scan.channel_global {
                Some((index, ty)) => {
                    let expected = if memory64 { ValType::I64 } else { ValType::I32 };
                    ensure!(ty == expected, "env.__channel_base is not an address");
                    Some(Channel::Global(index))
                }
                None => return Ok(Err(Skip::NoChannelBase)),
            },
            Base::Address { channel, .. } => Some(Channel::Address(*channel)),
            Base::Grouped => None,
            Base::Import { .. } => {
                imports.push((
                    IMPORT_CHANNEL,
                    vec![3, if memory64 { 0x7e } else { 0x7f }, 0],
                ));
                Some(Channel::Global(scan.imported_globals))
            }
        };
        scan.add_imports(&imports)?;
        if scan.counter.is_none() {
            let at = scan.after_globals.context("the module has no code")?;
            scan.own_globals([at, at, at])?;
        }
        // The imports and the globals were not found in this order, and a
        // section may have changed right behind either.
        scan.splices
            .sort_by_key(|splice| (splice.start, splice.end));
        scan.code(code, channel, memory64)
    }

    fn section(&mut self, id: u8, [at, start, end]: [usize; 3]) -> Result<()> {
        if id == 0 {
            // Only the name: a custom section can be most of the module.
            let (name, name_at) = self.window.leb(start)?;
            ensure!(
                name_at + name as usize <= end,
                "a custom section's name is truncated"
            );
            match self.window.get(name_at, name as usize)? {
                b"dylink.0" => self.side_module = true,
                name if name == memory_group_v3::SECTION.as_bytes() => self.grouped = true,
                // Compilation hints name offsets in function bodies, which
                // move. They are optional, so leave them out.
                name if name.starts_with(b"metadata.code.") => {
                    self.splices.push(Splice {
                        start: at,
                        end,
                        bytes: Vec::new(),
                    });
                }
                _ => {}
            }
            return Ok(());
        }
        if id == 6 {
            return self.own_globals([at, start, end]);
        }
        if self.adds_global {
            match id {
                4 | 7 | 9 => self.globals(id, [at, start, end])?,
                11 if self.moved.is_some() => self.data(start, end)?,
                _ => {}
            }
        }
        if !matches!(id, 1 | 2 | 3 | 5) {
            return Ok(());
        }
        let reader = BinaryReader::new(self.window.get(start, end - start)?, start);
        match id {
            1 => {
                for group in TypeSectionReader::new(reader).map_err(malformed)? {
                    for ty in group.map_err(malformed)?.into_types() {
                        self.params.push(match ty.composite_type.inner {
                            CompositeInnerType::Func(function) => function.params().len() as u32,
                            _ => 0,
                        });
                    }
                }
            }
            2 => {
                self.imports = Some([at, start, end]);
                for import in ImportSectionReader::new(reader)
                    .map_err(malformed)?
                    .into_imports()
                {
                    let import = import.map_err(malformed)?;
                    self.grouped |= import.module == memory_group_v3::MODULE;
                    match import.ty {
                        TypeRef::Func(_) | TypeRef::FuncExact(_) => self.imported_functions += 1,
                        TypeRef::Memory(memory) => self.memories.push(memory),
                        TypeRef::Global(global) => {
                            if import.module == "env" && import.name == "__channel_base" {
                                self.channel_global =
                                    Some((self.imported_globals, global.content_type));
                            }
                            self.imported_globals += 1;
                        }
                        _ => {}
                    }
                }
            }
            3 => {
                for ty in FunctionSectionReader::new(reader).map_err(malformed)? {
                    self.functions.push(ty.map_err(malformed)?);
                }
            }
            _ => {
                for memory in MemorySectionReader::new(reader).map_err(malformed)? {
                    self.memories.push(memory.map_err(malformed)?);
                }
            }
        }
        Ok(())
    }

    /// Add the counter behind the module's own globals, in the Global section
    /// `[at, start, end]` or in a new one where all three are the same.
    ///
    /// If the module gets a new global import, that takes the index of its
    /// first own global, which goes behind the others. So every other global
    /// keeps its index, and only uses of that one change ([`Scan::globals`]).
    fn own_globals(&mut self, [at, start, end]: [usize; 3]) -> Result<()> {
        let first = self.imported_globals;
        let bytes = self.window.get(start, end - start)?;
        let (count, entries) = if at == end { (0, 0) } else { leb(bytes)? };
        let mut contents = Vec::new();
        contents.leb(u64::from(count) + 1);
        if self.adds_global && count > 0 {
            let reader = BinaryReader::new(bytes, start);
            let mut second = bytes.len();
            let globals = GlobalSectionReader::new(reader).map_err(malformed)?;
            for (index, global) in globals.into_iter_with_offsets().enumerate() {
                let (offset, global) = global.map_err(malformed)?;
                constant(&global.init_expr, first)?;
                if index == 1 {
                    second = offset - start;
                }
            }
            contents.extend_from_slice(&bytes[second..]);
            contents.extend_from_slice(&bytes[entries..second]);
            self.moved = Some(first + count);
        } else {
            contents.extend_from_slice(&bytes[entries..]);
        }
        contents.extend_from_slice(&write::COUNTER);
        self.counter = Some(first + u32::from(self.adds_global) + count);
        let mut section = vec![6];
        section.leb(contents.len() as u64);
        section.extend_from_slice(&contents);
        self.splices.push(Splice {
            start: at,
            end,
            bytes: section,
        });
        Ok(())
    }

    /// Follow the global that moved ([`Scan::own_globals`]) in the Table (4),
    /// Export (7) or Element (9) section.
    fn globals(&mut self, id: u8, [at, start, end]: [usize; 3]) -> Result<()> {
        let first = self.imported_globals;
        let bytes = self.window.get(start, end - start)?;
        let reader = BinaryReader::new(bytes, start);
        let mut changed = None;
        match id {
            4 => {
                for table in TableSectionReader::new(reader).map_err(malformed)? {
                    if let TableInit::Expr(value) = table.map_err(malformed)?.init {
                        constant(&value, first)?;
                    }
                }
            }
            7 => {
                let Some(moved) = self.moved else {
                    return Ok(());
                };
                // Exports of one global, usually none or one. The index is
                // the last thing in an entry.
                let mut contents = Vec::new();
                let mut copied = 0;
                let exports = ExportSectionReader::new(reader).map_err(malformed)?;
                for export in exports.into_iter_with_offsets() {
                    let (offset, export) = export.map_err(malformed)?;
                    if export.kind != ExternalKind::Global || export.index != first {
                        continue;
                    }
                    let entry = offset - start;
                    let (name, length) = leb(&bytes[entry..])?;
                    let index_at = entry + length + name as usize + 1;
                    contents.extend_from_slice(&bytes[copied..index_at]);
                    contents.leb(u64::from(moved));
                    copied = index_at + leb(&bytes[index_at..])?.1;
                }
                if copied > 0 {
                    contents.extend_from_slice(&bytes[copied..]);
                    changed = Some(contents);
                }
            }
            _ => {
                for element in ElementSectionReader::new(reader).map_err(malformed)? {
                    let element = element.map_err(malformed)?;
                    if let ElementKind::Active { offset_expr, .. } = &element.kind {
                        constant(offset_expr, first)?;
                    }
                    if let ElementItems::Expressions(_, items) = element.items {
                        for item in items {
                            constant(&item.map_err(malformed)?, first)?;
                        }
                    }
                }
            }
        }
        if let Some(contents) = changed {
            let mut section = vec![id];
            section.leb(contents.len() as u64);
            section.extend_from_slice(&contents);
            self.splices.push(Splice {
                start: at,
                end,
                bytes: section,
            });
        }
        Ok(())
    }

    /// Check the offsets in the Data section, which can be most of a module,
    /// without holding its contents.
    fn data(&mut self, start: usize, end: usize) -> Result<()> {
        /// More than an offset takes.
        const OFFSET: usize = 64;
        let first = self.imported_globals;
        let (count, mut at) = self.window.leb(start)?;
        for _ in 0..count {
            let (flags, next) = self.window.leb(at)?;
            at = next;
            if flags == 2 {
                at = self.window.leb(at)?.1;
            }
            if flags != 1 {
                let room = OFFSET.min(end.saturating_sub(at));
                let mut reader = BinaryReader::new(self.window.get(at, room)?, at);
                let offset: ConstExpr = reader.read().map_err(malformed)?;
                constant(&offset, first)?;
                at = reader.original_position();
            }
            let (size, contents) = self.window.leb(at)?;
            at = contents + size as usize;
            ensure!(at <= end, "a data segment runs past its section");
        }
        Ok(())
    }

    /// Append imports, each a name and its encoded kind and type, to the
    /// Import section, or add one.
    fn add_imports(&mut self, imports: &[(&str, Vec<u8>)]) -> Result<()> {
        if imports.is_empty() {
            return Ok(());
        }
        let mut added = Vec::new();
        for (name, ty) in imports {
            for text in [IMPORT_MODULE, name] {
                added.leb(text.len() as u64);
                added.extend_from_slice(text.as_bytes());
            }
            added.extend_from_slice(ty);
        }
        let (at, entries, end, count) = match self.imports {
            Some([at, start, end]) => {
                let (count, entries) = self.window.leb(start)?;
                (at, entries, end, u64::from(count))
            }
            None => {
                let at = self.after_imports.context("the module has no functions")?;
                (at, at, at, 0)
            }
        };
        let mut head = Vec::new();
        head.leb(count + imports.len() as u64);
        let mut header = vec![2];
        header.leb((head.len() + (end - entries) + added.len()) as u64);
        header.extend_from_slice(&head);
        self.splices.push(Splice {
            start: at,
            end: entries,
            bytes: header,
        });
        self.splices.push(Splice {
            start: end,
            end,
            bytes: added,
        });
        Ok(())
    }

    fn code(
        mut self,
        code: [usize; 3],
        channel: Option<Channel>,
        memory64: bool,
    ) -> Result<Result<Plan, Skip>> {
        let (count, mut at) = self.window.leb(code[1])?;
        ensure!(
            count as usize == self.functions.len(),
            "the module declares {} functions but has {count} bodies",
            self.functions.len()
        );
        let mut plan = Plan {
            length: self.window.len(),
            channel,
            counter: self.counter.context("the counter has no index")?,
            memory64,
            moved: self.moved.unwrap_or(0),
            code,
            functions: Vec::with_capacity(count as usize),
            points: Vec::new(),
            waits: Vec::new(),
            splices: self.splices,
            code_length: 0,
            output: 0,
            checks: 0,
            skipped: 0,
        };
        let mut graph = Calls::default();
        let mut visitor = Visitor::new(self.imported_functions, self.side_module);
        visitor.moved = self.moved.map(|_| self.imported_globals);
        for index in 0..count as usize {
            let size_at = at;
            let (size, body_at) = self.window.leb(at)?;
            let end = body_at + size as usize;
            ensure!(end <= code[2], "a function body runs past the code section");
            let bytes = self.window.get(body_at, size as usize)?;
            let (group_count, groups) = leb(bytes)?;
            let body = FunctionBody::new(BinaryReader::new(bytes, body_at));
            let mut locals = body.get_locals_reader().map_err(malformed)?;
            let mut declared = 0u32;
            for _ in 0..locals.get_count() {
                let (count, _) = locals.read().map_err(malformed)?;
                declared = declared.checked_add(count).context("too many locals")?;
            }
            let params = self
                .params
                .get(self.functions[index] as usize)
                .context("a function has no type")?;
            visitor.reset();
            let code_at = locals.original_position();
            let mut position = code_at - body_at;
            while position < bytes.len() {
                let start = position;
                position = decode::step(bytes, start, body_at, &mut visitor)?;
                let mut add = |at: usize, what| {
                    let at = (body_at + at) as u32;
                    plan.points.push(Point { at, what });
                };
                match core::mem::replace(&mut visitor.seen, Seen::Nothing) {
                    Seen::Nothing => {}
                    Seen::Moved { opcode } => {
                        let end = (body_at + position) as u32;
                        add(start, What::Moved { opcode, end });
                    }
                    Seen::Loop { outermost } => {
                        if outermost && channel.is_some() {
                            add(start, What::Channel);
                        }
                        add(position, What::Loop);
                    }
                    Seen::Call(target, tail) => {
                        let mut direct = false;
                        let mut check = true;
                        if let Target::Defined(callee) = target {
                            graph.calls.push(callee);
                            direct = true;
                            check = graph::may_close_a_cycle(index, callee as usize);
                        }
                        if check {
                            add(start, What::Call { direct, tail });
                        }
                    }
                    // A group's translation has its own waits.
                    Seen::Wait(..) if channel.is_none() => {}
                    Seen::Wait(wide, memory) => {
                        if !visitor.in_loop() {
                            add(start, What::Channel);
                        }
                        add(start, What::Wait);
                        plan.waits.push(Wait {
                            end: (body_at + position) as u32,
                            wide,
                            memory: memory.memory,
                            offset: memory.offset,
                        });
                    }
                }
            }
            graph.ends.push(graph.calls.len() as u32);
            plan.functions.push(Function {
                size: size_at as u32,
                groups: (body_at + groups) as u32,
                code: code_at as u32,
                end: end as u32,
                group_count,
                first_local: params.saturating_add(declared),
                points_end: plan.points.len() as u32,
                waits_end: plan.waits.len() as u32,
                skipped: false,
            });
            at = end;
        }
        ensure!(
            at == code[2],
            "the code section has bytes after its last body"
        );
        if graph.calls.iter().any(|&callee| callee >= count) {
            bail!("the module calls a function it does not have");
        }
        plan.drop_unneeded_calls(&graph);
        drop(graph);
        plan.measure()
    }
}

/// Refuse a constant expression that names the global that moves. A linker
/// writes none: only garbage collection lets one name the module's own global.
fn constant(value: &ConstExpr, moved: u32) -> Result<()> {
    let mut reader = value.get_binary_reader();
    let bytes = reader
        .read_bytes(reader.bytes_remaining())
        .map_err(malformed)?;
    let mut visitor = Visitor::new(0, false);
    visitor.moved = Some(moved);
    let mut at = 0;
    while at < bytes.len() {
        at = decode::step(bytes, at, 0, &mut visitor)?;
        ensure!(
            !matches!(visitor.seen, Seen::Moved { .. }),
            "a constant expression names the module's own global"
        );
    }
    Ok(())
}

impl Plan {
    /// Work out the output's length, leaving out checks no engine would take.
    fn measure(mut self) -> Result<Result<Plan, Skip>> {
        // The body count is unchanged.
        let first = self
            .functions
            .first()
            .map_or(self.code[2], |f| f.size as usize);
        let mut code = first - self.code[1];
        for index in 0..self.functions.len() {
            if self.changes(index) {
                let body = write::body_length(&self, index);
                let locals = self.functions[index]
                    .first_local
                    .saturating_add(write::MAX_NEW_LOCALS);
                if body > MAX_BODY || locals > MAX_LOCALS {
                    self.functions[index].skipped = true;
                    self.skipped += 1;
                    if self.changes(index) {
                        let body = write::body_length(&self, index);
                        ensure!(body <= MAX_BODY, "a function is too large to rewrite");
                        code += write::leb_length(body as u64) + body;
                        continue;
                    }
                } else {
                    code += write::leb_length(body as u64) + body;
                    self.checks += self
                        .points(index)
                        .iter()
                        .filter(|point| !matches!(point.what, What::Channel | What::Moved { .. }))
                        .count();
                    continue;
                }
            }
            code += (self.functions[index].end - self.functions[index].size) as usize;
        }
        if self.checks == 0 && self.skipped == 0 {
            return Ok(Err(Skip::Nothing));
        }
        self.code_length = u32::try_from(code)
            .ok()
            .context("the code section is too large")?;
        let mut output = 0;
        write::pieces(&self, &mut |piece| {
            output += match piece {
                Piece::Copy(start, end) => end - start,
                Piece::Insert(bytes) => bytes.len(),
            };
            Ok(())
        })?;
        ensure!(
            u32::try_from(output).is_ok(),
            "the rewritten module is larger than 4 GiB"
        );
        self.output = output;
        Ok(Ok(self))
    }
}
