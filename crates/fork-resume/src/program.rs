//! The parts of an on-demand fork program the generator reads, indexed once
//! per program and reused for every resume.
//!
//! The generator never holds the whole program. Loading reads the sections
//! before the code, a bounded window at a time, and keeps the index spaces
//! and the types. It then walks the Code section's body sizes,
//! reading windows only where the sizes are, to learn where each
//! activation's body lies, and checks every resume map entry but keeps the
//! map encoded, with where each entry starts. Generating reads just the
//! bodies of the functions on the saved stack and decodes just their
//! entries. Programs can be hundreds of megabytes, and
//! every process that resumes on demand has its own generator, so its
//! memory must not grow with the program.
//!
//! The fork capabilities and the resume map are custom sections after the
//! code, behind the name section. [`Sections::find`] reads only the start of
//! each section to find them.
use crate::map::{self, Activation};
use crate::validate::ModuleValidator;
use alloc::{vec, vec::Vec};
use anyhow::{Context, Result, bail, ensure};
use core::ops::Range;
use wasm_posix_program_abi::{abi, program_extensions::fork_resume_v1};
use wasmparser::{
    BinaryReader, Chunk, CompositeInnerType, FuncToValidate, FuncType, FuncValidator, FunctionBody,
    GlobalType, MemoryType, Parser, Payload, SubType, TableType, TypeRef, ValType,
    ValidatorResources, WasmFeatures,
};

/// Where the generator reads the program from.
pub trait Source {
    /// The program's length in bytes.
    fn len(&self) -> usize;
    /// Fill `out` with the program bytes starting at `offset`.
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<()>;
}

impl Source for [u8] {
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<()> {
        let bytes = offset
            .checked_add(out.len())
            .and_then(|end| self.get(offset..end))
            .context("read past the end of the program")?;
        out.copy_from_slice(bytes);
        Ok(())
    }
}

/// Where an on-demand program's own custom sections have their contents.
pub struct Sections {
    /// `WPK_FORK_CAPABILITIES_SECTION`; empty for a program that cannot fork.
    capabilities: Range<usize>,
    /// `WPK_FORK_RESUME_HEADER_SECTION`.
    header: Range<usize>,
    /// `WPK_FORK_RESUME_MAP_SECTION`.
    map: Range<usize>,
}

impl Sections {
    /// Find them in `source`, reading the first bytes of each section.
    pub fn find<S: Source + ?Sized>(source: &S) -> Result<Self> {
        const NAMES: [&str; 3] = [
            abi::WPK_FORK_CAPABILITIES_SECTION,
            abi::WPK_FORK_RESUME_HEADER_SECTION,
            abi::WPK_FORK_RESUME_MAP_SECTION,
        ];
        /// Room for a section's id, its size, its name's length and the
        /// longest of `NAMES`.
        const START: usize = 1 + 5 + 5 + 64;
        const { assert!(NAMES[0].len() <= 64 && NAMES[1].len() <= 64 && NAMES[2].len() <= 64) };
        let mut found: [Option<Range<usize>>; 3] = [None, None, None];
        let mut start = [0; START];
        // Sections follow the 8-byte header.
        let mut at = 8;
        while at < source.len() {
            let start = &mut start[..START.min(source.len() - at)];
            source.read(at, start)?;
            let mut reader = BinaryReader::new(start, at);
            let id = reader.read_u8()?;
            let size = reader.read_var_u32()? as usize;
            let contents = reader.original_position();
            let end = contents
                .checked_add(size)
                .filter(|&end| end <= source.len())
                .context("a section ends past the end of the program")?;
            if id == 0 {
                let length = reader.read_var_u32()? as usize;
                // A name that does not fit in `start` is none of these.
                if let Ok(name) = reader.read_bytes(length)
                    && let Some(index) = NAMES.iter().position(|known| known.as_bytes() == name)
                {
                    let contents = reader.original_position();
                    ensure!(contents <= end, "a section's name ends past the section");
                    ensure!(found[index].is_none(), "duplicate {} section", NAMES[index]);
                    found[index] = Some(contents..end);
                }
            }
            at = end;
        }
        let [capabilities, header, map] = found;
        // A program without any of them is reported by its map.
        let map = map.with_context(|| alloc::format!("program has no {} section", NAMES[2]))?;
        let header = header.with_context(|| alloc::format!("program has no {} section", NAMES[1]))?;
        Ok(Self { capabilities: capabilities.unwrap_or_default(), header, map })
    }

    /// The resume map's length, which bounds the memory indexing the
    /// program takes.
    pub fn map_length(&self) -> usize {
        self.map.len()
    }
}

/// An indexed on-demand program: its index spaces, where its Code section
/// is, and its resume map.
pub struct Program {
    length: usize,
    pub(crate) types: Vec<SubType>,
    /// The first type of each recursion group, in order, and whether the
    /// group was written as one.
    type_groups: Vec<(u32, bool)>,
    /// Type index of each function, imports included.
    pub(crate) functions: Vec<u32>,
    pub(crate) imported_functions: u32,
    /// The import a fork sink calls to be resumed in place
    /// (`fork_resume_v1::RESUME_IN_PLACE`).
    pub(crate) resume_in_place: Option<u32>,
    /// Where the Code section's contents start and end.
    code: Range<usize>,
    /// What every function's validator shares.
    resources: Option<FuncToValidate<ValidatorResources>>,
    pub(crate) globals: Vec<GlobalType>,
    pub(crate) tables: Vec<TableType>,
    pub(crate) memories: Vec<MemoryType>,
    /// Type index of each tag.
    pub(crate) tags: Vec<u32>,
    /// The resume map's contents.
    map: Vec<u8>,
    /// The program's memory accessors, which generated code calls, and
    /// the functions its functions table holds.
    pub(crate) named: crate::map::Functions,
    /// Each activation, in ordinal order.
    entries: Vec<Entry>,
}

/// Where an activation's resume map entry is, and what indexing needs of it
/// without decoding it again.
struct Entry {
    ordinal: u32,
    /// What the entry's gaps count from.
    base: map::Base,
    offset: u32,
    function: u32,
    /// The body's offset in the Code section's contents, and its length.
    body: [u32; 2],
    calls: u32,
}

impl Program {
    /// Index the on-demand program `source`, finding its sections and
    /// reading `window` bytes at a time as [`Program::load`] does.
    pub fn open<S: Source + ?Sized>(source: &S, window: usize) -> Result<Self> {
        let sections = Sections::find(source)?;
        let contents = |range: Range<usize>| -> Result<Vec<u8>> {
            let mut bytes = vec![0; range.len()];
            source.read(range.start, &mut bytes)?;
            Ok(bytes)
        };
        let capabilities = contents(sections.capabilities)?;
        let header = contents(sections.header)?;
        Self::load(source, &capabilities, &header, contents(sections.map)?, window)
    }

    /// Index the on-demand program `source`, given the contents of its
    /// `WPK_FORK_CAPABILITIES_SECTION`, `WPK_FORK_RESUME_HEADER_SECTION` and
    /// `WPK_FORK_RESUME_MAP_SECTION`. `capabilities` is empty for a program
    /// that cannot fork, whose map must then name guest-local continuations.
    ///
    /// It reads `window` bytes at a time, up to the start of the Code
    /// section. A section before the code longer than that is read whole.
    pub fn load<S: Source + ?Sized>(
        source: &S,
        capabilities: &[u8],
        resume_header: &[u8],
        resume_map: impl Into<Vec<u8>>,
        window: usize,
    ) -> Result<Self> {
        let resume_map = resume_map.into();
        let forks = match capabilities {
            [] => false,
            [abi::WPK_FORK_CAPABILITIES_VERSION, flags]
                if flags & abi::WPK_FORK_CAP_ON_DEMAND_RESUME != 0 => true,
            _ => bail!("program was not instrumented for on-demand resume"),
        };
        let length = source.len();
        ensure!(
            u32::try_from(length).is_ok(),
            "program is larger than 4 GiB"
        );
        let window = window.max(1);
        let mut program = Program {
            length,
            types: Vec::new(),
            type_groups: Vec::new(),
            functions: Vec::new(),
            imported_functions: 0,
            resume_in_place: None,
            code: 0..0,
            resources: None,
            globals: Vec::new(),
            tables: Vec::new(),
            memories: Vec::new(),
            tags: Vec::new(),
            map: Vec::new(),
            named: Default::default(),
            entries: Vec::new(),
        };
        // The engine validated the program when it compiled it. The
        // validator is here for its per-function state, which the peeler
        // uses to track operand stack heights.
        let mut validator = ModuleValidator::new(WasmFeatures::all());
        let mut parser = Parser::new(0);
        let mut buffer: Vec<u8> = Vec::new();
        // Unparsed bytes start at `buffer[start]`; `read` bytes of the
        // program have been copied in.
        let mut start = 0;
        let mut read = 0;
        let (first_body, held) = loop {
            // Program offset of `buffer[start]`.
            let base = read - (buffer.len() - start);
            let eof = read == length;
            let (consumed, payload) = match parser.parse(&buffer[start..], eof)? {
                Chunk::NeedMoreData(hint) => {
                    buffer.drain(..start);
                    start = 0;
                    let wanted = usize::try_from(hint).unwrap_or(usize::MAX).max(window);
                    let count = wanted.min(length - read);
                    let at = buffer.len();
                    buffer.resize(at + count, 0);
                    source.read(read, &mut buffer[at..])?;
                    read += count;
                    continue;
                }
                Chunk::Parsed { consumed, payload } => (consumed, payload),
            };
            validator.payload(&payload)?;
            match payload {
                Payload::TypeSection(reader) => {
                    for group in reader {
                        let group = group?;
                        program
                            .type_groups
                            .push((program.types.len() as u32, group.is_explicit_rec_group()));
                        program.types.extend(group.into_types());
                    }
                }
                Payload::ImportSection(reader) => {
                    for import in reader.into_imports() {
                        let import = import?;
                        match import.ty {
                            TypeRef::Func(ty) | TypeRef::FuncExact(ty) => {
                                if import.module == fork_resume_v1::MODULE
                                    && import.name == fork_resume_v1::RESUME_IN_PLACE
                                {
                                    program.resume_in_place = Some(program.imported_functions);
                                }
                                program.functions.push(ty);
                                program.imported_functions += 1;
                            }
                            TypeRef::Table(ty) => program.tables.push(ty),
                            TypeRef::Memory(ty) => program.memories.push(ty),
                            TypeRef::Global(ty) => program.globals.push(ty),
                            TypeRef::Tag(tag) => program.tags.push(tag.func_type_idx),
                        }
                    }
                }
                Payload::FunctionSection(reader) => {
                    for ty in reader {
                        program.functions.push(ty?);
                    }
                }
                Payload::TableSection(reader) => {
                    for table in reader {
                        program.tables.push(table?.ty);
                    }
                }
                Payload::MemorySection(reader) => {
                    for memory in reader {
                        program.memories.push(memory?);
                    }
                }
                Payload::GlobalSection(reader) => {
                    for global in reader {
                        program.globals.push(global?.ty);
                    }
                }
                Payload::TagSection(reader) => {
                    for tag in reader {
                        program.tags.push(tag?.func_type_idx);
                    }
                }
                Payload::CodeSectionStart { count, range, .. } => {
                    let defined = program.functions.len() - program.imported_functions as usize;
                    ensure!(
                        count as usize == defined && count > 0,
                        "program declares {defined} functions but has {count} bodies"
                    );
                    // The validator needs no body to give the state every
                    // function's validator shares; the peeler sets the index
                    // and type of each.
                    let empty = FunctionBody::new(BinaryReader::new(&[], range.start));
                    program.resources = Some(validator.validator().code_section_entry(&empty)?);
                    program.code = range;
                    // The section header and function count end here.
                    break (base + consumed, start + consumed);
                }
                Payload::End(_) => bail!("program has no code section"),
                _ => {}
            }
            start += consumed;
        };
        // The bytes already read past the function count are the first
        // body sizes'.
        let held = buffer.split_off(held);
        drop(buffer);
        let bodies = body_ranges(source, first_body, held, program.code.clone(), window)?;
        ensure!(
            bodies.len() == program.functions.len() - program.imported_functions as usize,
            "the Code section holds {} bodies, not the {} it declares",
            bodies.len(),
            program.functions.len() - program.imported_functions as usize
        );

        let declared_payload = map::header_largest_payload(resume_header)?;
        let mut largest_payload = 0;
        let mut entries = Vec::new();
        let named = map::decode_each(&resume_map, |activation, offset, base| {
            largest_payload = largest_payload.max(activation.payload_size);
            let body = activation
                .function
                .checked_sub(program.imported_functions)
                .and_then(|defined| bodies.get(defined as usize))
                .copied()
                .with_context(|| {
                    alloc::format!(
                        "resume map names function {}, which has no body",
                        activation.function
                    )
                })?;
            let length = body[1] as usize;
            ensure!(
                activation
                    .calls
                    .iter()
                    .all(|&end| end as usize <= length),
                "resume map offsets lie outside their function body"
            );
            entries.push(Entry {
                ordinal: activation.ordinal,
                base,
                offset: u32::try_from(offset)?,
                function: activation.function,
                body,
                calls: u32::try_from(activation.calls.len())?,
            });
            Ok(())
        })?;
        ensure!(
            forks || named.continuations.is_some(),
            "program can neither fork nor suspend a guest-local continuation"
        );
        // The host keeps room for a frame this large in every fork capture.
        ensure!(
            declared_payload == largest_payload,
            "resume header declares a largest payload of {declared_payload} bytes, \
             but the map's largest is {largest_payload}"
        );
        // Each accessor must have the signature its position names, because
        // generated code calls it without seeing its body. Addresses and
        // lengths take the memory's pointer type.
        let p = if program.memory64()? { ValType::I64 } else { ValType::I32 };
        let expected: [(&[ValType], &[ValType]); abi::WPK_FORK_RESUME_MAP_ACCESSORS] = [
            (&[p], &[ValType::I32]),
            (&[p], &[ValType::I64]),
            (&[p, p, p], &[]),
        ];
        for (&accessor, (params, results)) in named.accessors.iter().zip(expected) {
            let ty = program.function_type(accessor)?;
            ensure!(
                ty.params() == params && ty.results() == results,
                "resume map accessor {accessor} has the wrong signature"
            );
        }
        if let map::Callable::Table(callable) = &named.callable {
            ensure!(
                callable.last().is_none_or(|&last| (last as usize) < program.functions.len()),
                "resume map lists a callable function the program does not have"
            );
        }
        program.named = named;
        program.entries = entries;
        program.map = resume_map;
        Ok(program)
    }

    /// Whether the program links guest-local continuations that resume one
    /// frame at a time.
    pub(crate) fn by_frame(&self) -> bool {
        self.named
            .continuations
            .is_some_and(|c| matches!(c.resume, crate::map::ContinuationResume::Frame { .. }))
    }

    /// [`Program::open`] for a program held whole in memory.
    pub fn parse(bytes: &[u8], window: usize) -> Result<Self> {
        Self::open(bytes, window)
    }

    /// The length of the function body of activation `ordinal`.
    pub(crate) fn body_length(&self, ordinal: u32) -> Result<usize> {
        Ok(self.entry(ordinal)?.body[1] as usize)
    }

    /// Whether the call `site` stopped at may be the continuation
    /// dispatcher's call to the frame below it.
    ///
    /// This reads the call's bytes backwards from its end, which another
    /// instruction's operand could resemble, so it may say yes too often.
    pub(crate) fn enters_continuation<S: Source + ?Sized>(&self, source: &S, site: crate::Site) -> Result<bool> {
        let Some(dispatcher) = self.named.continuations.and_then(|named| named.dispatcher) else {
            return Ok(false);
        };
        let (_, body) = self.read_body(source, site.ordinal)?;
        let end = *self
            .activation(site.ordinal)?
            .calls
            .get(site.call as usize)
            .context("call ordinal is outside the activation")?;
        let call = body
            .get(..end as usize)
            .context("resume map call ends outside its function")?;
        // `call` is 0x10 and a function index of at most five bytes.
        Ok((1..=5).any(|length| {
            let Some((&0x10, index)) = call
                .len()
                .checked_sub(length + 1)
                .and_then(|at| call[at..].split_first())
            else {
                return false;
            };
            let mut index = BinaryReader::new(index, 0);
            index.read_var_u32().is_ok_and(|index| index == dispatcher.enter) && index.eof()
        }))
    }

    /// Read the function body of activation `ordinal` from `source`, the
    /// program this was loaded from. Returns its offset in the program and
    /// its bytes.
    ///
    /// Loading found where the body is. A body is preceded by its size, so
    /// the read starts a little early to check that the program has not
    /// changed since.
    pub(crate) fn read_body<S: Source + ?Sized>(
        &self,
        source: &S,
        ordinal: u32,
    ) -> Result<(usize, Vec<u8>)> {
        ensure!(
            source.len() == self.length,
            "the program source changed after loading"
        );
        let [offset, length] = self.entry(ordinal)?.body.map(|value| value as usize);
        let body = self.code.start + offset;
        // A size takes at most five bytes, and the function count comes
        // before the first body.
        let from = body.saturating_sub(5).max(self.code.start);
        let mut bytes = vec![0; body - from + length];
        source.read(from, &mut bytes)?;
        ensure!(
            size_prefix(&bytes[..body - from]) == Some(length),
            "the program's code changed at offset {body} after loading"
        );
        bytes.drain(..body - from);
        Ok((body, bytes))
    }

    /// A validator for the body of `function`.
    pub(crate) fn validator(&self, function: u32) -> Result<FuncValidator<ValidatorResources>> {
        let shared = self.resources.as_ref().context("program has no bodies")?;
        let ty = *self
            .functions
            .get(function as usize)
            .context("function index out of range")?;
        ensure!(
            function >= self.imported_functions,
            "imported function has no body"
        );
        Ok(FuncToValidate {
            resources: shared.resources.clone(),
            index: function,
            ty,
            features: shared.features,
        }
        .into_validator(Default::default()))
    }

    /// The function type at `index`.
    pub(crate) fn func_type(&self, index: u32) -> Result<&FuncType> {
        match self.types.get(index as usize).map(|ty| &ty.composite_type.inner) {
            Some(CompositeInnerType::Func(func)) => Ok(func),
            _ => bail!("type index is not a function type"),
        }
    }

    /// The recursion group type `index` belongs to, and whether it was
    /// written as one. A type can refer to its own group and earlier ones.
    pub(crate) fn type_group(&self, index: u32) -> Result<(Range<u32>, bool)> {
        ensure!((index as usize) < self.types.len(), "type index out of range");
        let after = self.type_groups.partition_point(|&(first, _)| first <= index);
        let (first, explicit) = self.type_groups[after - 1];
        let end = self
            .type_groups
            .get(after)
            .map_or(self.types.len() as u32, |&(next, _)| next);
        Ok((first..end, explicit))
    }

    /// Whether the program's memory, the one its frames are saved in, is
    /// 64-bit.
    pub(crate) fn memory64(&self) -> Result<bool> {
        Ok(self
            .memories
            .first()
            .context("on-demand program has no memory")?
            .memory64)
    }

    /// The type of a pointer into the program's memory, as generated code
    /// declares it.
    pub(crate) fn pointer_type(&self) -> Result<wasm_encoder::ValType> {
        Ok(if self.memory64()? {
            wasm_encoder::ValType::I64
        } else {
            wasm_encoder::ValType::I32
        })
    }

    /// Where a frame's payload starts in its linked frame node.
    pub(crate) fn node_payload_offset(&self) -> Result<u32> {
        Ok(if self.memory64()? {
            abi::WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET_64
        } else {
            abi::WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET
        })
    }

    /// The type of function `index`.
    pub(crate) fn function_type(&self, function: u32) -> Result<&FuncType> {
        let ty = *self
            .functions
            .get(function as usize)
            .context("function index out of range")?;
        self.func_type(ty)
    }

    fn entry(&self, ordinal: u32) -> Result<&Entry> {
        self.entries
            .binary_search_by_key(&ordinal, |entry| entry.ordinal)
            .map(|index| &self.entries[index])
            .map_err(|_| anyhow::anyhow!("no on-demand activation has ordinal {ordinal}"))
    }

    /// The function of activation `ordinal`.
    pub fn function_of(&self, ordinal: u32) -> Result<u32> {
        Ok(self.entry(ordinal)?.function)
    }

    /// Activation `ordinal`, decoded from the resume map.
    pub(crate) fn activation(&self, ordinal: u32) -> Result<Activation> {
        let entry = self.entry(ordinal)?;
        let activation = map::decode_at(&self.map, entry.offset as usize, entry.base)?;
        ensure!(activation.ordinal == ordinal, "resume map index is wrong");
        Ok(activation)
    }

    /// Every (activation, call) pair this program can save, in order, as
    /// sites of program 0.
    pub fn sites(&self) -> impl Iterator<Item = crate::Site> + '_ {
        self.entries.iter().flat_map(|entry| {
            (0..entry.calls).map(move |call| crate::Site {
                program: 0,
                ordinal: entry.ordinal,
                call,
            })
        })
    }

    /// Number of on-demand activations.
    pub fn activation_count(&self) -> usize {
        self.entries.len()
    }
}

/// Where each defined function's body lies, as its offset from the start
/// of the Code section's contents and its length, both without its size
/// prefix. Bodies start at program offset `first` and fill `code`; `held`
/// is what has been read from `first` on.
///
/// Only the size prefixes are needed, so a window is read where the next
/// prefix is not already held, and a body longer than the window is
/// skipped without reading it.
fn body_ranges<S: Source + ?Sized>(
    source: &S,
    first: usize,
    mut held: Vec<u8>,
    code: Range<usize>,
    window: usize,
) -> Result<Vec<[u32; 2]>> {
    let mut bodies = Vec::new();
    // Program offset of `held[0]`.
    let mut held_at = first;
    let mut at = first;
    while at < code.end {
        let held_end = held_at + held.len();
        if at + 5 > held_end && held_end < code.end {
            // Keep a size split across the end of what is held, and read
            // on from there, so no byte is read twice.
            let from = if at < held_end {
                held.drain(..at - held_at);
                held_end
            } else {
                held.clear();
                at
            };
            held_at = at;
            let count = window.max(5).min(code.end - from);
            let kept = held.len();
            held.resize(kept + count, 0);
            source.read(from, &mut held[kept..])?;
        }
        let mut reader = BinaryReader::new(&held[at - held_at..], at);
        let length = reader.read_var_u32()? as usize;
        let body = reader.original_position();
        let end = body
            .checked_add(length)
            .filter(|&end| end <= code.end)
            .context("a function body runs past the Code section")?;
        bodies.push([u32::try_from(body - code.start)?, u32::try_from(length)?]);
        at = end;
    }
    Ok(bodies)
}

/// The size whose LEB128 encoding ends `bytes`. Each body ends with `end`
/// (0x0b) and the function count's last byte is below 0x80, so the bytes
/// before a size never look like part of it.
fn size_prefix(bytes: &[u8]) -> Option<usize> {
    let (&last, before) = bytes.split_last()?;
    if last >= 0x80 {
        return None;
    }
    let continued = before
        .iter()
        .rev()
        .take(4)
        .take_while(|&&byte| byte >= 0x80)
        .count();
    let encoded = &bytes[bytes.len() - 1 - continued..];
    let size = BinaryReader::new(encoded, 0).read_var_u32().ok()?;
    Some(size as usize)
}
