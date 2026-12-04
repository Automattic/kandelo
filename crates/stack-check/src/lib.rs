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
/// no shadow stack, never assigns `__stack_pointer`, or (when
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
    let plan = match plan(module, allow_add_imports)? {
        Some(plan) => plan,
        None => return Ok(None),
    };
    let mut encoder = Encoder {
        plan,
        body_index: 0,
        type_emitted: false,
    };
    let mut output = Module::new();
    reencode_utils::parse_core_module(&mut encoder, &mut output, Parser::new(0), module)
        .map_err(show_reencode)?;
    Ok(Some(output.finish()))
}

struct Symbol {
    index: u32,
    ty: ValType,
    mutable: bool,
}

struct Plan {
    old_sp: u32,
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

struct Encoder {
    plan: Plan,
    body_index: usize,
    type_emitted: bool,
}

fn plan(module: &[u8], allow_add_imports: bool) -> Result<Option<Plan>, String> {
    if !module.starts_with(b"\0asm") {
        return Ok(None);
    }
    let mut relocatable = false;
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
        old_sp: sp.index,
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

impl Encoder {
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

impl Reencode for Encoder {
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
        let touches = body_sets_stack_pointer(&body, Some(self.plan.old_sp))
            .map_err(ReencodeError::UserError)?;
        if !touches {
            return reencode_utils::parse_function_body(self, code, body);
        }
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
        locals.push((1, self.plan.pointer));
        let temporary = params + declared;
        let mut function = Function::new(locals);
        let mut reader = body.get_operators_reader()?;
        while !reader.eof() {
            let op = reader.read()?;
            if let Operator::GlobalSet { global_index } = op {
                if global_index == self.plan.old_sp {
                    self.emit_check(&mut function, temporary);
                    continue;
                }
            }
            function.instruction(&self.instruction(op)?);
        }
        code.function(&function);
        Ok(())
    }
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
        let module = wat(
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
        );
        let guarded = guard_stack_pointer(&module, true).unwrap().expect("rewritten");
        let path = std::env::temp_dir().join("kandelo-stack-check.wasm");
        std::fs::write(&path, &guarded).unwrap();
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
    }
}
