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
//! map, with the code. DWARF cannot be moved that way: its addresses are
//! offsets into the Code section, spread over several encoded sections. A
//! module that carries DWARF therefore gets the check out of line: each
//! assignment becomes a `call` of one appended checker function, encoded in
//! the same number of bytes, so every DWARF address still names the same
//! instruction. wasm-ld writes relocated indices as padded 5-byte LEBs when
//! it keeps debug information, so the call always fits a linked `-g`
//! program. When it does not fit (an optimizer compacted the indices), the
//! check is inserted inline and the DWARF, which would no longer describe the
//! code, is removed; [`Guarded::removed_dwarf_lines`] reports whether it
//! mapped any code to source lines. (clang's post-link wasm-opt runs without
//! `-g`, which leaves DWARF sections with zero addresses and no line rows.)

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

/// A guarded module and where its input's code bytes moved to.
#[derive(Debug)]
pub struct Guarded {
    pub module: Vec<u8>,
    pub offsets: OffsetMap,
    /// The input's `.debug_*` sections mapped code to source lines and were
    /// removed, because the check could not keep their code offsets valid.
    pub removed_dwarf_lines: bool,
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
/// in the output, before an appended checker function.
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

    fn push(&mut self, old: u64, new: u64) {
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
    if plan.dwarf {
        match encode(module, &plan, Form::Call) {
            Ok(guarded) if guarded.offsets.keeps_code_offsets(module, &guarded.module)? => {
                return Ok(Some(guarded));
            }
            Ok(_) => {}
            Err(error) if error == MISFIT => {}
            Err(error) => return Err(error),
        }
    }
    let mut guarded = encode(module, &plan, Form::Inline)?;
    guarded.removed_dwarf_lines = guarded.removed_dwarf_lines && dwarf_maps_code(module);
    Ok(Some(guarded))
}

/// DWARF sections, compressed or not, address code by Code-section offset.
fn is_dwarf(name: &str) -> bool {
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
/// DWARF code offsets stay valid: a call of the checker becomes a
/// `global.set` of the same length, and inline checks only exist in modules
/// without DWARF. `Ok(None)` means there was no check to remove.
pub fn unguard(module: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let scanned = scan(module)?;
    if scanned.relocatable || !scanned.sets_sp {
        return Ok(None);
    }
    let Scanned {
        func_import_count,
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
    // Checkers are `local.get 0`, the check on local 0, and the assignment.
    let mut checkers = Vec::new();
    let mut index = func_import_count;
    for payload in Parser::new(0).parse_all(module) {
        let Payload::CodeSectionEntry(body) = payload.map_err(|error| error.to_string())? else {
            continue;
        };
        let mut steps = Vec::new();
        let mut sets = 0;
        let mut reader = body.get_operators_reader().map_err(|error| error.to_string())?;
        while !reader.eof() && steps.len() <= CHECK_STEPS + 3 {
            let op = reader.read().map_err(|error| error.to_string())?;
            sets += usize::from(matches!(op, Operator::GlobalSet { global_index } if global_index == sp.index));
            steps.push(Step::of(&op));
        }
        let expected: Vec<Step> = std::iter::once(Step::LocalGet(0))
            .chain(shape.steps(0))
            .chain([Step::Other, Step::End])
            .collect();
        if reader.eof() && sets == 1 && steps == expected && body.get_locals_reader().map_err(|error| error.to_string())?.get_count() == 0 {
            checkers.push(index);
        }
        index += 1;
    }
    let mut remover = Remover {
        sp: sp.index,
        shape,
        checkers,
        changed: false,
    };
    let mut output = Module::new();
    reencode_utils::parse_core_module(&mut remover, &mut output, Parser::new(0), module)
        .map_err(show_reencode)?;
    Ok(remover.changed.then(|| output.finish()))
}

struct Remover {
    sp: u32,
    shape: Shape,
    checkers: Vec<u32>,
    changed: bool,
}

impl Reencode for Remover {
    type Error = String;

    fn parse_function_body(
        &mut self,
        code: &mut CodeSection,
        body: FunctionBody<'_>,
    ) -> Result<(), ReencodeError<String>> {
        let start = body.range().start;
        let mut bytes = body.as_bytes().to_vec();
        // Byte ranges to drop, in order: inline checks.
        let mut removed = Vec::new();
        let mut recent = [Step::Other; CHECK_STEPS];
        let mut starts = [0usize; CHECK_STEPS];
        let mut next = 0;
        let mut reader = body.get_operators_reader()?;
        while !reader.eof() {
            let at = reader.original_position() - start;
            let op = reader.read()?;
            let end = reader.original_position() - start;
            match op {
                Operator::GlobalSet { global_index } if global_index == self.sp
                    && self.shape.precedes(&recent, next) =>
                {
                    // The value the check left on the stack is the one it
                    // received, so the assignment can take it directly.
                    removed.push(starts[next]..at);
                }
                Operator::Call { function_index } if self.checkers.contains(&function_index) => {
                    // A call and its index fill the assignment's old bytes.
                    bytes[at] = 0x24;
                    if !write_padded_leb(&mut bytes[at + 1..end], self.sp) {
                        return Err(ReencodeError::UserError(MISFIT.into()));
                    }
                    self.changed = true;
                }
                _ => {}
            }
            recent[next] = Step::of(&op);
            starts[next] = at;
            next = (next + 1) % CHECK_STEPS;
        }
        if !removed.is_empty() {
            self.changed = true;
            let mut kept = Vec::with_capacity(bytes.len());
            let mut from = 0;
            for range in removed {
                kept.extend_from_slice(&bytes[from..range.start]);
                from = range.end;
            }
            kept.extend_from_slice(&bytes[from..]);
            bytes = kept;
        }
        code.raw(&bytes);
        Ok(())
    }
}

/// How each unchecked assignment is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    /// The check itself, in front of the assignment.
    Inline,
    /// A same-length call of an appended checker, leaving code offsets alone.
    Call,
}

/// An index that does not fit the bytes of the immediate it replaces.
const MISFIT: &str = "stack-check: index does not fit its encoded width";

fn encode(module: &[u8], plan: &Plan, form: Form) -> Result<Guarded, String> {
    let mut encoder = Encoder {
        plan,
        form,
        body_index: 0,
        type_emitted: false,
        bodies: Vec::new(),
        removed_dwarf: false,
    };
    let mut output = Module::new();
    reencode_utils::parse_core_module(&mut encoder, &mut output, Parser::new(0), module)
        .map_err(show_reencode)?;
    let output = output.finish();
    let offsets = encoder.offsets(module, &output)?;
    Ok(Guarded {
        module: output,
        offsets,
        removed_dwarf_lines: encoder.removed_dwarf,
    })
}

struct Symbol {
    index: u32,
    ty: ValType,
    mutable: bool,
}

struct Plan {
    /// The input has `.debug_*` sections, whose code offsets must survive.
    dwarf: bool,
    /// Index and type of the checker function the call form appends.
    checker: u32,
    checker_type: u32,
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
    form: Form,
    body_index: usize,
    type_emitted: bool,
    /// Per function body, in order: offset breakpoints `(old absolute,
    /// new relative to the Code section's entries)`.
    bodies: Vec<OffsetMap>,
    removed_dwarf: bool,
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

    let mut checker_type = guard_type;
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
        checker_type = type_index;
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

    // Appended after every defined function, so no index moves for it.
    let checker = func_import_count + added_funcs + param_counts.len() as u32;
    Ok(Some(Plan {
        dwarf,
        checker,
        checker_type,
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

    /// `(func (param pointer) ...)`: the check, on the parameter.
    fn checker(&self) -> Function {
        let mut function = Function::new([]);
        function.instruction(&Instruction::LocalGet(0));
        self.emit_check(&mut function, 0);
        function.instruction(&Instruction::End);
        function
    }

    /// Copy a body, keeping each instruction's encoded length: unchecked
    /// assignments call the checker, and indices move in place.
    fn patch_body(
        &mut self,
        body: &FunctionBody<'_>,
        unchecked: &[usize],
    ) -> Result<Vec<u8>, ReencodeError<String>> {
        let range = body.range();
        let mut bytes = body.as_bytes().to_vec();
        let same_indices = self.plan.added_funcs == 0 && self.plan.added_globals == 0;
        let mut unchecked = unchecked.iter().copied().peekable();
        let mut reader = body.get_operators_reader()?;
        let mut index = 0usize;
        while !reader.eof() {
            let start = reader.original_position() - range.start;
            let op = reader.read()?;
            let end = reader.original_position() - range.start;
            let replace = if unchecked.next_if_eq(&index).is_some() {
                Some((0x10, self.plan.checker))
            } else if same_indices {
                None
            } else {
                match op {
                    Operator::Call { function_index } => Some((0x10, self.function_index(function_index)?)),
                    Operator::ReturnCall { function_index } => Some((0x12, self.function_index(function_index)?)),
                    Operator::RefFunc { function_index } => Some((0xd2, self.function_index(function_index)?)),
                    Operator::GlobalGet { global_index } => Some((0x23, self.global_index(global_index)?)),
                    Operator::GlobalSet { global_index } => Some((0x24, self.global_index(global_index)?)),
                    _ => None,
                }
            };
            if let Some((opcode, value)) = replace {
                // Every instruction rewritten here has a one-byte opcode and
                // one LEB immediate, so the immediate is the rest.
                if !matches!(bytes[start], 0x10 | 0x12 | 0xd2 | 0x23 | 0x24) {
                    return Err(ReencodeError::UserError(format!(
                        "unexpected opcode {:#x} at {}",
                        bytes[start],
                        range.start + start
                    )));
                }
                bytes[start] = opcode;
                if !write_padded_leb(&mut bytes[start + 1..end], value) {
                    return Err(ReencodeError::UserError(MISFIT.into()));
                }
            }
            index += 1;
        }
        Ok(bytes)
    }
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

    fn parse_function_section(
        &mut self,
        functions: &mut wasm_encoder::FunctionSection,
        reader: wasmparser::FunctionSectionReader<'_>,
    ) -> Result<(), ReencodeError<String>> {
        reencode_utils::parse_function_section(self, functions, reader)?;
        if self.form == Form::Call {
            functions.function(self.plan.checker_type);
        }
        Ok(())
    }

    fn parse_code_section(
        &mut self,
        code: &mut CodeSection,
        reader: wasmparser::CodeSectionReader<'_>,
    ) -> Result<(), ReencodeError<String>> {
        reencode_utils::parse_code_section(self, code, reader)?;
        if self.form == Form::Call {
            code.function(&self.checker());
        }
        Ok(())
    }

    fn parse_custom_section(
        &mut self,
        module: &mut Module,
        section: wasmparser::CustomSectionReader<'_>,
    ) -> Result<(), ReencodeError<String>> {
        // Inline checks move code that DWARF addresses by offset.
        if self.form == Form::Inline && is_dwarf(section.name()) {
            self.removed_dwarf = true;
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
        if self.form == Form::Call {
            // Same length, instruction for instruction: offsets inside the
            // body do not move.
            let same_indices = self.plan.added_funcs == 0 && self.plan.added_globals == 0;
            if unchecked.is_empty() && same_indices {
                code.raw(body.as_bytes());
            } else {
                code.raw(&self.patch_body(&body, &unchecked)?);
            }
            let content = (start + leb_len(range.len())) as u64;
            offsets.push(range.start as u64, content);
            offsets.push(range.end as u64, content + range.len() as u64);
            self.bodies.push(offsets);
            return Ok(());
        }
        // The inline form re-encodes every body. That also shortens the
        // padded LEBs wasm-ld leaves without a post-link optimizer.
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

impl Encoder<'_> {
    /// Join the per-body breakpoints, placed in the finished module.
    fn offsets(&self, input: &[u8], output: &[u8]) -> Result<OffsetMap, String> {
        let (old_code, _) = code_entries(input)?;
        let (new_code, new_entries) = code_entries(output)?;
        let mut offsets = OffsetMap::default();
        if let (Some(old), Some(new)) = (&old_code, &new_code) {
            offsets.push(old.start as u64, new.start as u64);
        }
        for body in &self.bodies {
            for &(old, new) in &body.points {
                offsets.push(old, new_entries + new);
            }
        }
        Ok(offsets)
    }
}

impl OffsetMap {
    /// Whether every input code offset kept its distance from the start of
    /// the Code section payload, which is what DWARF addresses count from.
    fn keeps_code_offsets(&self, input: &[u8], output: &[u8]) -> Result<bool, String> {
        let (Some(old), _) = code_entries(input)? else {
            return Ok(true);
        };
        let (Some(new), _) = code_entries(output)? else {
            return Ok(false);
        };
        Ok(self
            .points
            .iter()
            .all(|&(from, to)| to - new.start as u64 == from - old.start as u64))
    }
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
        // With DWARF the check is a call of the appended checker instead.
        let with_dwarf = pad_global_sets(&with_custom(&module, ".debug_info"));
        let called = guard(&with_dwarf, true).unwrap().expect("rewritten");
        assert!(!called.removed_dwarf_lines);
        assert!(called.offsets.keeps_code_offsets(&with_dwarf, &called.module).unwrap());
        run_behaviour(&called.module, "call");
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

    fn with_custom(module: &[u8], name: &str) -> Vec<u8> {
        use wasm_encoder::Encode;
        let mut module = module.to_vec();
        module.push(0);
        wasm_encoder::CustomSection {
            name: name.into(),
            data: (&[1u8, 2, 3][..]).into(),
        }
        .encode(&mut module);
        module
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

    #[test]
    fn dwarf_keeps_its_code_offsets() {
        for (pointer, allow_add_imports) in [("i32", false), ("i64", false), ("i32", true)] {
            let module = pad_global_sets(&with_custom(&program(pointer), ".debug_info"));
            let guarded = guard(&module, allow_add_imports).unwrap().expect("rewritten");
            assert!(!guarded.removed_dwarf_lines);
            assert!(guarded.offsets.keeps_code_offsets(&module, &guarded.module).unwrap());
            assert_eq!(custom_names(&guarded.module), [".debug_info"]);
            // One check, in the checker; each assignment became a call of it.
            assert_eq!(counts(&guarded.module), (1, 1), "{pointer}");
            let checker = 3; // after the overflow trampoline, f and g
            let mut checker_calls = 0;
            for payload in Parser::new(0).parse_all(&guarded.module) {
                if let Payload::CodeSectionEntry(body) = payload.unwrap() {
                    let mut reader = body.get_operators_reader().unwrap();
                    while !reader.eof() {
                        if let Operator::Call { function_index } = reader.read().unwrap() {
                            checker_calls += usize::from(function_index == checker);
                        }
                    }
                }
            }
            assert_eq!(checker_calls, 3);
            for allow_add_imports in [false, true] {
                assert!(guard(&guarded.module, allow_add_imports).unwrap().is_none());
            }
        }
    }

    #[test]
    fn a_side_module_with_dwarf_moves_indices_in_place() {
        let module = pad_global_sets(&with_custom(
            &wat(r#"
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
            "#),
            ".debug_line",
        ));
        let guarded = guard(&module, true).unwrap().expect("rewritten");
        assert!(!guarded.removed_dwarf_lines);
        assert!(guarded.offsets.keeps_code_offsets(&module, &guarded.module).unwrap());
        // Three globals and one function were imported in front of the
        // module's own, and the checker comes last.
        let first = Parser::new(0)
            .parse_all(&guarded.module)
            .find_map(|payload| match payload.unwrap() {
                Payload::CodeSectionEntry(body) => Some(body),
                _ => None,
            })
            .unwrap();
        let mut reader = first.get_operators_reader().unwrap();
        let mut ops = Vec::new();
        while !reader.eof() {
            ops.push(format!("{:?}", reader.read().unwrap()));
        }
        assert_eq!(
            ops,
            [
                "GlobalGet { global_index: 0 }",
                "I32Const { value: 32 }",
                "I32Sub",
                "Call { function_index: 3 }",
                "GlobalGet { global_index: 4 }",
                "Drop",
                "LocalGet { local_index: 0 }",
                "Call { function_index: 2 }",
                "End",
            ]
        );
        wasmparser::Validator::new().validate_all(&guarded.module).unwrap();
    }

    #[test]
    fn compact_indices_fall_back_to_inline_checks_without_dwarf() {
        // An optimizer wrote one-byte indices, and the checker's index needs
        // two bytes: the call cannot fit.
        let mut text = wasmprinter::print_bytes(&program("i32")).unwrap();
        let end = text.rfind(')').unwrap();
        text.insert_str(end, &"(func)".repeat(200));
        let module = with_custom(&wat(&text), ".debug_info");
        let guarded = guard(&module, false).unwrap().expect("rewritten");
        // The fixture's bytes are not DWARF, so their removal is reported.
        assert!(guarded.removed_dwarf_lines);
        assert!(custom_names(&guarded.module).is_empty());
        assert_eq!(counts(&guarded.module), (3, 3));
        // Without DWARF the inline check is used even when a call would fit.
        let padded = pad_global_sets(&program("i32"));
        let inline = guard(&padded, false).unwrap().expect("rewritten");
        assert!(!inline.removed_dwarf_lines);
        assert_eq!(counts(&inline.module), (3, 3));
    }

    fn body_starts(module: &[u8]) -> Vec<usize> {
        Parser::new(0)
            .parse_all(module)
            .filter_map(|payload| match payload.unwrap() {
                Payload::CodeSectionEntry(body) => Some(body.range().start),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn unguarding_restores_plain_assignments_for_a_second_guard() {
        for pointer in ["i32", "i64"] {
            let module = program(pointer);
            assert!(unguard(&module).unwrap().is_none(), "nothing to remove");
            let guarded = guard_stack_pointer(&module, false).unwrap().unwrap();
            let plain = unguard(&guarded).unwrap().expect("checks removed");
            wasmparser::Validator::new().validate_all(&plain).unwrap();
            assert_eq!(counts(&plain), (3, 0), "{pointer}");
            assert!(unguard(&plain).unwrap().is_none());
            let again = guard_stack_pointer(&plain, false).unwrap().unwrap();
            assert_eq!(counts(&again), (3, 3), "{pointer}");
        }
        // The call form: each call becomes an assignment of the same length,
        // so DWARF's code offsets still hold.
        let module = pad_global_sets(&with_custom(&program("i32"), ".debug_info"));
        let called = guard(&module, false).unwrap().unwrap().module;
        let plain = unguard(&called).unwrap().expect("calls removed");
        wasmparser::Validator::new().validate_all(&plain).unwrap();
        // Only the appended checker, last, loses its own check.
        let (before, after) = (body_starts(&called), body_starts(&plain));
        assert_eq!(before, after);
        assert_eq!(custom_names(&plain), [".debug_info"]);
        // Three restored assignments and the now unused checker's own.
        assert_eq!(counts(&plain), (4, 0));
        let again = guard(&plain, false).unwrap().unwrap();
        assert!(again.offsets.keeps_code_offsets(&plain, &again.module).unwrap());
        assert_eq!(counts(&again.module), (1, 1));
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
        let plain = unguard(&guarded).unwrap().expect("checks removed");
        wasmparser::Validator::new().validate_all(&plain).unwrap();
        assert_eq!(counts(&plain), (1, 0));
        // Preparation guards without adding imports; the link step's remain.
        let again = guard_stack_pointer(&plain, false).unwrap().expect("guarded again");
        assert_eq!(counts(&again), (1, 1));
    }
}
