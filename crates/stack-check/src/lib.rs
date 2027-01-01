//! Shadow-stack overflow checks for Kandelo programs.
//!
//! wasm-ld's `__stack_pointer` grows down from `__stack_high` toward
//! `__stack_low`, with no guard page. This pass rewrites every
//! `global.set` of `__stack_pointer` so the new value is compared with
//! `__stack_limit` and `__stack_base` before the assignment. A value
//! outside that window calls `__kandelo_stack_overflow` and does not
//! update the global, so the store that would use the bad pointer never
//! runs.
//!
//! The fast path is one unsigned range comparison in functions that already
//! adjust the shadow stack. Leaf functions that never touch it are left
//! unchanged. A `__stack_base` of zero means the window is not published
//! yet: a wasm global can only be initialized to zero, and crt narrows
//! the window after that. Assignments are allowed until the base is set.
//!
//! An assignment that already has this exact check in front of it is left
//! alone, so a module can pass through the pass again (the SDK link step,
//! then preparation) and keep one check per assignment.
//!
//! Inserting the check moves every later instruction. [`guard`] returns an
//! [`OffsetMap`] so callers can move offset-keyed metadata, such as a source
//! map, with the code, and moves the module's own DWARF the same way: every
//! code address in its line tables, entries and range and location lists
//! follows the instruction it named. Preparation builds its embedded source
//! map from that DWARF, so the map stays right. DWARF this cannot rewrite
//! exactly (split or 64-bit DWARF, compressed or unknown sections) is removed
//! instead; [`Guarded::dwarf_removed`] says why when it mapped code to source
//! lines. [`unguard`] moves DWARF back the same way.

mod dwarf;

use std::fmt::Write as _;

use wasm_encoder::reencode::{Error as ReencodeError, Reencode, utils as reencode_utils};
use wasm_encoder::{BlockType, CodeSection, EntityType, Function, Instruction, Module, TypeSection};
use wasmparser::{
    BinaryReaderError, CompositeInnerType, ExternalKind, FunctionBody, GlobalType, Imports,
    Operator, Parser, Payload, TypeRef, ValType,
};

const ENV: &str = "env";
const STACK_POINTER: &str = "__stack_pointer";
const STACK_LIMIT: &str = "__stack_limit";
const STACK_BASE: &str = "__stack_base";
const STACK_SUSPEND: &str = "__stack_check_suspend";
const OVERFLOW: &str = "__kandelo_stack_overflow";

/// Rewrite `module` so each `__stack_pointer` assignment is bounds-checked.
///
/// `Ok(None)` means the bytes are unchanged: the module is relocatable, has
/// no shadow stack, has no unchecked `__stack_pointer` assignment, or (when
/// `allow_add_imports` is false) is missing the libc guard symbols.
///
/// When `allow_add_imports` is true and the module imports
/// `__stack_pointer` but not the guard symbols, the missing symbols are
/// added as `env` imports so a side module resolves them against the main
/// executable. A module that defines its own `__stack_pointer` and is
/// missing the symbols is an executable linked without the guard libc; that
/// is an error, because inserting `env` imports would make the host reject
/// it.
pub fn guard_stack_pointer(
    module: &[u8],
    allow_add_imports: bool,
) -> Result<Option<Vec<u8>>, String> {
    Ok(guard(module, allow_add_imports)?.map(|guarded| guarded.module))
}

/// A rewritten module and where its input's code bytes moved to.
#[derive(Debug)]
pub struct Guarded {
    pub module: Vec<u8>,
    pub offsets: OffsetMap,
    /// Why the input's `.debug_*` sections were removed instead of moved
    /// with the code. Set only when they mapped code to source lines.
    pub dwarf_removed: Option<String>,
}

/// Maps absolute byte offsets in the input module to the guarded module.
///
/// Every instruction start, and each function body's start and end, maps to
/// the start of the same instruction or body in the output. A replaced
/// `global.set` maps to the start of the check that replaced it, so a
/// location attached to the assignment also covers its check. Offsets inside
/// an instruction keep their distance from its start, capped at the next
/// instruction. Offsets before the Code section are not code and map
/// unchanged. The end of the input's last body maps to the end of that body
/// in the output.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OffsetMap {
    /// Breakpoints `(old, new)`, sorted by `old`, where the distance between
    /// input and output changes.
    points: Vec<(u64, u64)>,
}

impl OffsetMap {
    pub fn translate(&self, offset: u64) -> u64 {
        let index = self.points.partition_point(|&(old, _)| old <= offset);
        let Some(&(old, new)) = index.checked_sub(1).and_then(|index| self.points.get(index)) else {
            return offset;
        };
        let moved = new + (offset - old);
        match self.points.get(index) {
            Some(&(_, next)) => moved.min(next),
            None => moved,
        }
    }

    /// The instruction at `old` in the input is at `new` in the output. Call
    /// it in the order of both.
    pub fn push(&mut self, old: u64, new: u64) {
        if let Some(&(last_old, last_new)) = self.points.last() {
            debug_assert!(old >= last_old && new >= last_new);
            if old == last_old {
                self.points.pop();
            } else if new - last_new == old - last_old {
                return;
            }
        }
        self.points.push((old, new));
    }
}

/// Like [`guard_stack_pointer`], and also reports where code moved.
pub fn guard(module: &[u8], allow_add_imports: bool) -> Result<Option<Guarded>, String> {
    let plan = match plan(module, allow_add_imports)? {
        Some(plan) => plan,
        None => return Ok(None),
    };
    encode(module, &plan).map(Some)
}

/// Put the input's DWARF, moved through `offsets`, back in `output` where it
/// was. Both rewrites drop DWARF while they encode, because the moves are
/// only known once every body is written.
fn carry_dwarf(input: &[u8], output: Vec<u8>, offsets: &OffsetMap) -> Result<(Vec<u8>, Option<String>), String> {
    match dwarf::remap(input, &output, offsets) {
        Ok(moved) => Ok((insert_after_code(input, &output, moved)?, None)),
        Err(reason) => Ok((output, dwarf_maps_code(input).then_some(reason))),
    }
}

/// A section's id, its whole byte range, and a custom section's name.
fn sections(module: &[u8]) -> Result<Vec<(u8, std::ops::Range<usize>, Option<String>)>, String> {
    let mut list = Vec::new();
    let mut position = 8;
    while position < module.len() {
        let start = position;
        let id = module[position];
        position += 1;
        let size = dwarf::uleb(module, &mut position)? as usize;
        let end = position.checked_add(size).filter(|&end| end <= module.len()).ok_or("truncated section")?;
        let name = if id == 0 {
            let length = dwarf::uleb(module, &mut position)? as usize;
            let bytes = module.get(position..position + length).ok_or("truncated section name")?;
            Some(String::from_utf8_lossy(bytes).into_owned())
        } else {
            None
        };
        list.push((id, start..end, name));
        position = end;
    }
    Ok(list)
}

/// Insert `moved` DWARF sections into `output`, which lacks them, at the
/// positions they had among the sections after the input's Code section.
/// The sections after Code are the same in both modules, and inserting
/// there moves no code.
fn insert_after_code(input: &[u8], output: &[u8], moved: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>, String> {
    if moved.is_empty() {
        return Ok(output.to_vec());
    }
    // For each input DWARF section, how many other sections follow Code
    // before it.
    let mut slots = Vec::new();
    let mut after_code = None;
    for (id, _, name) in sections(input)? {
        match (&name, after_code) {
            (Some(name), Some(count)) if is_dwarf(name) => slots.push(count),
            (_, Some(count)) => after_code = Some(count + 1),
            _ if id == 10 => after_code = Some(0),
            _ => {}
        }
    }
    if slots.len() != moved.len() {
        return Err("internal: DWARF sections changed while moving them".into());
    }
    let output_sections = sections(output)?;
    let code = output_sections
        .iter()
        .position(|(id, _, _)| *id == 10)
        .ok_or("internal: output has no Code section")?;
    let mut result = output[..output_sections[code].1.end].to_vec();
    let mut pending = slots.into_iter().zip(moved).peekable();
    let following = &output_sections[code + 1..];
    for slot in 0..=following.len() {
        while let Some((_, (name, data))) = pending.next_if(|(at, _)| *at == slot) {
            let mut payload = Vec::with_capacity(name.len() + data.len() + 5);
            leb(&mut payload, name.len() as u64);
            payload.extend_from_slice(name.as_bytes());
            payload.extend_from_slice(&data);
            result.push(0);
            leb(&mut result, payload.len() as u64);
            result.extend_from_slice(&payload);
        }
        if let Some((_, range, _)) = following.get(slot) {
            result.extend_from_slice(&output[range.clone()]);
        }
    }
    if pending.next().is_some() {
        return Err("internal: DWARF section after the module's end".into());
    }
    Ok(result)
}

fn leb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// DWARF sections, compressed or not, address code by Code-section offset.
pub fn is_dwarf(name: &str) -> bool {
    name.starts_with(".debug_") || name.starts_with(".zdebug_")
}

/// Whether any DWARF line table maps code. DWARF this cannot read, including
/// compressed sections, counts as mapping code, so its removal is reported.
fn dwarf_maps_code(module: &[u8]) -> bool {
    let mut sections = std::collections::HashMap::new();
    for payload in Parser::new(0).parse_all(module) {
        match payload {
            Ok(Payload::CustomSection(section)) if section.name().starts_with(".zdebug_") => {
                return true;
            }
            Ok(Payload::CustomSection(section)) if section.name().starts_with(".debug_") => {
                sections.insert(section.name().to_string(), section.data());
            }
            Ok(_) => {}
            Err(_) => return true,
        }
    }
    let load = |id: gimli::SectionId| -> Result<_, gimli::Error> {
        Ok(gimli::EndianSlice::new(
            sections.get(id.name()).copied().unwrap_or_default(),
            gimli::LittleEndian,
        ))
    };
    let rows = || -> Result<bool, gimli::Error> {
        let dwarf = gimli::Dwarf::load(load)?;
        let mut units = dwarf.units();
        while let Some(header) = units.next()? {
            let unit = dwarf.unit(header)?;
            let Some(program) = unit.line_program else {
                continue;
            };
            let mut rows = program.rows();
            while let Some((_, row)) = rows.next_row()? {
                if !row.end_sequence() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    };
    rows().unwrap_or(true)
}

/// Remove the checks this pass inserted, leaving each `__stack_pointer`
/// assignment a plain `global.set`.
///
/// A pass that rewrites code calls this first and guards the result again
/// afterwards. Fork instrumentation of a program the SDK link step already
/// guarded (one that maps side modules, or a side module itself) is
/// followed by an optimizer, which rewrites a check past recognition; a
/// second check would then be added after it.
///
/// Removing a check moves the code after it, so DWARF moves with it, as in
/// [`guard`]. `Ok(None)` means there was no check to remove.
pub fn unguard(module: &[u8]) -> Result<Option<Guarded>, String> {
    let scanned = scan(module)?;
    if scanned.relocatable || !scanned.sets_sp {
        return Ok(None);
    }
    let Scanned {
        dwarf,
        global_import_count,
        mut sp,
        mut limit,
        mut base,
        mut suspend,
        overflow,
        ..
    } = scanned;
    fill_defined_global_types(module, global_import_count, &mut sp, &mut limit, &mut base, &mut suspend)?;
    let (Some(sp), Some(limit), Some(base), Some(suspend), Some((overflow, _))) =
        (sp, limit, base, suspend, overflow)
    else {
        return Ok(None);
    };
    let shape = Shape {
        pointer: sp.ty,
        limit: limit.index,
        base: base.index,
        suspend: suspend.index,
        overflow,
    };
    let mut remover = Remover {
        sp: sp.index,
        shape,
        changed: false,
        bodies: Vec::new(),
    };
    let mut output = Module::new();
    reencode_utils::parse_core_module(&mut remover, &mut output, Parser::new(0), module)
        .map_err(show_reencode)?;
    if !remover.changed {
        return Ok(None);
    }
    place(module, output.finish(), &remover.bodies, dwarf).map(Some)
}

/// Place the per-body breakpoints in the finished `output` and carry the
/// input's DWARF over.
pub fn place(input: &[u8], output: Vec<u8>, bodies: &[OffsetMap], dwarf: bool) -> Result<Guarded, String> {
    let offsets = join_offsets(input, &output, bodies)?;
    let (module, dwarf_removed) = if dwarf {
        carry_dwarf(input, output, &offsets)?
    } else {
        (output, None)
    };
    Ok(Guarded {
        module,
        offsets,
        dwarf_removed,
    })
}

struct Remover {
    sp: u32,
    shape: Shape,
    changed: bool,
    /// Per function body, as in [`Encoder`].
    bodies: Vec<OffsetMap>,
}

impl Reencode for Remover {
    type Error = String;

    fn parse_custom_section(
        &mut self,
        module: &mut Module,
        section: wasmparser::CustomSectionReader<'_>,
    ) -> Result<(), ReencodeError<String>> {
        // Moved and put back by `finish`.
        if is_dwarf(section.name()) {
            return Ok(());
        }
        reencode_utils::parse_custom_section(self, module, section)
    }

    fn parse_function_body(
        &mut self,
        code: &mut CodeSection,
        body: FunctionBody<'_>,
    ) -> Result<(), ReencodeError<String>> {
        let range = body.range();
        let start = range.start;
        let bytes = body.as_bytes();
        // Byte ranges to drop, in order: inline checks.
        let mut removed = Vec::new();
        let mut recent = [Step::Other; CHECK_STEPS];
        let mut starts = [0usize; CHECK_STEPS];
        let mut next = 0;
        let mut reader = body.get_operators_reader()?;
        while !reader.eof() {
            let at = reader.original_position() - start;
            let op = reader.read()?;
            if let Operator::GlobalSet { global_index } = op
                && global_index == self.sp
                && self.shape.precedes(&recent, next)
            {
                // The value the check left on the stack is the one it
                // received, so the assignment can take it directly.
                removed.push(starts[next]..at);
            }
            recent[next] = Step::of(&op);
            starts[next] = at;
            next = (next + 1) % CHECK_STEPS;
        }
        self.changed |= !removed.is_empty();
        let mut kept = Vec::with_capacity(bytes.len());
        let mut from = 0;
        // Breakpoints relative to the body's content, placed below.
        let mut moved = Vec::new();
        for cut in removed {
            kept.extend_from_slice(&bytes[from..cut.start]);
            // The removed check and the assignment after it start at the
            // same place now.
            moved.push((cut.start, kept.len()));
            moved.push((cut.end, kept.len()));
            from = cut.end;
        }
        kept.extend_from_slice(&bytes[from..]);
        let content = (code.byte_len() + leb_len(kept.len())) as u64;
        let mut offsets = OffsetMap::default();
        offsets.push(start as u64, content);
        for (old, new) in moved {
            offsets.push((start + old) as u64, content + new as u64);
        }
        offsets.push(range.end as u64, content + kept.len() as u64);
        code.raw(&kept);
        self.bodies.push(offsets);
        Ok(())
    }
}

fn encode(module: &[u8], plan: &Plan) -> Result<Guarded, String> {
    let mut encoder = Encoder {
        plan,
        body_index: 0,
        type_emitted: false,
        bodies: Vec::new(),
    };
    let mut output = Module::new();
    reencode_utils::parse_core_module(&mut encoder, &mut output, Parser::new(0), module)
        .map_err(show_reencode)?;
    place(module, output.finish(), &encoder.bodies, plan.dwarf)
}

struct Symbol {
    index: u32,
    ty: ValType,
    mutable: bool,
}

struct Plan {
    /// The input has `.debug_*` sections, which move with the code.
    dwarf: bool,
    old_sp: u32,
    /// The check as it appears in the input, when the input already has all
    /// the guard symbols and so may already be guarded.
    existing: Option<Shape>,
    sp: u32,
    limit: u32,
    base: u32,
    suspend: u32,
    overflow: u32,
    pointer: wasm_encoder::ValType,
    added_funcs: u32,
    added_globals: u32,
    old_func_imports: u32,
    old_global_imports: u32,
    param_counts: Vec<u32>,
    add_guard_type: bool,
    guard_type: u32,
    add_limit: bool,
    add_base: bool,
    add_suspend: bool,
    add_overflow: bool,
}

struct Encoder<'a> {
    plan: &'a Plan,
    body_index: usize,
    type_emitted: bool,
    /// Per function body, in order: offset breakpoints `(old absolute,
    /// new relative to the Code section's entries)`.
    bodies: Vec<OffsetMap>,
}

/// The indices one check refers to, in one module's index spaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    pointer: ValType,
    limit: u32,
    base: u32,
    suspend: u32,
    overflow: u32,
}

/// The instructions `emit_check` writes before `global.set __stack_pointer`,
/// reduced to what recognising them needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    LocalTee(u32),
    LocalGet(u32),
    GlobalGet(u32),
    Sub(ValType),
    GtU(ValType),
    Eqz(ValType),
    I32And,
    If,
    Call(u32),
    Unreachable,
    End,
    Other,
}

impl Step {
    fn of(op: &Operator<'_>) -> Self {
        match *op {
            Operator::LocalTee { local_index } => Self::LocalTee(local_index),
            Operator::LocalGet { local_index } => Self::LocalGet(local_index),
            Operator::GlobalGet { global_index } => Self::GlobalGet(global_index),
            Operator::I32Sub => Self::Sub(ValType::I32),
            Operator::I64Sub => Self::Sub(ValType::I64),
            Operator::I32GtU => Self::GtU(ValType::I32),
            Operator::I64GtU => Self::GtU(ValType::I64),
            Operator::I32Eqz => Self::Eqz(ValType::I32),
            Operator::I64Eqz => Self::Eqz(ValType::I64),
            Operator::I32And => Self::I32And,
            Operator::If {
                blockty: wasmparser::BlockType::Empty,
            } => Self::If,
            Operator::Call { function_index } => Self::Call(function_index),
            Operator::Unreachable => Self::Unreachable,
            Operator::End => Self::End,
            _ => Self::Other,
        }
    }
}

const CHECK_STEPS: usize = 21;

impl Shape {
    /// `emit_check` without its final `global.set`, for the temporary `local`.
    fn steps(&self, local: u32) -> [Step; CHECK_STEPS] {
        let pointer = self.pointer;
        [
            Step::LocalTee(local),
            Step::GlobalGet(self.limit),
            Step::Sub(pointer),
            Step::GlobalGet(self.base),
            Step::GlobalGet(self.limit),
            Step::Sub(pointer),
            Step::GtU(pointer),
            Step::If,
            Step::GlobalGet(self.suspend),
            Step::Eqz(ValType::I32),
            Step::GlobalGet(self.base),
            Step::Eqz(pointer),
            Step::Eqz(ValType::I32),
            Step::I32And,
            Step::If,
            Step::LocalGet(local),
            Step::Call(self.overflow),
            Step::Unreachable,
            Step::End,
            Step::End,
            Step::LocalGet(local),
        ]
    }

    /// Whether the last `CHECK_STEPS` instructions before an assignment are
    /// this check. `recent` holds them in a ring that `next` would overwrite.
    fn precedes(&self, recent: &[Step; CHECK_STEPS], next: usize) -> bool {
        let Step::LocalTee(local) = recent[next] else {
            return false;
        };
        self.steps(local)
            .iter()
            .enumerate()
            .all(|(index, step)| recent[(next + index) % CHECK_STEPS] == *step)
    }
}

/// Finds the `global.set __stack_pointer` instructions that do not already
/// have a check in front of them.
struct Unchecked<'a> {
    sp: u32,
    shape: Option<&'a Shape>,
    recent: [Step; CHECK_STEPS],
    next: usize,
}

impl<'a> Unchecked<'a> {
    fn new(sp: u32, shape: Option<&'a Shape>) -> Self {
        Self {
            sp,
            shape,
            recent: [Step::Other; CHECK_STEPS],
            next: 0,
        }
    }

    /// Feed instructions in order; true for an assignment that needs a check.
    fn visit(&mut self, op: &Operator<'_>) -> bool {
        let unchecked = matches!(*op, Operator::GlobalSet { global_index } if global_index == self.sp)
            && !self
                .shape
                .is_some_and(|shape| shape.precedes(&self.recent, self.next));
        // Without the guard symbols no check can exist to recognise.
        if self.shape.is_some() {
            self.recent[self.next] = Step::of(op);
            self.next = (self.next + 1) % CHECK_STEPS;
        }
        unchecked
    }
}

/// What one walk of a module finds: its guard symbols, types and imports.
struct Scanned {
    relocatable: bool,
    dwarf: bool,
    type_params: Vec<Option<usize>>,
    type_results: Vec<usize>,
    first_parameters: Vec<Option<ValType>>,
    func_import_count: u32,
    global_import_count: u32,
    defined_type_indices: Vec<u32>,
    sp: Option<Symbol>,
    limit: Option<Symbol>,
    base: Option<Symbol>,
    suspend: Option<Symbol>,
    overflow: Option<(u32, Option<u32>)>,
    sets_sp: bool,
}

fn scan(module: &[u8]) -> Result<Scanned, String> {
    let mut relocatable = false;
    let mut dwarf = false;
    let mut type_params: Vec<Option<usize>> = Vec::new();
    let mut type_results: Vec<usize> = Vec::new();
    let mut first_parameters = Vec::new();
    let mut func_import_count = 0u32;
    let mut global_import_count = 0u32;
    let mut defined_type_indices: Vec<u32> = Vec::new();
    let mut sp: Option<Symbol> = None;
    let mut limit: Option<Symbol> = None;
    let mut base: Option<Symbol> = None;
    let mut suspend: Option<Symbol> = None;
    let mut overflow: Option<(u32, Option<u32>)> = None;
    let mut defined_globals = 0u32;
    let mut sets_sp = false;

    for payload in Parser::new(0).parse_all(module) {
        let payload = payload.map_err(|error| error.to_string())?;
        match payload {
            Payload::CustomSection(section) => {
                let name = section.name();
                if name == "linking" || name.starts_with("reloc.") {
                    relocatable = true;
                }
                dwarf |= is_dwarf(name);
            }
            Payload::TypeSection(reader) => {
                for group in reader {
                    let group = group.map_err(|error| error.to_string())?;
                    for ty in group.into_types() {
                        match &ty.composite_type.inner {
                            CompositeInnerType::Func(func) => {
                                first_parameters.push(func.params().first().copied());
                                type_results.push(func.results().len());
                                type_params.push(Some(func.params().len()));
                            }
                            _ => {
                                first_parameters.push(None);
                                type_results.push(0);
                                type_params.push(None);
                            }
                        }
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for_each_import(reader, |name, ty| {
                    match ty {
                        TypeRef::Func(type_index) | TypeRef::FuncExact(type_index) => {
                            if name == OVERFLOW {
                                overflow = Some((func_import_count, Some(type_index)));
                            }
                            func_import_count += 1;
                        }
                        TypeRef::Global(global) => {
                            note_global(
                                name,
                                func_index_placeholder(global_import_count),
                                global,
                                &mut sp,
                                &mut limit,
                                &mut base,
                                &mut suspend,
                            )?;
                            global_import_count += 1;
                        }
                        _ => {}
                    }
                    Ok(())
                })?;
            }
            Payload::FunctionSection(reader) => {
                for type_index in reader {
                    defined_type_indices.push(type_index.map_err(|error| error.to_string())?);
                }
            }
            Payload::GlobalSection(reader) => {
                for global in reader {
                    let global = global.map_err(|error| error.to_string())?;
                    let index = global_import_count + defined_globals;
                    // Names of defined globals come from the export section,
                    // which is visited later. Record the type by index now.
                    let _ = index;
                    defined_globals += 1;
                    let _ = global;
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export.map_err(|error| error.to_string())?;
                    match export.kind {
                        ExternalKind::Global => note_named_global(
                            export.name,
                            export.index,
                            &mut sp,
                            &mut limit,
                            &mut base,
                            &mut suspend,
                        ),
                        ExternalKind::Func | ExternalKind::FuncExact => {
                            if export.name == OVERFLOW && overflow.is_none() {
                                overflow = Some((export.index, None));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                if body_sets_stack_pointer(&body, sp.as_ref().map(|symbol| symbol.index))? {
                    sets_sp = true;
                }
            }
            _ => {}
        }
    }
    Ok(Scanned {
        relocatable,
        dwarf,
        type_params,
        type_results,
        first_parameters,
        func_import_count,
        global_import_count,
        defined_type_indices,
        sp,
        limit,
        base,
        suspend,
        overflow,
        sets_sp,
    })
}

fn plan(module: &[u8], allow_add_imports: bool) -> Result<Option<Plan>, String> {
    if !module.starts_with(b"\0asm") {
        return Ok(None);
    }
    let Scanned {
        relocatable,
        dwarf,
        type_params,
        type_results,
        first_parameters,
        func_import_count,
        global_import_count,
        defined_type_indices,
        mut sp,
        mut limit,
        mut base,
        mut suspend,
        overflow,
        sets_sp,
    } = scan(module)?;
    if relocatable || !sets_sp {
        return Ok(None);
    }
    // Export indices name the globals, but their types were not stored.
    // A second walk fills types for defined globals. Imports already have types.
    fill_defined_global_types(module, global_import_count, &mut sp, &mut limit, &mut base, &mut suspend)?;
    let sp = sp.ok_or_else(|| "internal: stack assignments without __stack_pointer".to_string())?;
    let pointer = match sp.ty {
        ValType::I32 => wasm_encoder::ValType::I32,
        ValType::I64 => wasm_encoder::ValType::I64,
        other => return Err(format!("__stack_pointer has unsupported type {other:?}")),
    };
    if !sp.mutable {
        return Err("__stack_pointer is immutable".into());
    }
    if let Some(symbol) = &limit {
        check_pointer_global(STACK_LIMIT, symbol, sp.ty)?;
    }
    if let Some(symbol) = &base {
        check_pointer_global(STACK_BASE, symbol, sp.ty)?;
    }
    if let Some(symbol) = &suspend {
        if symbol.ty != ValType::I32 || !symbol.mutable {
            return Err("__stack_check_suspend must be a mutable i32".into());
        }
    }

    let missing = limit.is_none() || base.is_none() || suspend.is_none() || overflow.is_none();
    let existing = (!missing).then(|| Shape {
        pointer: sp.ty,
        limit: limit.as_ref().unwrap().index,
        base: base.as_ref().unwrap().index,
        suspend: suspend.as_ref().unwrap().index,
        overflow: overflow.unwrap().0,
    });
    if !has_unchecked_assignment(module, sp.index, existing.as_ref())? {
        return Ok(None);
    }
    let sp_is_import = sp.index < global_import_count;
    if missing && !(allow_add_imports && sp_is_import) {
        if allow_add_imports && !sp_is_import {
            return Err(
                "this program sets __stack_pointer but libc has no shadow-stack guard \
                 (__stack_limit, __stack_base, __stack_check_suspend, __kandelo_stack_overflow); \
                 rebuild the Kandelo sysroot"
                    .into(),
            );
        }
        return Ok(None);
    }

    let add_limit = limit.is_none();
    let add_base = base.is_none();
    let add_suspend = suspend.is_none();
    let add_overflow = overflow.is_none();
    let added_globals = u32::from(add_limit) + u32::from(add_base) + u32::from(add_suspend);
    let added_funcs = u32::from(add_overflow);

    let mut next_global = global_import_count;
    let limit_index = take_or_add(&mut limit, &mut next_global, add_limit);
    let base_index = take_or_add(&mut base, &mut next_global, add_base);
    let suspend_index = take_or_add(&mut suspend, &mut next_global, add_suspend);
    // Imported globals keep their indices. Defined globals shift by the
    // imports appended after the existing import block.
    let shift_global = |index: u32| {
        if index >= global_import_count {
            index + added_globals
        } else {
            index
        }
    };
    let sp_index = shift_global(sp.index);
    let limit_index = if add_limit { limit_index } else { shift_global(limit_index) };
    let base_index = if add_base { base_index } else { shift_global(base_index) };
    let suspend_index = if add_suspend {
        suspend_index
    } else {
        shift_global(suspend_index)
    };

    let guard_type = type_params
        .iter()
        .zip(type_results.iter())
        .zip(first_parameters.iter())
        .position(|((params, results), first)| params == &Some(1) && *results == 0 && *first == Some(sp.ty))
        .map(|index| index as u32);
    let add_guard_type = add_overflow && guard_type.is_none();
    let guard_type = guard_type.unwrap_or(type_params.len() as u32);

    let overflow_index = if add_overflow {
        func_import_count
    } else {
        let (index, imported_type) = overflow.unwrap();
        let type_index = if let Some(type_index) = imported_type {
            type_index
        } else if index >= func_import_count {
            *defined_type_indices
                .get((index - func_import_count) as usize)
                .ok_or_else(|| format!("__kandelo_stack_overflow index {index} has no function type"))?
        } else {
            return Err("__kandelo_stack_overflow import has no type".into());
        };
        let params = type_params.get(type_index as usize).copied().flatten();
        let results = type_results.get(type_index as usize).copied();
        let first = first_parameters.get(type_index as usize).copied().flatten();
        if params != Some(1) || first != Some(sp.ty) || results != Some(0) {
            return Err("__kandelo_stack_overflow must take the failed stack pointer".into());
        }
        if index >= func_import_count {
            index + added_funcs
        } else {
            index
        }
    };

    let param_counts = defined_type_indices
        .into_iter()
        .map(|type_index| {
            type_params
                .get(type_index as usize)
                .copied()
                .flatten()
                .ok_or_else(|| format!("function type {type_index} is not a function type"))
                .map(|count| count as u32)
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Some(Plan {
        dwarf,
        old_sp: sp.index,
        existing,
        sp: sp_index,
        limit: limit_index,
        base: base_index,
        suspend: suspend_index,
        overflow: overflow_index,
        pointer,
        added_funcs,
        added_globals,
        old_func_imports: func_import_count,
        old_global_imports: global_import_count,
        param_counts,
        add_guard_type,
        guard_type,
        add_limit,
        add_base,
        add_suspend,
        add_overflow,
    }))
}

fn func_index_placeholder(index: u32) -> u32 {
    index
}

fn note_global(
    name: &str,
    index: u32,
    global: GlobalType,
    sp: &mut Option<Symbol>,
    limit: &mut Option<Symbol>,
    base: &mut Option<Symbol>,
    suspend: &mut Option<Symbol>,
) -> Result<(), String> {
    let symbol = Symbol {
        index,
        ty: global.content_type,
        mutable: global.mutable,
    };
    let slot = match name {
        STACK_POINTER => sp,
        STACK_LIMIT => limit,
        STACK_BASE => base,
        STACK_SUSPEND => suspend,
        _ => return Ok(()),
    };
    if slot.is_some() {
        return Err(format!("{name} is defined more than once"));
    }
    *slot = Some(symbol);
    Ok(())
}

fn note_named_global(
    name: &str,
    index: u32,
    sp: &mut Option<Symbol>,
    limit: &mut Option<Symbol>,
    base: &mut Option<Symbol>,
    suspend: &mut Option<Symbol>,
) {
    let slot = match name {
        STACK_POINTER => sp,
        STACK_LIMIT => limit,
        STACK_BASE => base,
        STACK_SUSPEND => suspend,
        _ => return,
    };
    if slot.is_none() {
        // Type is filled by fill_defined_global_types. Mutable is assumed
        // until that walk; an immutable stack pointer is rejected there.
        *slot = Some(Symbol {
            index,
            ty: ValType::I32,
            mutable: true,
        });
    }
}

fn fill_defined_global_types(
    module: &[u8],
    global_import_count: u32,
    sp: &mut Option<Symbol>,
    limit: &mut Option<Symbol>,
    base: &mut Option<Symbol>,
    suspend: &mut Option<Symbol>,
) -> Result<(), String> {
    let mut defined = Vec::new();
    for payload in Parser::new(0).parse_all(module) {
        let Payload::GlobalSection(reader) = payload.map_err(|error| error.to_string())? else {
            continue;
        };
        for global in reader {
            let global = global.map_err(|error| error.to_string())?;
            defined.push(global.ty);
        }
    }
    for slot in [sp, limit, base, suspend] {
        let Some(symbol) = slot.as_mut() else {
            continue;
        };
        if symbol.index >= global_import_count {
            let defined_index = (symbol.index - global_import_count) as usize;
            let ty = defined.get(defined_index).copied().ok_or_else(|| {
                format!("global {} is outside the global section", symbol.index)
            })?;
            symbol.ty = ty.content_type;
            symbol.mutable = ty.mutable;
        }
    }
    Ok(())
}

fn take_or_add(symbol: &mut Option<Symbol>, next: &mut u32, add: bool) -> u32 {
    if add {
        let index = *next;
        *next += 1;
        index
    } else {
        symbol.take().map(|symbol| symbol.index).unwrap_or(0)
    }
}

fn check_pointer_global(name: &str, symbol: &Symbol, pointer: ValType) -> Result<(), String> {
    if symbol.ty != pointer || !symbol.mutable {
        return Err(format!(
            "{name} must be a mutable global with the same type as __stack_pointer"
        ));
    }
    Ok(())
}

fn for_each_import(
    reader: wasmparser::ImportSectionReader<'_>,
    mut visit: impl FnMut(&str, TypeRef) -> Result<(), String>,
) -> Result<(), String> {
    for group in reader {
        let group = group.map_err(|error| error.to_string())?;
        match group {
            Imports::Single(_, import) => visit(import.name, import.ty)?,
            Imports::Compact1 { items, .. } => {
                for item in items {
                    let item = item.map_err(|error| error.to_string())?;
                    visit(item.name, item.ty)?;
                }
            }
            Imports::Compact2 { ty, names, .. } => {
                for name in names {
                    visit(name.map_err(|error| error.to_string())?, ty)?;
                }
            }
        }
    }
    Ok(())
}

fn has_unchecked_assignment(module: &[u8], sp: u32, shape: Option<&Shape>) -> Result<bool, String> {
    for payload in Parser::new(0).parse_all(module) {
        let Payload::CodeSectionEntry(body) = payload.map_err(|error| error.to_string())? else {
            continue;
        };
        if !unchecked_assignments(&body, sp, shape)?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Positions, in instructions from the start of the body, of the
/// assignments that need a check.
fn unchecked_assignments(
    body: &FunctionBody<'_>,
    sp: u32,
    shape: Option<&Shape>,
) -> Result<Vec<usize>, String> {
    let mut unchecked = Unchecked::new(sp, shape);
    let mut positions = Vec::new();
    let mut reader = body.get_operators_reader().map_err(|error| error.to_string())?;
    let mut index = 0usize;
    while !reader.eof() {
        let op = reader.read().map_err(|error| error.to_string())?;
        if unchecked.visit(&op) {
            positions.push(index);
        }
        index += 1;
    }
    Ok(positions)
}

fn body_sets_stack_pointer(body: &FunctionBody<'_>, sp: Option<u32>) -> Result<bool, String> {
    let Some(sp) = sp else {
        return Ok(false);
    };
    let mut reader = body.get_operators_reader().map_err(|error| error.to_string())?;
    while !reader.eof() {
        let op = reader.read().map_err(|error| error.to_string())?;
        if let Operator::GlobalSet { global_index } = op {
            if global_index == sp {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

impl Encoder<'_> {
    fn emit_type(&mut self, types: &mut TypeSection) {
        if self.plan.add_guard_type && !self.type_emitted {
            types.ty().function([self.plan.pointer], []);
            self.type_emitted = true;
        }
    }

    fn emit_added_imports(&self, imports: &mut wasm_encoder::ImportSection) {
        let pointer = wasm_encoder::GlobalType {
            val_type: self.plan.pointer,
            mutable: true,
            shared: false,
        };
        let suspend = wasm_encoder::GlobalType {
            val_type: wasm_encoder::ValType::I32,
            mutable: true,
            shared: false,
        };
        if self.plan.add_limit {
            imports.import(ENV, STACK_LIMIT, EntityType::Global(pointer));
        }
        if self.plan.add_base {
            imports.import(ENV, STACK_BASE, EntityType::Global(pointer));
        }
        if self.plan.add_suspend {
            imports.import(ENV, STACK_SUSPEND, EntityType::Global(suspend));
        }
        if self.plan.add_overflow {
            imports.import(ENV, OVERFLOW, EntityType::Function(self.plan.guard_type));
        }
    }

    fn emit_check(&self, function: &mut Function, temporary: u32) {
        let (sub, greater, eqz) = match self.plan.pointer {
            wasm_encoder::ValType::I64 => (Instruction::I64Sub, Instruction::I64GtU, Instruction::I64Eqz),
            _ => (Instruction::I32Sub, Instruction::I32GtU, Instruction::I32Eqz),
        };
        // Unsigned distance from the lower bound also catches a wrapped
        // subtraction. Only an out-of-range move reads the longjmp flag.
        function.instruction(&Instruction::LocalTee(temporary));
        function.instruction(&Instruction::GlobalGet(self.plan.limit));
        function.instruction(&sub);
        function.instruction(&Instruction::GlobalGet(self.plan.base));
        function.instruction(&Instruction::GlobalGet(self.plan.limit));
        function.instruction(&sub);
        function.instruction(&greater);
        function.instruction(&Instruction::If(BlockType::Empty));
        function.instruction(&Instruction::GlobalGet(self.plan.suspend));
        function.instruction(&Instruction::I32Eqz);
        function.instruction(&Instruction::GlobalGet(self.plan.base));
        function.instruction(&eqz);
        function.instruction(&Instruction::I32Eqz);
        function.instruction(&Instruction::I32And);
        function.instruction(&Instruction::If(BlockType::Empty));
        function.instruction(&Instruction::LocalGet(temporary));
        function.instruction(&Instruction::Call(self.plan.overflow));
        function.instruction(&Instruction::Unreachable);
        function.instruction(&Instruction::End);
        function.instruction(&Instruction::End);
        function.instruction(&Instruction::LocalGet(temporary));
        function.instruction(&Instruction::GlobalSet(self.plan.sp));
    }

}

impl Reencode for Encoder<'_> {
    type Error = String;

    fn function_index(&mut self, index: u32) -> Result<u32, ReencodeError<String>> {
        let shift = if index >= self.plan.old_func_imports {
            self.plan.added_funcs
        } else {
            0
        };
        Ok(index + shift)
    }

    fn global_index(&mut self, index: u32) -> Result<u32, ReencodeError<String>> {
        let shift = if index >= self.plan.old_global_imports {
            self.plan.added_globals
        } else {
            0
        };
        Ok(index + shift)
    }

    fn parse_type_section(
        &mut self,
        types: &mut TypeSection,
        reader: wasmparser::TypeSectionReader<'_>,
    ) -> Result<(), ReencodeError<String>> {
        reencode_utils::parse_type_section(self, types, reader)?;
        self.emit_type(types);
        Ok(())
    }

    fn parse_import_section(
        &mut self,
        imports: &mut wasm_encoder::ImportSection,
        reader: wasmparser::ImportSectionReader<'_>,
    ) -> Result<(), ReencodeError<String>> {
        reencode_utils::parse_import_section(self, imports, reader)?;
        self.emit_added_imports(imports);
        Ok(())
    }

    fn parse_custom_section(
        &mut self,
        module: &mut Module,
        section: wasmparser::CustomSectionReader<'_>,
    ) -> Result<(), ReencodeError<String>> {
        // Moved and put back by `finish`.
        if is_dwarf(section.name()) {
            return Ok(());
        }
        reencode_utils::parse_custom_section(self, module, section)
    }

    fn intersperse_section_hook(
        &mut self,
        module: &mut Module,
        _after: Option<wasm_encoder::SectionId>,
        before: Option<wasm_encoder::SectionId>,
    ) -> Result<(), ReencodeError<String>> {
        let next = before.map(|section| section as u8).unwrap_or(255);
        // Type section id is 1. Emit a missing type section before imports.
        if self.plan.add_guard_type && !self.type_emitted && next > 1 {
            let mut types = TypeSection::new();
            self.emit_type(&mut types);
            module.section(&types);
        }
        Ok(())
    }

    fn parse_function_body(
        &mut self,
        code: &mut CodeSection,
        body: FunctionBody<'_>,
    ) -> Result<(), ReencodeError<String>> {
        let function_index = self.body_index;
        self.body_index += 1;
        let range = body.range();
        let start = code.byte_len();
        let mut offsets = OffsetMap::default();
        let unchecked = unchecked_assignments(&body, self.plan.old_sp, self.plan.existing.as_ref())
            .map_err(ReencodeError::UserError)?;
        // Every body is re-encoded. That also shortens the padded LEBs
        // wasm-ld leaves without a post-link optimizer.
        let params = self
            .plan
            .param_counts
            .get(function_index)
            .copied()
            .ok_or_else(|| {
                ReencodeError::UserError(format!(
                    "code section has no type for function {function_index}"
                ))
            })?;
        let mut declared = 0u32;
        let mut locals = Vec::new();
        for local in body.get_locals_reader()? {
            let (count, ty) = local?;
            declared += count;
            locals.push((count, self.val_type(ty)?));
        }
        if !unchecked.is_empty() {
            locals.push((1, self.plan.pointer));
        }
        let temporary = params + declared;
        let mut function = Function::new(locals);
        // Positions in `function` until its length prefix is known.
        let mut moved = Vec::new();
        let mut reader = body.get_operators_reader()?;
        let mut unchecked = unchecked.into_iter().peekable();
        let mut index = 0usize;
        while !reader.eof() {
            let old = reader.original_position();
            moved.push((old as u64, function.byte_len() as u64));
            let op = reader.read()?;
            if unchecked.next_if_eq(&index).is_some() {
                self.emit_check(&mut function, temporary);
            } else {
                function.instruction(&self.instruction(op)?);
            }
            index += 1;
        }
        let length = function.byte_len();
        let content = (start + leb_len(length)) as u64;
        offsets.push(range.start as u64, content);
        for (old, new) in moved {
            offsets.push(old, content + new);
        }
        offsets.push(range.end as u64, content + length as u64);
        code.function(&function);
        self.bodies.push(offsets);
        Ok(())
    }
}

/// Join per-body breakpoints, placed in the finished module.
fn join_offsets(input: &[u8], output: &[u8], bodies: &[OffsetMap]) -> Result<OffsetMap, String> {
    let (old_code, _) = code_entries(input)?;
    let (new_code, new_entries) = code_entries(output)?;
    let mut offsets = OffsetMap::default();
    if let (Some(old), Some(new)) = (&old_code, &new_code) {
        offsets.push(old.start as u64, new.start as u64);
    }
    for body in bodies {
        for &(old, new) in &body.points {
            offsets.push(old, new_entries + new);
        }
    }
    Ok(offsets)
}

/// The Code section's payload range, and where its first entry starts.
fn code_entries(module: &[u8]) -> Result<(Option<std::ops::Range<usize>>, u64), String> {
    for payload in Parser::new(0).parse_all(module) {
        if let Payload::CodeSectionStart { count, range, .. } =
            payload.map_err(|error| error.to_string())?
        {
            // The entries follow the entry count, which the encoder writes
            // in its shortest form.
            return Ok((Some(range.clone()), (range.start + leb_len(count as usize)) as u64));
        }
    }
    Ok((None, 0))
}

fn leb_len(mut value: usize) -> usize {
    let mut length = 1;
    while value >= 0x80 {
        value >>= 7;
        length += 1;
    }
    length
}

fn show_reencode(error: ReencodeError<String>) -> String {
    match error {
        ReencodeError::ParseError(error) => display_parse(error),
        ReencodeError::UserError(error) => error,
        other => other.to_string(),
    }
}

fn display_parse(error: BinaryReaderError) -> String {
    let mut text = String::new();
    let _ = write!(&mut text, "{error}");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wat(source: &str) -> Vec<u8> {
        wat::parse_str(source).expect("wat")
    }

    #[test]
    fn leaves_a_module_without_a_shadow_stack_unchanged() {
        let module = wat("(module (func (export \"f\") nop))");
        assert!(guard_stack_pointer(&module, true).unwrap().is_none());
    }

    #[test]
    fn rejects_a_defined_stack_pointer_without_the_guard_symbols() {
        let module = wat(
            r#"
            (module
              (global (export "__stack_pointer") (mut i32) (i32.const 8))
              (func (export "f")
                i32.const 0
                global.set 0))
            "#,
        );
        let error = guard_stack_pointer(&module, true).unwrap_err();
        assert!(error.contains("rebuild the Kandelo sysroot"), "{error}");
    }

    #[test]
    fn checks_before_committing_the_stack_pointer() {
        let module = behaviour_fixture();
        let guarded = guard_stack_pointer(&module, true).unwrap().expect("rewritten");
        run_behaviour(&guarded, "inline");
        // DWARF changes nothing about the check.
        let with_dwarf = with_dwarf(&module, 4, 4);
        let moved = guard(&with_dwarf, true).unwrap().expect("rewritten");
        assert_eq!(moved.dwarf_removed, None);
        run_behaviour(&moved.module, "dwarf");
    }

    fn behaviour_fixture() -> Vec<u8> {
        wat(
            r#"
            (module
              (memory (export "memory") 1)
              (global (export "__stack_pointer") (mut i32) (i32.const 1000))
              (global (export "__stack_limit") (mut i32) (i32.const 100))
              (global (export "__stack_base") (mut i32) (i32.const 1000))
              (global (export "__stack_check_suspend") (mut i32) (i32.const 0))
              (func (export "__kandelo_stack_overflow") (param i32))
              (func (export "f") (param i32)
                local.get 0
                global.set 0
                global.get 0
                i32.const 7
                i32.store))
            "#,
        )
    }

    fn run_behaviour(guarded: &[u8], form: &str) {
        let path = std::env::temp_dir().join(format!(
            "kandelo-stack-check-{}-{form}.wasm",
            std::process::id()
        ));
        std::fs::write(&path, guarded).unwrap();
        let script = r#"
          const fs = require("fs");
          const bytes = fs.readFileSync(process.argv[1]);
          const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes));
          const memory = new Uint8Array(instance.exports.memory.buffer);
          const pointer = instance.exports.__stack_pointer;
          const suspend = instance.exports.__stack_check_suspend;
          function attempt(value) {
            memory.fill(0xab);
            const before = pointer.value;
            try {
              instance.exports.f(value);
              return { trapped: false, pointer: pointer.value, memory: memory[value] };
            } catch (error) {
              return { trapped: true, pointer: pointer.value, before, untouched: memory.every((byte) => byte === 0xab) };
            }
          }
          const below = attempt(50);
          const inside = attempt(200);
          const above = attempt(2000);
          const atLimit = attempt(100);
          suspend.value = 1;
          const suspended = attempt(50);
          if (!below.trapped || below.pointer !== 1000 || !below.untouched) {
            throw new Error("below-limit write was committed " + JSON.stringify(below));
          }
          if (inside.trapped || inside.pointer !== 200 || inside.memory !== 7) {
            throw new Error("in-range assignment did not store " + JSON.stringify(inside));
          }
          if (!above.trapped || above.pointer !== 200 || !above.untouched) {
            throw new Error("above-base assignment was committed " + JSON.stringify(above));
          }
          if (atLimit.trapped || atLimit.pointer !== 100) {
            throw new Error("the limit itself must be a legal pointer " + JSON.stringify(atLimit));
          }
          if (suspended.trapped || suspended.pointer !== 50) {
            throw new Error("suspend must allow the assignment " + JSON.stringify(suspended));
          }
          instance.exports.__stack_base.value = 0;
          suspend.value = 0;
          const unpublished = attempt(50);
          if (unpublished.trapped || unpublished.pointer !== 50) {
            throw new Error("an unpublished window must allow the assignment " + JSON.stringify(unpublished));
          }
          console.log("ok");
        "#;
        let output = std::process::Command::new("node")
            .arg("-e")
            .arg(script)
            .arg(&path)
            .output()
            .expect("node");
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn adds_env_imports_for_a_side_module() {
        let module = wat(
            r#"
            (module
              (import "env" "__stack_pointer" (global $sp (mut i32)))
              (func (export "f")
                i32.const 1
                global.set $sp))
            "#,
        );
        let guarded = guard_stack_pointer(&module, true).unwrap().expect("rewritten");
        let mut names = Vec::new();
        for payload in Parser::new(0).parse_all(&guarded) {
            let Payload::ImportSection(reader) = payload.unwrap() else {
                continue;
            };
            for_each_import(reader, |name, _| {
                names.push(name.to_string());
                Ok(())
            })
            .unwrap();
        }
        for required in [STACK_LIMIT, STACK_BASE, STACK_SUSPEND, OVERFLOW] {
            assert!(names.iter().any(|name| name == required), "{names:?}");
        }
        assert!(guard_stack_pointer(&module, false).unwrap().is_none());
        // The added imports now carry the check, so a second pass (the
        // preparation after a side module's SDK link) leaves it alone.
        assert!(guard_stack_pointer(&guarded, true).unwrap().is_none());
        assert!(guard_stack_pointer(&guarded, false).unwrap().is_none());
    }

    fn program(pointer: &str) -> Vec<u8> {
        wat(&format!(
            r#"
            (module
              (global (export "__stack_pointer") (mut {pointer}) ({pointer}.const 1000))
              (global (export "__stack_limit") (mut {pointer}) ({pointer}.const 100))
              (global (export "__stack_base") (mut {pointer}) ({pointer}.const 1000))
              (global (export "__stack_check_suspend") (mut i32) (i32.const 0))
              (func (export "__kandelo_stack_overflow") (param {pointer}))
              (func (export "f") (param {pointer})
                (local {pointer})
                global.get 0
                {pointer}.const 16
                {pointer}.sub
                global.set 0
                local.get 0
                drop
                global.get 0
                {pointer}.const 16
                {pointer}.add
                global.set 0)
              (func (export "g")
                global.get 0
                global.set 0))
            "#
        ))
    }

    /// `(global.set __stack_pointer, call __kandelo_stack_overflow)` counts.
    fn counts(module: &[u8]) -> (usize, usize) {
        let (mut sets, mut calls) = (0, 0);
        for payload in Parser::new(0).parse_all(module) {
            let Payload::CodeSectionEntry(body) = payload.unwrap() else {
                continue;
            };
            let mut reader = body.get_operators_reader().unwrap();
            while !reader.eof() {
                match reader.read().unwrap() {
                    Operator::GlobalSet { global_index: 0 } => sets += 1,
                    Operator::Call { function_index: 0 } => calls += 1,
                    _ => {}
                }
            }
        }
        (sets, calls)
    }

    #[test]
    fn a_guarded_module_keeps_one_check_per_assignment() {
        for pointer in ["i32", "i64"] {
            let module = program(pointer);
            assert_eq!(counts(&module), (3, 0));
            let guarded = guard_stack_pointer(&module, false).unwrap().expect("rewritten");
            assert_eq!(counts(&guarded), (3, 3), "{pointer}");
            for allow_add_imports in [false, true] {
                assert!(
                    guard_stack_pointer(&guarded, allow_add_imports)
                        .unwrap()
                        .is_none(),
                    "{pointer} was checked twice"
                );
            }
        }
    }

    #[test]
    fn only_assignments_without_a_check_are_guarded() {
        // `g` comes from a module guarded earlier; `h` was added later.
        let guarded = guard_stack_pointer(&program("i32"), false).unwrap().unwrap();
        let mut text = wasmprinter::print_bytes(&guarded).unwrap();
        let end = text.rfind(')').unwrap();
        text.insert_str(end, "(func (export \"h\") global.get 0 global.set 0)");
        let mixed = wat(&text);
        assert_eq!(counts(&mixed), (4, 3));
        let again = guard_stack_pointer(&mixed, false).unwrap().expect("h is unchecked");
        assert_eq!(counts(&again), (4, 4));
        assert!(guard_stack_pointer(&again, false).unwrap().is_none());
    }

    /// Every input instruction maps to the start of the same instruction,
    /// or of the check that replaced it.
    #[test]
    fn offsets_follow_every_instruction() {
        fn instructions(module: &[u8]) -> Vec<(u64, String)> {
            let mut list = Vec::new();
            for payload in Parser::new(0).parse_all(module) {
                let Payload::CodeSectionEntry(body) = payload.unwrap() else {
                    continue;
                };
                let mut reader = body.get_operators_reader().unwrap();
                while !reader.eof() {
                    let offset = reader.original_position() as u64;
                    list.push((offset, format!("{:?}", reader.read().unwrap())));
                }
            }
            list
        }
        for (allow_add_imports, module) in [
            (false, program("i32")),
            (false, program("i64")),
            // Padded indices shrink as the bodies are re-encoded.
            (false, pad_global_sets(&program("i32"))),
            // Adds imports, so every index and the Code section move.
            (
                true,
                wat(r#"
                (module
                  (import "env" "__stack_pointer" (global $sp (mut i32)))
                  (func $a (export "a") (param i32) (result i32)
                    global.get $sp
                    i32.const 32
                    i32.sub
                    global.set $sp
                    local.get 0
                    call $b)
                  (func $b (param i32) (result i32)
                    local.get 0))
                "#),
            ),
        ] {
            let Guarded { module: output, offsets, .. } =
                guard(&module, allow_add_imports).unwrap().unwrap();
            let after: std::collections::BTreeMap<u64, String> =
                instructions(&output).into_iter().collect();
            for (offset, op) in instructions(&module) {
                let moved = after
                    .get(&offsets.translate(offset))
                    .unwrap_or_else(|| panic!("{op} at {offset} moved inside an instruction"));
                if op.starts_with("GlobalSet { global_index: 0 }") {
                    assert!(moved.starts_with("LocalTee"), "{op} -> {moved}");
                } else if !allow_add_imports {
                    assert_eq!(&op, moved);
                } else {
                    assert_eq!(op.split(' ').next(), moved.split(' ').next());
                }
            }
        }
    }

    fn custom_names(module: &[u8]) -> Vec<String> {
        Parser::new(0)
            .parse_all(module)
            .filter_map(|payload| match payload.unwrap() {
                Payload::CustomSection(section) => Some(section.name().to_string()),
                _ => None,
            })
            .collect()
    }

    /// Write `value` as an unsigned LEB filling exactly `slot`, if it fits.
    fn write_padded_leb(slot: &mut [u8], mut value: u32) -> bool {
        let Some((last, rest)) = slot.split_last_mut() else {
            return false;
        };
        for byte in rest {
            *byte = (value & 0x7f) as u8 | 0x80;
            value >>= 7;
        }
        if value > 0x7f {
            return false;
        }
        *last = value as u8;
        true
    }

    /// Re-encode `global.get`/`global.set`/`call` indices as padded 5-byte
    /// LEBs, the way wasm-ld writes relocated indices into a `-g` link.
    fn pad_global_sets(module: &[u8]) -> Vec<u8> {
        struct Pad;
        impl Reencode for Pad {
            type Error = String;
            fn parse_function_body(
                &mut self,
                code: &mut CodeSection,
                body: FunctionBody<'_>,
            ) -> Result<(), ReencodeError<String>> {
                let mut locals = Vec::new();
                for local in body.get_locals_reader()? {
                    let (count, ty) = local?;
                    locals.push((count, self.val_type(ty)?));
                }
                let mut function = Function::new(locals);
                let mut reader = body.get_operators_reader()?;
                while !reader.eof() {
                    let (opcode, index) = match reader.read()? {
                        Operator::GlobalGet { global_index } => (0x23, global_index),
                        Operator::GlobalSet { global_index } => (0x24, global_index),
                        Operator::Call { function_index } => (0x10, function_index),
                        op => {
                            function.instruction(&self.instruction(op)?);
                            continue;
                        }
                    };
                    let mut bytes = [opcode, 0, 0, 0, 0, 0];
                    assert!(write_padded_leb(&mut bytes[1..], index));
                    function.raw(bytes);
                }
                code.function(&function);
                Ok(())
            }
        }
        let mut output = Module::new();
        reencode_utils::parse_core_module(&mut Pad, &mut output, Parser::new(0), module).unwrap();
        output.finish()
    }

    fn side_module() -> Vec<u8> {
        wat(r#"
            (module
              (import "env" "__stack_pointer" (global $sp (mut i32)))
              (global $mine (mut i32) (i32.const 0))
              (func $a (export "a") (param i32) (result i32)
                global.get $sp
                i32.const 32
                i32.sub
                global.set $sp
                global.get $mine
                drop
                local.get 0
                call $b)
              (func $b (param i32) (result i32)
                local.get 0))
            "#)
    }

    /// Each body's `(start, end, instruction starts)`, relative to the Code
    /// section's contents, as DWARF counts.
    fn code_layout(module: &[u8]) -> Vec<(u64, u64, Vec<u64>)> {
        let (code, _) = code_entries(module).unwrap();
        let base = code.unwrap().start as u64;
        let mut bodies = Vec::new();
        for payload in Parser::new(0).parse_all(module) {
            if let Payload::CodeSectionEntry(body) = payload.unwrap() {
                let range = body.range();
                let mut starts = Vec::new();
                let mut reader = body.get_operators_reader().unwrap();
                while !reader.eof() {
                    starts.push(reader.original_position() as u64 - base);
                    reader.read().unwrap();
                }
                bodies.push((range.start as u64 - base, range.end as u64 - base, starts));
            }
        }
        bodies
    }

    /// `module` with DWARF the way a compiler writes it for Wasm: one unit
    /// with a line row at every instruction, the unit's code as a range
    /// list, a subprogram per body with a `data4` high_pc, and a variable
    /// whose location list covers each body. A trailing custom section
    /// checks that DWARF goes back where it was.
    fn with_dwarf(module: &[u8], version: u16, address_size: u8) -> Vec<u8> {
        use gimli::write::{
            Address, AttributeValue, DwarfUnit, EndianVec, Expression, LineProgram, LineString,
            Location, LocationList, Range, RangeList, Sections,
        };
        let encoding = gimli::Encoding {
            format: gimli::Format::Dwarf32,
            version,
            address_size,
        };
        let name = || LineString::String(b"guard.c".to_vec());
        let mut dwarf = DwarfUnit::new(encoding);
        let mut program = LineProgram::new(
            encoding,
            Default::default(),
            LineString::String(b"/src".to_vec()),
            None,
            name(),
            None,
        );
        let directory = program.default_directory();
        let file = program.add_file(name(), directory, None);
        let bodies = code_layout(module);
        for (index, (start, end, starts)) in bodies.iter().enumerate() {
            program.begin_sequence(Some(Address::Constant(*start)));
            for (row, at) in starts.iter().enumerate() {
                program.row().address_offset = at - start;
                program.row().file = file;
                program.row().line = (100 * index + row + 1) as u64;
                program.row().column = row as u64 % 7;
                program.generate_row();
            }
            program.end_sequence(end - start);
        }
        dwarf.unit.line_program = program;
        let ranges = dwarf.unit.ranges.add(RangeList(
            bodies
                .iter()
                .enumerate()
                .map(|(index, (start, end, _))| match index % 2 {
                    0 => Range::OffsetPair { begin: *start, end: *end },
                    _ => Range::StartLength { begin: Address::Constant(*start), length: end - start },
                })
                .collect(),
        ));
        let root = dwarf.unit.root();
        let unit = dwarf.unit.get_mut(root);
        unit.set(gimli::DW_AT_name, AttributeValue::String(b"guard.c".to_vec()));
        unit.set(gimli::DW_AT_low_pc, AttributeValue::Address(Address::Constant(0)));
        unit.set(gimli::DW_AT_ranges, AttributeValue::RangeListRef(ranges));
        for (start, end, _) in &bodies {
            let mut expression = Expression::new();
            expression.op_wasm_local(0);
            let locations = dwarf.unit.locations.add(LocationList(vec![
                Location::OffsetPair { begin: *start, end: start + 1, data: expression.clone() },
                Location::StartEnd {
                    begin: Address::Constant(start + 1),
                    end: Address::Constant(*end),
                    data: expression,
                },
            ]));
            let function = dwarf.unit.add(root, gimli::DW_TAG_subprogram);
            let entry = dwarf.unit.get_mut(function);
            entry.set(gimli::DW_AT_low_pc, AttributeValue::Address(Address::Constant(*start)));
            entry.set(gimli::DW_AT_high_pc, AttributeValue::Data4((end - start) as u32));
            let variable = dwarf.unit.add(function, gimli::DW_TAG_variable);
            dwarf
                .unit
                .get_mut(variable)
                .set(gimli::DW_AT_location, AttributeValue::LocationListRef(locations));
        }
        let mut sections = Sections::new(EndianVec::new(gimli::LittleEndian));
        dwarf.write(&mut sections).unwrap();
        let mut output = module.to_vec();
        sections
            .for_each(|id, data| -> Result<(), ()> {
                if !data.slice().is_empty() {
                    output = with_section(&output, id.name(), data.slice());
                }
                Ok(())
            })
            .unwrap();
        with_section(&output, "after", b"kept")
    }

    fn with_section(module: &[u8], name: &str, data: &[u8]) -> Vec<u8> {
        use wasm_encoder::Encode;
        let mut module = module.to_vec();
        module.push(0);
        wasm_encoder::CustomSection {
            name: name.into(),
            data: data.into(),
        }
        .encode(&mut module);
        module
    }

    type Slice<'a> = gimli::EndianSlice<'a, gimli::LittleEndian>;

    fn read_dwarf(module: &[u8]) -> gimli::Dwarf<Slice<'_>> {
        let mut found = std::collections::HashMap::new();
        for payload in Parser::new(0).parse_all(module) {
            if let Payload::CustomSection(section) = payload.unwrap() {
                found.insert(section.name().to_string(), section.data());
            }
        }
        gimli::Dwarf::load(|id| -> Result<Slice<'_>, gimli::Error> {
            Ok(gimli::EndianSlice::new(
                found.get(id.name()).copied().unwrap_or_default(),
                gimli::LittleEndian,
            ))
        })
        .unwrap()
    }

    /// Every range, location list entry and line row of `after` is the one
    /// in `before`, moved through `offsets`. Returns how many were compared.
    fn assert_dwarf_moved(before: &[u8], after: &[u8], offsets: &OffsetMap) -> usize {
        let old_code = code_entries(before).unwrap().0.unwrap().start as u64;
        let new_code = code_entries(after).unwrap().0.unwrap().start as u64;
        let map = |address: u64| match address {
            0 => 0,
            address => offsets.translate(old_code + address) - new_code,
        };
        let (a, b) = (read_dwarf(before), read_dwarf(after));
        let mut compared = 0;
        let (mut units_a, mut units_b) = (a.units(), b.units());
        while let Some(header_a) = units_a.next().unwrap() {
            let header_b = units_b.next().unwrap().expect("same units");
            let (unit_a, unit_b) = (a.unit(header_a).unwrap(), b.unit(header_b).unwrap());
            let (mut entries_a, mut entries_b) = (unit_a.entries(), unit_b.entries());
            while let Some((_, entry_a)) = entries_a.next_dfs().unwrap() {
                let (_, entry_b) = entries_b.next_dfs().unwrap().expect("same entries");
                assert_eq!(entry_a.tag(), entry_b.tag());
                let mut ranges_a = a.die_ranges(&unit_a, entry_a).unwrap();
                let mut ranges_b = b.die_ranges(&unit_b, entry_b).unwrap();
                while let Some(range) = ranges_a.next().unwrap() {
                    let moved = ranges_b.next().unwrap().expect("same ranges");
                    assert_eq!((map(range.begin), map(range.end)), (moved.begin, moved.end));
                    compared += 1;
                }
                assert!(ranges_b.next().unwrap().is_none());
                let (mut attrs_a, mut attrs_b) = (entry_a.attrs(), entry_b.attrs());
                while let Some(attr_a) = attrs_a.next().unwrap() {
                    let attr_b = attrs_b.next().unwrap().expect("same attributes");
                    let lists = (
                        a.attr_locations(&unit_a, attr_a.value()).unwrap(),
                        b.attr_locations(&unit_b, attr_b.value()).unwrap(),
                    );
                    if let (Some(mut list_a), Some(mut list_b)) = lists {
                        while let Some(location) = list_a.next().unwrap() {
                            let moved = list_b.next().unwrap().expect("same locations");
                            assert_eq!(
                                (map(location.range.begin), map(location.range.end), location.data.0),
                                (moved.range.begin, moved.range.end, moved.data.0)
                            );
                            compared += 1;
                        }
                        assert!(list_b.next().unwrap().is_none());
                    }
                }
            }
            let (program_a, program_b) = (unit_a.line_program.clone(), unit_b.line_program.clone());
            if let (Some(program_a), Some(program_b)) = (program_a, program_b) {
                let (mut rows_a, mut rows_b) = (program_a.rows(), program_b.rows());
                while let Some((_, row)) = rows_a.next_row().unwrap() {
                    let row = (map(row.address()), row.line(), row.column(), row.file_index(), row.end_sequence());
                    let (_, moved) = rows_b.next_row().unwrap().expect("same rows");
                    let moved = (moved.address(), moved.line(), moved.column(), moved.file_index(), moved.end_sequence());
                    assert_eq!(row, moved);
                    compared += 1;
                }
                assert!(rows_b.next_row().unwrap().is_none());
            }
        }
        assert!(units_b.next().unwrap().is_none());
        compared
    }

    #[test]
    fn dwarf_moves_with_the_code() {
        for version in [4, 5] {
            for (name, allow_add_imports, module, address_size) in [
                ("i32", false, program("i32"), 4),
                ("i64", false, program("i64"), 8),
                // Padded indices shrink as the bodies are re-encoded.
                ("padded", false, pad_global_sets(&program("i32")), 4),
                // Added imports move every index and the Code section.
                ("side module", true, side_module(), 4),
            ] {
                let module = with_dwarf(&module, version, address_size);
                let case = format!("DWARF {version}, {name}");
                let lists = match version {
                    4 => [".debug_ranges", ".debug_loc"],
                    _ => [".debug_rnglists", ".debug_loclists"],
                };
                let names = custom_names(&module);
                assert!(lists.iter().all(|list| names.iter().any(|name| name == list)), "{case}: {names:?}");
                let guarded = guard(&module, allow_add_imports).unwrap().expect("rewritten");
                assert_eq!(guarded.dwarf_removed, None, "{case}");
                // The sections are where they were, after the Code section.
                assert_eq!(custom_names(&guarded.module), custom_names(&module), "{case}");
                assert!(assert_dwarf_moved(&module, &guarded.module, &guarded.offsets) > 10, "{case}");
                wasmparser::Validator::new().validate_all(&guarded.module).unwrap();
                for allow_add_imports in [false, true] {
                    assert!(guard(&guarded.module, allow_add_imports).unwrap().is_none(), "{case}");
                }
                // Removing the checks moves DWARF back.
                let plain = unguard(&guarded.module).unwrap().expect("checks removed");
                assert_eq!(plain.dwarf_removed, None, "{case}");
                assert!(assert_dwarf_moved(&guarded.module, &plain.module, &plain.offsets) > 10, "{case}");
                wasmparser::Validator::new().validate_all(&plain.module).unwrap();
            }
        }
    }

    #[test]
    fn dwarf_that_cannot_be_moved_is_removed_with_the_reason() {
        for (section, reason) in [
            (".debug_info", "reading DWARF"),
            (".zdebug_info", "unsupported DWARF section .zdebug_info"),
        ] {
            let module = with_section(&program("i32"), section, &[1, 2, 3]);
            let guarded = guard(&module, false).unwrap().expect("rewritten");
            let removed = guarded.dwarf_removed.expect("unreadable DWARF counts as mapping lines");
            assert!(removed.contains(reason), "{removed}");
            assert!(custom_names(&guarded.module).is_empty());
            assert_eq!(counts(&guarded.module), (3, 3));
        }
    }

    #[test]
    fn dwarf_that_names_a_clang_module_is_kept() {
        // One DW_TAG_compile_unit without children: DW_AT_GNU_dwo_name, and
        // DW_AT_low_pc in a unit whose code a .dwo file describes.
        for (attributes, low_pc, kept) in [
            (&[0xb0, 0x42, 0x08][..], &[][..], true),
            (&[0xb0, 0x42, 0x08, 0x11, 0x01], &[0; 4], false),
        ] {
            let abbrev = [&[1, 0x11, 0][..], attributes, &[0, 0, 0]].concat();
            let unit = [&[4, 0, 0, 0, 0, 0, 4, 1][..], b"m.pcm\0", low_pc].concat();
            let info = [&(unit.len() as u32).to_le_bytes()[..], &unit].concat();
            let module = with_section(&program("i32"), ".debug_abbrev", &abbrev);
            let module = with_section(&module, ".debug_info", &info);
            let guarded = guard(&module, false).unwrap().expect("rewritten");
            assert_eq!(!custom_names(&guarded.module).is_empty(), kept);
        }
    }

    #[test]
    fn unguarding_restores_plain_assignments_for_a_second_guard() {
        for pointer in ["i32", "i64"] {
            let module = program(pointer);
            assert!(unguard(&module).unwrap().is_none(), "nothing to remove");
            let guarded = guard_stack_pointer(&module, false).unwrap().unwrap();
            let plain = unguard(&guarded).unwrap().expect("checks removed").module;
            wasmparser::Validator::new().validate_all(&plain).unwrap();
            assert_eq!(counts(&plain), (3, 0), "{pointer}");
            assert!(unguard(&plain).unwrap().is_none());
            let again = guard_stack_pointer(&plain, false).unwrap().unwrap();
            assert_eq!(counts(&again), (3, 3), "{pointer}");
        }
    }

    #[test]
    fn unguarding_a_side_module_keeps_its_added_imports() {
        let module = wat(r#"
            (module
              (import "env" "__stack_pointer" (global $sp (mut i32)))
              (func (export "f")
                i32.const 1
                global.set $sp))
            "#);
        let guarded = guard_stack_pointer(&module, true).unwrap().unwrap();
        let plain = unguard(&guarded).unwrap().expect("checks removed").module;
        wasmparser::Validator::new().validate_all(&plain).unwrap();
        assert_eq!(counts(&plain), (1, 0));
        // Preparation guards without adding imports; the link step's remain.
        let again = guard_stack_pointer(&plain, false).unwrap().expect("guarded again");
        assert_eq!(counts(&again), (1, 1));
    }
}
