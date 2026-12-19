//! Build one continuation: a peeled copy of an activation's shipped body that
//! starts at a saved call.
//!
//! For the constructs `C0` (the function body) .. `Ck` that enclose the call,
//! the output nests one wrapper per construct. The rest of `Ci` after the
//! resume point runs inside its wrapper, whose end is where `Ci` originally
//! ended. Block, if and try_table wrappers keep their results and, for
//! try_table, their catch clauses. A loop wrapper is
//! `block X { block R { inner; rest; br X } loop <full copy> end }`: a branch
//! that restarted the loop leaves `R` and enters the full copy.
//!
//! Each wrapper's operand stack below the next construct (its carryovers)
//! is rebuilt by copying the shipped body's landing restore code, which
//! pushes the carryovers from the dedicated locals the activation keeps them
//! in. The resume map records where that code starts.
use crate::{
    map::{Activation, Field, Slot, width},
    module::Imports,
    program::Program,
};
use alloc::{borrow::Cow, collections::BTreeMap, vec, vec::Vec};
use anyhow::{Context, Result, bail, ensure};
use wasm_encoder::{Function, Instruction, MemArg, reencode::Reencode};
use wasmparser::{BlockType, FrameKind, FuncToValidate, Operator, ValType};

/// Locals added before the source locals: the frame array and the depth.
const PARAMS: u32 = 2;
/// Upper bound on a function's locals, the limit engines share.
const MAX_LOCALS: u64 = 50_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Func,
    Block,
    Loop,
    Then,
    Else,
    TryTable,
}

impl Kind {
    /// Labels the wrapper of a construct of this kind occupies.
    fn width(self) -> u32 {
        match self {
            Kind::Func => 0,
            Kind::Loop => 2,
            _ => 1,
        }
    }
}

struct Frame {
    kind: Kind,
    block_type: BlockType,
    /// Operand height at the construct's start, below its parameters.
    height: usize,
    opener: usize,
    /// Index of the `else` or `end` closing the arm the call is in.
    arm_end: usize,
    /// Index of the `end` closing the construct.
    construct_end: usize,
}

struct Peeler<'p, 'a, 'i> {
    program: &'p Program<'a>,
    imports: &'i mut Imports<'p, 'a>,
    ops: Vec<Operator<'a>>,
    frames: Vec<Frame>,
    exit_used: Vec<bool>,
    restart_used: Vec<bool>,
    out: Function,
}

/// Return the type index and body of the continuation for `activation`
/// stopped at call ordinal `call`.
/// One generated continuation.
pub(crate) struct Continuation {
    /// Type index of `(param i32 i32) (result R_F)`.
    pub ty: u32,
    pub body: Function,
    /// The results of the in-flight call, which the next frame returns.
    pub call_results: Vec<ValType>,
}

pub(crate) fn continuation<'p, 'a>(
    program: &'p Program<'a>,
    imports: &mut Imports<'p, 'a>,
    activation: &Activation,
    call: u32,
) -> Result<Continuation> {
    let memory = program
        .memories
        .first()
        .context("on-demand program has no memory")?;
    ensure!(
        !memory.memory64,
        "on-demand resume does not yet support 64-bit memory"
    );
    let body = program.body(activation.function)?;
    let signature = program.function_type(activation.function)?.clone();
    let source = &body.validator;
    let mut validator = FuncToValidate {
        resources: source.resources.clone(),
        index: source.index,
        ty: source.ty,
        features: source.features,
    }
    .into_validator(Default::default());

    let mut locals: Vec<ValType> = signature.params().to_vec();
    let mut reader = body.body.get_locals_reader()?;
    for _ in 0..reader.get_count() {
        let offset = reader.original_position();
        let (count, ty) = reader.read()?;
        ensure!(
            locals.len() as u64 + u64::from(count) <= MAX_LOCALS,
            "function has too many locals"
        );
        validator.define_locals(offset, count, ty)?;
        locals.extend(core::iter::repeat_n(ty, count as usize));
    }

    let base = body.body.range().start;
    let mut offsets = Vec::new();
    let mut ops = Vec::new();
    let mut reader = body.body.get_operators_reader()?;
    while !reader.eof() {
        offsets.push(reader.original_position() - base);
        ops.push(reader.read()?);
    }
    let index_of = |offset: u32| -> Result<usize> {
        offsets
            .binary_search(&(offset as usize))
            .ok()
            .context("resume map offset is not an instruction boundary")
    };

    let &[restore, start, end] = activation
        .calls
        .get(call as usize)
        .context("call ordinal is outside the activation")?;
    let restore = index_of(restore)?;
    let call_at = index_of(end)?.checked_sub(1).context("empty call range")?;
    ensure!(
        restore <= call_at && offsets[call_at] >= start as usize,
        "resume map call range is malformed"
    );
    let callee_type = match &ops[call_at] {
        Operator::Call { function_index } => *program
            .functions
            .get(*function_index as usize)
            .context("call target out of range")?,
        Operator::CallIndirect { type_index, .. } | Operator::CallRef { type_index } => *type_index,
        other => bail!("resume call site is not a call: {other:?}"),
    };
    let callee = program.func_type(callee_type)?.clone();
    let callee_operand = usize::from(!matches!(ops[call_at], Operator::Call { .. }));
    let mut regions = BTreeMap::new();
    for &[restore, enter] in &activation.regions {
        regions.insert(index_of(enter)?, index_of(restore)?);
    }

    // Validate up to the call, recording the operand and control heights
    // before each instruction.
    let mut heights = Vec::with_capacity(call_at + 1);
    let mut controls = Vec::with_capacity(call_at + 1);
    let mut openers: Vec<usize> = Vec::new();
    for (index, op) in ops[..call_at].iter().enumerate() {
        heights.push(validator.operand_stack_height() as usize);
        controls.push(validator.control_stack_height() as usize);
        validator.op(base + offsets[index], op)?;
        match op {
            Operator::Block { .. }
            | Operator::Loop { .. }
            | Operator::If { .. }
            | Operator::TryTable { .. }
            | Operator::Try { .. } => openers.push(index),
            Operator::End => {
                openers.pop();
            }
            _ => {}
        }
    }
    heights.push(validator.operand_stack_height() as usize);
    controls.push(validator.control_stack_height() as usize);
    let control = validator.control_stack_height() as usize;
    ensure!(control == openers.len() + 1, "control stack mismatch");
    let mut frames = Vec::with_capacity(control);
    for level in 0..control {
        let frame = validator
            .get_control_frame(control - 1 - level)
            .context("missing control frame")?;
        ensure!(!frame.unreachable, "resume call site is unreachable");
        let kind = match (level, frame.kind) {
            (0, _) => Kind::Func,
            (_, FrameKind::Block) => Kind::Block,
            (_, FrameKind::Loop) => Kind::Loop,
            (_, FrameKind::If) => Kind::Then,
            (_, FrameKind::Else) => Kind::Else,
            (_, FrameKind::TryTable) => Kind::TryTable,
            (_, other) => bail!("legacy exception construct on the resume path: {other:?}"),
        };
        frames.push(Frame {
            kind,
            block_type: frame.block_type,
            height: frame.height,
            opener: if level == 0 { 0 } else { openers[level - 1] },
            arm_end: usize::MAX,
            construct_end: usize::MAX,
        });
    }
    // Find where each enclosing arm and construct ends.
    let mut current = control - 1;
    let mut depth = 0usize;
    for (index, op) in ops.iter().enumerate().skip(call_at + 1) {
        match op {
            Operator::Block { .. }
            | Operator::Loop { .. }
            | Operator::If { .. }
            | Operator::TryTable { .. }
            | Operator::Try { .. } => depth += 1,
            Operator::Else if depth == 0 => frames[current].arm_end = index,
            Operator::End if depth == 0 => {
                if frames[current].arm_end == usize::MAX {
                    frames[current].arm_end = index;
                }
                frames[current].construct_end = index;
                if current == 0 {
                    break;
                }
                current -= 1;
            }
            Operator::End | Operator::Delegate { .. } => depth -= 1,
            _ => {}
        }
    }
    ensure!(
        frames[0].construct_end == ops.len() - 1,
        "function end not found"
    );
    let below_args = heights[call_at]
        .checked_sub(callee.params().len() + callee_operand)
        .context("call arguments missing")?;

    // The frame array and depth are the parameters; the source parameters
    // and locals follow as locals, then the payload pointer.
    let mut declared: Vec<(u32, wasm_encoder::ValType)> = Vec::new();
    for &ty in locals.iter().chain(core::iter::once(&ValType::I32)) {
        let ty = imports.value(ty)?;
        match declared.last_mut() {
            Some((count, last)) if *last == ty => *count += 1,
            _ => declared.push((1, ty)),
        }
    }
    let mut out = Function::new(declared);
    let payload = PARAMS + locals.len() as u32;

    // Frame restore: payload = frames[depth].
    out.instruction(&Instruction::LocalGet(0));
    out.instruction(&Instruction::LocalGet(1));
    out.instruction(&Instruction::I32Const(2));
    out.instruction(&Instruction::I32Shl);
    out.instruction(&Instruction::I32Add);
    out.instruction(&Instruction::I32Load(memarg(0, 2)));
    out.instruction(&Instruction::LocalSet(payload));
    let frame_io = Restore {
        locals: &locals,
        payload,
        scratch: activation.scratch.map(|scratch| scratch.base + PARAMS),
    };
    for field in &activation.fields {
        frame_io.field(&mut out, field)?;
    }
    if let Some(scratch) = activation.scratch {
        ensure!(
            locals.get(scratch.base as usize) == Some(&ValType::I32),
            "scratch base is not an i32 local"
        );
        out.instruction(&Instruction::LocalGet(scratch.base + PARAMS));
        out.instruction(&Instruction::LocalGet(payload));
        out.instruction(&Instruction::I32Const(scratch.offset as i32));
        out.instruction(&Instruction::I32Add);
        out.instruction(&Instruction::I32Const(scratch.bytes as i32));
        out.instruction(&Instruction::MemoryCopy {
            src_mem: 0,
            dst_mem: 0,
        });
    }
    if let Some(selector) = activation.selector {
        let field = Field {
            slot: selector,
            ty: ValType::I32,
            offset: 8,
        };
        frame_io.field(&mut out, &field)?;
        // Restore the payload of the arm that caught last, as the shipped
        // body's capture saved it. Selector zero means no catch.
        out.instruction(&Instruction::Block(wasm_encoder::BlockType::Empty));
        frame_io.get(&mut out, selector, ValType::I32)?;
        out.instruction(&Instruction::I32Eqz);
        out.instruction(&Instruction::BrIf(0));
        for arm in &activation.catch_arms {
            frame_io.get(&mut out, selector, ValType::I32)?;
            out.instruction(&Instruction::I32Const(arm.selector as i32));
            out.instruction(&Instruction::I32Eq);
            out.instruction(&Instruction::If(wasm_encoder::BlockType::Empty));
            for field in &arm.fields {
                frame_io.field(&mut out, field)?;
            }
            out.instruction(&Instruction::Br(1));
            out.instruction(&Instruction::End);
        }
        out.instruction(&Instruction::Unreachable);
        out.instruction(&Instruction::End);
    }
    if let Some(references) = &activation.references {
        let landing = references
            .calls
            .get(call as usize)
            .context("call has no reference landing")?;
        let vector_get = imports
            .function_index(references.vector_get)
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        for (position, &(local, decoder)) in landing.slots.iter().enumerate() {
            let Some(&ValType::Ref(expected)) = locals.get(local as usize) else {
                bail!("reference slot is not a reference local");
            };
            let broad = match program.function_type(decoder)?.results() {
                [ValType::Ref(broad)] => *broad,
                _ => bail!("reference decoder does not return one reference"),
            };
            let decoder = imports
                .function_index(decoder)
                .map_err(|error| anyhow::anyhow!("{error:?}"))?;
            out.instruction(&Instruction::LocalGet(payload));
            out.instruction(&Instruction::I32Load(memarg(12, 2)));
            out.instruction(&Instruction::I32Const(i32::try_from(position)?));
            out.instruction(&Instruction::Call(vector_get));
            out.instruction(&Instruction::Call(decoder));
            if expected.heap_type() != broad.heap_type() {
                let heap = imports
                    .heap_type(expected.heap_type())
                    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
                out.instruction(&if expected.is_nullable() {
                    Instruction::RefCastNullable(heap)
                } else {
                    Instruction::RefCastNonNull(heap)
                });
            } else if !expected.is_nullable() {
                out.instruction(&Instruction::RefAsNonNull);
            }
            out.instruction(&Instruction::LocalSet(local + PARAMS));
        }
        for &local in &landing.nulls {
            let Some(&ValType::Ref(ty)) = locals.get(local as usize) else {
                bail!("null slot is not a reference local");
            };
            let heap = imports
                .heap_type(ty.heap_type())
                .map_err(|error| anyhow::anyhow!("{error:?}"))?;
            out.instruction(&Instruction::RefNull(heap));
            out.instruction(&Instruction::LocalSet(local + PARAMS));
        }
    }

    let mut peeler = Peeler {
        program,
        imports,
        ops,
        exit_used: vec![false; control],
        restart_used: vec![false; control],
        frames,
        out,
    };

    // Open one wrapper per enclosing construct and rebuild its carryovers.
    for level in 0..control {
        if level > 0 {
            peeler.open_wrapper(level)?;
        }
        let height = peeler.frames[level].height;
        if level + 1 < control {
            let opener = peeler.frames[level + 1].opener;
            let inner_height = peeler.frames[level + 1].height;
            match regions.get(&opener) {
                Some(&restore) => {
                    ensure!(
                        controls[restore] == level + 1 && heights[restore] == height,
                        "region landing does not start on an empty operand stack"
                    );
                    peeler.translate(restore..opener, level, false)?;
                    // Drop the parameters and condition; the copied
                    // construct starts inside its arm.
                    for _ in inner_height..heights[opener] {
                        peeler.out.instruction(&Instruction::Drop);
                    }
                }
                None => ensure!(
                    inner_height == height,
                    "construct has operand carryovers but no landing"
                ),
            }
        } else {
            ensure!(
                controls[restore] == control && heights[restore] == height,
                "call landing does not start on an empty operand stack"
            );
            peeler.translate(restore..call_at, level, false)?;
            for _ in below_args..heights[call_at] {
                peeler.out.instruction(&Instruction::Drop);
            }
        }
    }
    // The in-flight call's results come from the next frame's continuation.
    let resume = peeler
        .imports
        .function_type(&[ValType::I32, ValType::I32], callee.results());
    for instruction in [
        Instruction::LocalGet(0),
        Instruction::LocalGet(1),
        Instruction::I32Const(1),
        Instruction::I32Add,
        Instruction::LocalGet(1),
        Instruction::I32Const(1),
        Instruction::I32Add,
        Instruction::CallIndirect {
            type_index: resume,
            table_index: 0,
        },
    ] {
        peeler.out.instruction(&instruction);
    }

    // Run the rest of each construct, innermost first.
    let mut reachable = true;
    for level in (0..control).rev() {
        let start = if level + 1 == control {
            call_at + 1
        } else {
            peeler.frames[level + 1].construct_end + 1
        };
        let end = peeler.frames[level].arm_end;
        let falls_through = if reachable {
            peeler.translate(start..end, level, false)?
        } else {
            peeler.out.instruction(&Instruction::Unreachable);
            false
        };
        if level == 0 {
            peeler.out.instruction(&Instruction::End);
            break;
        }
        let mut copied = false;
        if peeler.frames[level].kind == Kind::Loop {
            if falls_through {
                peeler.out.instruction(&Instruction::Br(1));
            }
            peeler.out.instruction(&Instruction::End);
            if peeler.restart_used[level] {
                let frame = &peeler.frames[level];
                let (opener, construct_end) = (frame.opener, frame.construct_end);
                let instruction = peeler.imports.op(peeler.ops[opener].clone())?;
                peeler.out.instruction(&instruction);
                peeler.translate(opener + 1..construct_end + 1, level, true)?;
                copied = true;
            } else {
                // Nothing restarts this loop, so the restart block's end is
                // unreachable.
                peeler.out.instruction(&Instruction::Unreachable);
            }
        }
        peeler.out.instruction(&Instruction::End);
        reachable = falls_through || peeler.exit_used[level] || copied;
    }
    let ty = peeler
        .imports
        .function_type(&[ValType::I32, ValType::I32], signature.results());
    Ok(Continuation {
        ty,
        body: peeler.out,
        call_results: callee.results().to_vec(),
    })
}

/// Frame restore code: moves saved scalars from the payload to their slots.
struct Restore<'l> {
    locals: &'l [ValType],
    payload: u32,
    /// The continuation local holding the scratch base, once restored.
    scratch: Option<u32>,
}

impl Restore<'_> {
    fn field(&self, out: &mut Function, field: &Field) -> Result<()> {
        match field.slot {
            Slot::Local(local) => {
                ensure!(
                    self.locals.get(local as usize) == Some(&field.ty),
                    "resume map field does not match its local"
                );
                out.instruction(&Instruction::LocalGet(self.payload));
                out.instruction(&load(field.ty, u64::from(field.offset))?);
                out.instruction(&Instruction::LocalSet(local + PARAMS));
            }
            Slot::Scratch(offset) => {
                let base = self
                    .scratch
                    .context("scratch slot without scratch storage")?;
                out.instruction(&Instruction::LocalGet(base));
                out.instruction(&Instruction::LocalGet(self.payload));
                out.instruction(&load(field.ty, u64::from(field.offset))?);
                out.instruction(&store(field.ty, u64::from(offset))?);
            }
        }
        Ok(())
    }

    fn get(&self, out: &mut Function, slot: Slot, ty: ValType) -> Result<()> {
        match slot {
            Slot::Local(local) => {
                ensure!(
                    self.locals.get(local as usize) == Some(&ty),
                    "resume map slot does not match its local"
                );
                out.instruction(&Instruction::LocalGet(local + PARAMS));
            }
            Slot::Scratch(offset) => {
                let base = self
                    .scratch
                    .context("scratch slot without scratch storage")?;
                out.instruction(&Instruction::LocalGet(base));
                out.instruction(&load(ty, u64::from(offset))?);
            }
        }
        Ok(())
    }
}

fn load(ty: ValType, offset: u64) -> Result<Instruction<'static>> {
    let arg = |ty| memarg(offset, width(ty).trailing_zeros());
    Ok(match ty {
        ValType::I32 => Instruction::I32Load(arg(ty)),
        ValType::I64 => Instruction::I64Load(arg(ty)),
        ValType::F32 => Instruction::F32Load(arg(ty)),
        ValType::F64 => Instruction::F64Load(arg(ty)),
        ValType::V128 => Instruction::V128Load(arg(ty)),
        ValType::Ref(_) => bail!("reference field in scalar frame"),
    })
}

fn store(ty: ValType, offset: u64) -> Result<Instruction<'static>> {
    let arg = |ty| memarg(offset, width(ty).trailing_zeros());
    Ok(match ty {
        ValType::I32 => Instruction::I32Store(arg(ty)),
        ValType::I64 => Instruction::I64Store(arg(ty)),
        ValType::F32 => Instruction::F32Store(arg(ty)),
        ValType::F64 => Instruction::F64Store(arg(ty)),
        ValType::V128 => Instruction::V128Store(arg(ty)),
        ValType::Ref(_) => bail!("reference field in scalar frame"),
    })
}

fn memarg(offset: u64, align: u32) -> MemArg {
    MemArg {
        offset,
        align,
        memory_index: 0,
    }
}

impl<'a> Peeler<'_, 'a, '_> {
    fn open_wrapper(&mut self, level: usize) -> Result<()> {
        let frame = &self.frames[level];
        let (params, results) = self.block_signature(frame.block_type)?;
        let out = self.imports.block_type(&results)?;
        match frame.kind {
            Kind::Loop => {
                self.out.instruction(&Instruction::Block(out));
                let restart = self.imports.block_type(&params)?;
                self.out.instruction(&Instruction::Block(restart));
            }
            Kind::TryTable => {
                let Operator::TryTable { try_table } = &self.ops[frame.opener] else {
                    bail!("try_table wrapper without a try_table opener");
                };
                let mut catches = Vec::with_capacity(try_table.catches.len());
                for catch in try_table.catches.clone() {
                    catches.push(self.catch(catch, level - 1, 0, false)?);
                }
                self.out
                    .instruction(&Instruction::TryTable(out, Cow::Owned(catches)));
            }
            _ => {
                self.out.instruction(&Instruction::Block(out));
            }
        }
        Ok(())
    }

    fn block_signature(&self, ty: BlockType) -> Result<(Vec<ValType>, Vec<ValType>)> {
        Ok(match ty {
            BlockType::Empty => (Vec::new(), Vec::new()),
            BlockType::Type(ty) => (Vec::new(), vec![ty]),
            BlockType::FuncType(index) => {
                let ty = self.program.func_type(index)?;
                (ty.params().to_vec(), ty.results().to_vec())
            }
        })
    }

    /// Output depth of source branch depth `depth`, seen from a context at
    /// `level` with `inner` constructs opened since that context began.
    /// `copy` marks a context inside the level's own loop copy, whose loop
    /// label is native.
    fn remap(&mut self, level: usize, inner: u32, depth: u32, copy: bool) -> Result<u32> {
        if depth < inner {
            return Ok(depth);
        }
        let up = (depth - inner) as usize;
        let target = level
            .checked_sub(up)
            .context("branch leaves the function")?;
        if !(copy && target == level) {
            if self.frames[target].kind == Kind::Loop {
                self.restart_used[target] = true;
            } else {
                self.exit_used[target] = true;
            }
        }
        let mut out = inner;
        for frame in &self.frames[target + 1..=level] {
            out += frame.kind.width();
        }
        Ok(out)
    }

    fn catch(
        &mut self,
        catch: wasmparser::Catch,
        level: usize,
        inner: u32,
        copy: bool,
    ) -> Result<wasm_encoder::Catch> {
        use wasm_encoder::Catch as C;
        use wasmparser::Catch as P;
        let tag = |imports: &mut Imports<'_, '_>, tag| {
            imports
                .tag_index(tag)
                .map_err(|error| anyhow::anyhow!("{error:?}"))
        };
        Ok(match catch {
            P::One { tag: t, label } => C::One {
                tag: tag(self.imports, t)?,
                label: self.remap(level, inner, label, copy)?,
            },
            P::OneRef { tag: t, label } => C::OneRef {
                tag: tag(self.imports, t)?,
                label: self.remap(level, inner, label, copy)?,
            },
            P::All { label } => C::All {
                label: self.remap(level, inner, label, copy)?,
            },
            P::AllRef { label } => C::AllRef {
                label: self.remap(level, inner, label, copy)?,
            },
        })
    }

    /// Copy `range` of the source into the context of `level`. Returns
    /// whether control can fall off the end of the range.
    fn translate(
        &mut self,
        range: core::ops::Range<usize>,
        level: usize,
        copy: bool,
    ) -> Result<bool> {
        let mut inner = 0u32;
        let mut dead = false;
        for index in range {
            let op = self.ops[index].clone();
            if inner == 0
                && matches!(
                    op,
                    Operator::Br { .. }
                        | Operator::BrTable { .. }
                        | Operator::Return
                        | Operator::Unreachable
                        | Operator::Throw { .. }
                        | Operator::ThrowRef
                        | Operator::ReturnCall { .. }
                        | Operator::ReturnCallIndirect { .. }
                        | Operator::ReturnCallRef { .. }
                )
            {
                dead = true;
            }
            if inner == 1 && matches!(op, Operator::End) {
                // Conservatively, a nested construct's end is reachable.
                dead = false;
            }
            let instruction = match op {
                Operator::LocalGet { local_index } => Instruction::LocalGet(local_index + PARAMS),
                Operator::LocalSet { local_index } => Instruction::LocalSet(local_index + PARAMS),
                Operator::LocalTee { local_index } => Instruction::LocalTee(local_index + PARAMS),
                Operator::Br { relative_depth } => {
                    Instruction::Br(self.remap(level, inner, relative_depth, copy)?)
                }
                Operator::BrIf { relative_depth } => {
                    Instruction::BrIf(self.remap(level, inner, relative_depth, copy)?)
                }
                Operator::BrOnNull { relative_depth } => {
                    Instruction::BrOnNull(self.remap(level, inner, relative_depth, copy)?)
                }
                Operator::BrOnNonNull { relative_depth } => {
                    Instruction::BrOnNonNull(self.remap(level, inner, relative_depth, copy)?)
                }
                Operator::BrTable { ref targets } => {
                    let mut list = Vec::with_capacity(targets.len() as usize);
                    for target in targets.targets() {
                        list.push(self.remap(level, inner, target?, copy)?);
                    }
                    let default = self.remap(level, inner, targets.default(), copy)?;
                    Instruction::BrTable(Cow::Owned(list), default)
                }
                Operator::BrOnCast { relative_depth, .. }
                | Operator::BrOnCastFail { relative_depth, .. } => {
                    let depth = self.remap(level, inner, relative_depth, copy)?;
                    match self.imports.op(op)? {
                        Instruction::BrOnCast {
                            from_ref_type,
                            to_ref_type,
                            ..
                        } => Instruction::BrOnCast {
                            relative_depth: depth,
                            from_ref_type,
                            to_ref_type,
                        },
                        Instruction::BrOnCastFail {
                            from_ref_type,
                            to_ref_type,
                            ..
                        } => Instruction::BrOnCastFail {
                            relative_depth: depth,
                            from_ref_type,
                            to_ref_type,
                        },
                        _ => bail!("unexpected cast branch encoding"),
                    }
                }
                Operator::TryTable { ref try_table } => {
                    let mut catches = Vec::with_capacity(try_table.catches.len());
                    for catch in try_table.catches.clone() {
                        catches.push(self.catch(catch, level, inner, copy)?);
                    }
                    let ty = match self.imports.op(Operator::Block {
                        blockty: try_table.ty,
                    })? {
                        Instruction::Block(ty) => ty,
                        _ => bail!("unexpected block encoding"),
                    };
                    inner += 1;
                    Instruction::TryTable(ty, Cow::Owned(catches))
                }
                Operator::Try { .. }
                | Operator::Catch { .. }
                | Operator::CatchAll
                | Operator::Delegate { .. }
                | Operator::Rethrow { .. } => {
                    bail!("on-demand resume does not support legacy exception handling")
                }
                other => {
                    match other {
                        Operator::Block { .. } | Operator::Loop { .. } | Operator::If { .. } => {
                            inner += 1
                        }
                        Operator::End => inner = inner.wrapping_sub(1),
                        _ => {}
                    }
                    self.imports.op(other)?
                }
            };
            self.out.instruction(&instruction);
        }
        Ok(!dead)
    }
}
