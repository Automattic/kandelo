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
//! in. `landing.rs` finds where that code starts.
use crate::{
    landing::Walk,
    map::{Activation, Field, Slot, width},
    module::Imports,
    program::Program,
};
use alloc::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    vec,
    vec::Vec,
};
use anyhow::{Context, Result, bail, ensure};
use wasm_encoder::{Instruction, reencode::Reencode};
use wasm_posix_program_abi::abi;
use wasmparser::{BlockType, FrameKind, FunctionBody, Operator, ValType};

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
    program: &'p Program,
    imports: &'i mut Imports<'p>,
    ops: Vec<Operator<'a>>,
    frames: Vec<Frame>,
    exit_used: Vec<bool>,
    restart_used: Vec<bool>,
    out: Vec<Instruction<'a>>,
    /// The function ends as [`Shape::detached`] ones do: its body is inside a
    /// `try_table`, whose label stands for the function's.
    detached: bool,
    /// The source's tail calls, in a detached function, and which entry each
    /// source instruction has.
    tails: Vec<Tail<'a>>,
    tail_of: BTreeMap<usize, usize>,
    /// The local that says which tail call to make.
    tail_selector: u32,
}

/// One generated continuation: the code of an activation stopped at a
/// call, split where the in-flight call's results are needed. The module
/// puts the call to the next frame's continuation, or the leaf, there.
pub(crate) struct Continuation<'a> {
    /// Type index of `() -> R_F`, or of a detached function's type.
    pub ty: u32,
    pub locals: Vec<(u32, wasm_encoder::ValType)>,
    /// Frame restore and the wrappers, up to the in-flight call. For
    /// [`Shape::Saved`] also the in-flight call's outcome, so nothing goes
    /// between `before` and `after`.
    pub before: Vec<Instruction<'a>>,
    /// The rest of the function from the in-flight call.
    pub after: Vec<Instruction<'a>>,
    /// What the function returns: `R_F`, or `i32` for a detached function.
    pub results: Vec<ValType>,
    /// The results of the in-flight call, which the next frame returns.
    pub call_results: Vec<ValType>,
    /// The in-flight call is a continuation dispatcher's call to its entry.
    pub(crate) enters: bool,
}

/// Which frame a continuation is for, and how it connects to its neighbours.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Shape {
    /// A frame of a stack resumed whole: `() -> R_F`, which calls the next
    /// frame inward and returns to the next outward.
    Stacked,
    /// The outermost frame a fork saved on a guest-local continuation's
    /// stack: `(exnref) -> i32`. It calls the next frame inward, but its
    /// callers may still be saved in the continuation, so it ends as
    /// [`Shape::Saved`] does. The parameter is unused.
    Outermost,
    /// A frame saved in a guest-local continuation, resumed on its own:
    /// `(the in-flight call's results, exnref) -> i32`. A non-null exception
    /// is what the in-flight call threw. When the function is done, it
    /// tail-calls the resume function of its saved caller with its own
    /// results or exception, or returns when no caller is saved.
    Saved,
}

impl Shape {
    /// Whether the function hands its outcome to a saved caller.
    fn detached(self) -> bool {
        self != Shape::Stacked
    }
}

/// `ty` as a parameter that also has a default value.
fn nullable(ty: ValType) -> ValType {
    match ty {
        ValType::Ref(ty) => ValType::Ref(ty.nullable()),
        ty => ty,
    }
}

/// Type index of the resume function of a saved frame whose in-flight call
/// returns `results`.
pub(crate) fn saved_type(imports: &mut Imports<'_>, results: &[ValType]) -> u32 {
    let mut params: Vec<ValType> = results.iter().copied().map(nullable).collect();
    params.push(ValType::EXNREF);
    imports.function_type(&params, &[ValType::I32])
}

/// Build the continuation for `activation` stopped at call ordinal `call`,
/// from `body`, the body of its function read from the program.
pub(crate) fn continuation<'p, 'a>(
    program: &'p Program,
    imports: &mut Imports<'p>,
    body: &FunctionBody<'a>,
    activation: &Activation,
    call: u32,
    shape: Shape,
) -> Result<Continuation<'a>> {
    let wide = program.memory64()?;
    let signature = program.function_type(activation.function)?.clone();
    let mut validator = program.validator(activation.function)?;

    let mut locals: Vec<ValType> = signature.params().to_vec();
    let mut reader = body.get_locals_reader()?;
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

    let base = body.range().start;
    let mut offsets = Vec::new();
    let mut ops = Vec::new();
    let mut reader = body.get_operators_reader()?;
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

    let &end = activation
        .calls
        .get(call as usize)
        .context("call ordinal is outside the activation")?;
    let call_at = index_of(end)?
        .checked_sub(1)
        .context("resume map call ends at the start of its function")?;
    let callee_type = match &ops[call_at] {
        Operator::Call { function_index } => *program
            .functions
            .get(*function_index as usize)
            .context("call target out of range")?,
        Operator::CallIndirect { type_index, .. } | Operator::CallRef { type_index } => *type_index,
        other => bail!("resume call site is not a call: {other:?}"),
    };
    let callee = program.func_type(callee_type)?.clone();
    let enters = matches!(
        (&ops[call_at], program.named.continuations.and_then(|named| named.dispatcher)),
        (Operator::Call { function_index }, Some(dispatcher)) if *function_index == dispatcher.enter
    );
    let callee_operand = usize::from(!matches!(ops[call_at], Operator::Call { .. }));

    // Walk up to the call, recording the operand height before each
    // instruction.
    let mut heights = Vec::with_capacity(call_at + 1);
    let mut walk = Walk::new(validator);
    for (index, op) in ops[..call_at].iter().enumerate() {
        walk.arrive(index);
        heights.push(walk.validator.operand_stack_height() as usize);
        walk.pass(index, base + offsets[index], op)?;
    }
    walk.arrive(call_at);
    heights.push(walk.validator.operand_stack_height() as usize);
    let control = walk.validator.control_stack_height() as usize;
    ensure!(control == walk.levels().len(), "control stack mismatch");
    let mut frames = Vec::with_capacity(control);
    for level in 0..control {
        let frame = walk
            .validator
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
            opener: walk.levels()[level].opener,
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
    // The continuation supplies the call's results instead of making the
    // call, so it skips the argument code where that has no effect.
    let call_landing = walk.call_landing(&ops, call_at);
    let args = Dead::find(&ops, &heights, call_landing, call_at, below_args);
    let mut peeler = Peeler {
        program,
        imports,
        ops,
        exit_used: vec![false; control],
        restart_used: vec![false; control],
        frames,
        out: Vec::new(),
        detached: shape.detached(),
        tails: Vec::new(),
        tail_of: BTreeMap::new(),
        tail_selector: 0,
    };
    if peeler.detached {
        peeler.plan_tails(&mut locals)?;
    }
    let mut new_local = |ty: ValType| {
        locals.push(ty);
        locals.len() as u32 - 1
    };
    // The parameters, in the numbering of the source's locals.
    let mut params: Vec<u32> = Vec::new();
    if shape == Shape::Saved {
        params.extend(callee.results().iter().map(|&ty| new_local(nullable(ty))));
    }
    let detached = if shape.detached() {
        let exception = new_local(ValType::EXNREF);
        params.push(exception);
        Some(Detached {
            exception,
            slot: new_local(ValType::I32),
            results: signature.results(),
        })
    } else {
        None
    };

    // Open one wrapper per enclosing construct and rebuild its carryovers.
    for level in 0..control {
        if level > 0 {
            peeler.open_wrapper(level)?;
        }
        if level + 1 < control {
            if walk.has_operands_below(level) {
                let landing = walk.levels()[level].landing;
                let opener = peeler.frames[level + 1].opener;
                let inner_height = peeler.frames[level + 1].height;
                // The copied construct starts inside its arm, so its
                // parameters and condition are not needed.
                let dead = Dead::find(&peeler.ops, &heights, landing, opener, inner_height);
                peeler.translate_live(landing, &dead, level)?;
                for _ in inner_height..heights[dead.from] {
                    peeler.out.push(Instruction::Drop);
                }
            }
        } else {
            peeler.translate_live(call_landing, &args, level)?;
            for _ in below_args..heights[args.from] {
                peeler.out.push(Instruction::Drop);
            }
        }
    }
    // The in-flight call's results come from the next frame's continuation,
    // which the module calls here.
    let before = core::mem::take(&mut peeler.out);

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
            peeler.out.push(Instruction::Unreachable);
            false
        };
        if level == 0 {
            peeler.out.push(Instruction::End);
            break;
        }
        let mut copied = false;
        if peeler.frames[level].kind == Kind::Loop {
            if falls_through {
                peeler.out.push(Instruction::Br(1));
            }
            peeler.out.push(Instruction::End);
            if peeler.restart_used[level] {
                let frame = &peeler.frames[level];
                let (opener, construct_end) = (frame.opener, frame.construct_end);
                let instruction = peeler.imports.op(peeler.ops[opener].clone())?;
                peeler.out.push(instruction);
                peeler.translate(opener + 1..construct_end + 1, level, true)?;
                copied = true;
            } else {
                // Nothing restarts this loop, so the restart block's end is
                // unreachable.
                peeler.out.push(Instruction::Unreachable);
            }
        }
        peeler.out.push(Instruction::End);
        reachable = falls_through || peeler.exit_used[level] || copied;
    }
    let mut after = core::mem::take(&mut peeler.out);
    let (tails, tail_selector) = (core::mem::take(&mut peeler.tails), peeler.tail_selector);
    let imports = peeler.imports;

    // Restore only what the peeled code reads. Capture saved each value
    // live at the call in the shipped body, but the continuation starts
    // after the argument code and never runs the shipped body's earlier
    // paths, so some of those values are dead here.
    let mut reads = BTreeSet::new();
    for instruction in before.iter().chain(after.iter()) {
        if let Instruction::LocalGet(local) = instruction {
            reads.insert(*local);
        }
    }
    if let Some(scratch) = activation.scratch {
        reads.insert(scratch.base);
    }
    if let Some(Slot::Local(local)) = activation.selector {
        reads.insert(local);
    }
    let wanted = |field: &Field| match field.slot {
        Slot::Local(local) => reads.contains(&local),
        Slot::Scratch(_) => true,
    };

    // The source parameters and locals become locals; unused ones are
    // dropped below. The payload pointer is read from the cursor each time
    // rather than kept in a local: a local would enlarge every frame of the
    // resumed stack, while the loads run once per frame.
    let mut prologue: Vec<Instruction<'a>> = Vec::new();
    let mut access = [0; 3];
    for (slot, &accessor) in access.iter_mut().zip(&program.named.accessors) {
        *slot = imports
            .function_index(accessor)
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    }
    let frame_io = Restore {
        cursor: imports.cursor()?,
        wide,
        node_payload: program.node_payload_offset()?,
        locals: &locals,
        scratch: activation.scratch.map(|scratch| scratch.base),
        access,
    };
    for field in activation.fields.iter().filter(|field| wanted(field)) {
        frame_io.field(&mut prologue, field)?;
    }
    if let Some(scratch) = activation.scratch {
        let pointer = if wide { ValType::I64 } else { ValType::I32 };
        ensure!(
            locals.get(scratch.base as usize) == Some(&pointer),
            "scratch base is not a pointer local"
        );
        frame_io.copy(&mut prologue, scratch.base, 0, scratch.offset, scratch.bytes);
    }
    if let Some(selector) = activation.selector {
        let field = Field {
            slot: selector,
            ty: ValType::I32,
            offset: 8,
        };
        frame_io.field(&mut prologue, &field)?;
        // Restore the payload of the arm that caught last, as the shipped
        // body's capture saved it. Selector zero means no catch.
        prologue.push(Instruction::Block(wasm_encoder::BlockType::Empty));
        frame_io.get(&mut prologue, selector, ValType::I32)?;
        prologue.push(Instruction::I32Eqz);
        prologue.push(Instruction::BrIf(0));
        for arm in &activation.catch_arms {
            frame_io.get(&mut prologue, selector, ValType::I32)?;
            prologue.push(Instruction::I32Const(arm.selector as i32));
            prologue.push(Instruction::I32Eq);
            prologue.push(Instruction::If(wasm_encoder::BlockType::Empty));
            for field in arm.fields.iter().filter(|field| wanted(field)) {
                frame_io.field(&mut prologue, field)?;
            }
            prologue.push(Instruction::Br(1));
            prologue.push(Instruction::End);
        }
        prologue.push(Instruction::Unreachable);
        prologue.push(Instruction::End);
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
            if !reads.contains(&local) {
                continue;
            }
            let broad = match program.function_type(decoder)?.results() {
                [ValType::Ref(broad)] => *broad,
                _ => bail!("reference decoder does not return one reference"),
            };
            let decoder = imports
                .function_index(decoder)
                .map_err(|error| anyhow::anyhow!("{error:?}"))?;
            frame_io.load(&mut prologue, &frame_io.payload(), 12, ValType::I32)?;
            prologue.extend([
                Instruction::I32Const(i32::try_from(position)?),
                Instruction::Call(vector_get),
                Instruction::Call(decoder),
            ]);
            if expected.heap_type() != broad.heap_type() {
                let heap = imports
                    .heap_type(expected.heap_type())
                    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
                prologue.push(if expected.is_nullable() {
                    Instruction::RefCastNullable(heap)
                } else {
                    Instruction::RefCastNonNull(heap)
                });
            } else if !expected.is_nullable() {
                prologue.push(Instruction::RefAsNonNull);
            }
            prologue.push(Instruction::LocalSet(local));
        }
        for &local in &landing.nulls {
            let Some(&ValType::Ref(ty)) = locals.get(local as usize) else {
                bail!("null slot is not a reference local");
            };
            if !reads.contains(&local) {
                continue;
            }
            let heap = imports
                .heap_type(ty.heap_type())
                .map_err(|error| anyhow::anyhow!("{error:?}"))?;
            prologue.push(Instruction::RefNull(heap));
            prologue.push(Instruction::LocalSet(local));
        }
    }
    let (cursor, depth) = (imports.cursor()?, imports.depth());
    if shape == Shape::Saved {
        // The program frees the frame, and leaves the state in which its
        // helpers read references from the provider.
        let restored = imports.detach()?.restored;
        prologue.push(Instruction::Call(restored));
    } else {
        // The next frame of this program is the node this one links to. The
        // cursor and depth globals are described in `module`.
        frame_io.address(
            &mut prologue,
            &[Instruction::GlobalGet(cursor)],
            abi::KANDELO_FORK_RESUME_NODE_PREVIOUS_OFFSET,
        );
        // The link is a pointer: load it with the accessor of its width.
        prologue.extend([
            Instruction::Call(access[usize::from(wide)]),
            Instruction::GlobalSet(cursor),
        ]);
    }
    if let Some(depth) = depth {
        prologue.extend([
            Instruction::GlobalGet(depth),
            Instruction::I32Const(1),
            Instruction::I32Add,
            Instruction::GlobalSet(depth),
        ]);
    }
    if let Some(detached) = &detached {
        detached.open(imports, !tails.is_empty(), &mut prologue)?;
    }
    prologue.extend(before);
    let mut before = prologue;
    if let (Shape::Saved, Some(detached)) = (shape, &detached) {
        // What the in-flight call did: it threw, or returned.
        before.extend([
            Instruction::Block(wasm_encoder::BlockType::Empty),
            Instruction::LocalGet(detached.exception),
            Instruction::BrOnNull(0),
            Instruction::ThrowRef,
            Instruction::End,
        ]);
        for (&param, &ty) in params.iter().zip(callee.results()) {
            before.push(Instruction::LocalGet(param));
            if matches!(ty, ValType::Ref(ty) if !ty.is_nullable()) {
                before.push(Instruction::RefAsNonNull);
            }
        }
    }
    if let Some(detached) = &detached {
        detached.close(imports, &tails, tail_selector, &mut after)?;
    }

    // Declare only the locals the code uses, grouped by type.
    let mut used = BTreeSet::new();
    for instruction in before.iter().chain(after.iter()) {
        if let Instruction::LocalGet(local)
        | Instruction::LocalSet(local)
        | Instruction::LocalTee(local) = instruction
        {
            used.insert(*local);
        }
    }
    let mut groups: Vec<(wasm_encoder::ValType, Vec<u32>)> = Vec::new();
    for local in used {
        if params.contains(&local) {
            continue;
        }
        let &ty = locals
            .get(local as usize)
            .context("continuation uses an undeclared local")?;
        let ty = imports.value(ty)?;
        match groups.iter_mut().find(|(group, _)| *group == ty) {
            Some((_, members)) => members.push(local),
            None => groups.push((ty, vec![local])),
        }
    }
    // The parameters come first.
    let mut renumber: BTreeMap<u32, u32> = params.iter().copied().zip(0..).collect();
    let mut declared = Vec::with_capacity(groups.len());
    for (ty, members) in &groups {
        for &local in members {
            renumber.insert(local, renumber.len() as u32);
        }
        declared.push((members.len() as u32, *ty));
    }
    for instruction in before.iter_mut().chain(after.iter_mut()) {
        if let Instruction::LocalGet(local)
        | Instruction::LocalSet(local)
        | Instruction::LocalTee(local) = instruction
        {
            *local = renumber[local];
        }
    }

    let (ty, results) = match shape {
        Shape::Stacked => (
            imports.function_type(&[], signature.results()),
            signature.results().to_vec(),
        ),
        Shape::Outermost => (saved_type(imports, &[]), vec![ValType::I32]),
        Shape::Saved => (saved_type(imports, callee.results()), vec![ValType::I32]),
    };
    Ok(Continuation {
        ty,
        locals: declared,
        before,
        after,
        results,
        call_results: callee.results().to_vec(),
        enters,
    })
}

/// A tail call in the source of a detached function. The function cannot make
/// it as one, because it still has to hand the callee's results on.
struct Tail<'a> {
    /// Locals holding the operands, and the operands' types.
    operands: Vec<(u32, ValType)>,
    /// The same call, as an ordinary one.
    call: Instruction<'a>,
}

/// The code around a detached function's body ([`Shape`]):
///
/// ```text
/// block $threw (exnref)
///   block $host (externref exnref)
///     block $unwound (exnref)
///       block $tail
///         try_table (R_F) (unwind $unwound) (js $host) (all $threw)
///           <body>
///         end
///         <hand on the results>
///       end
///       try_table (R_F) <the same catches> <the chosen tail call> end
///       <hand on the results>
///     end
///     throw_ref
///   end
///   <throw the host's exception again>
/// end
/// <hand on the exception>
/// ```
///
/// `$tail` is there only when the source has tail calls. A capture that
/// unwinds passes: the callers still saved are not on the stack. So does an
/// exception of the host's own, such as the one that ends a process: it is not
/// the program's to catch, and bringing callers back for it would run them in
/// a process that is over.
struct Detached<'t> {
    /// The parameter holding what the in-flight call threw, or null.
    exception: u32,
    /// A local for the saved caller's site table slot.
    slot: u32,
    /// `R_F`.
    results: &'t [ValType],
}

impl Detached<'_> {
    /// Everything before the body.
    fn open(
        &self,
        imports: &mut Imports<'_>,
        tails: bool,
        out: &mut Vec<Instruction<'_>>,
    ) -> Result<()> {
        let threw = imports.block_type(&[ValType::EXNREF])?;
        let host = imports.block_type(&[ValType::EXTERNREF, ValType::EXNREF])?;
        out.extend([
            Instruction::Block(threw),
            Instruction::Block(host),
            Instruction::Block(threw),
        ]);
        if tails {
            out.push(Instruction::Block(wasm_encoder::BlockType::Empty));
        }
        self.guard(imports, u32::from(tails), out)
    }

    /// Open the `try_table`, `outer` labels inside `$unwound`.
    fn guard(
        &self,
        imports: &mut Imports<'_>,
        outer: u32,
        out: &mut Vec<Instruction<'_>>,
    ) -> Result<()> {
        use wasm_encoder::Catch;
        let results = imports.block_type(self.results)?;
        let detach = imports.detach()?;
        out.push(Instruction::TryTable(
            results,
            Cow::Owned(vec![
                Catch::OneRef { tag: detach.unwind, label: outer },
                Catch::OneRef { tag: detach.host, label: outer + 1 },
                Catch::AllRef { label: outer + 2 },
            ]),
        ));
        Ok(())
    }

    /// Everything after the body, whose last instruction closed the
    /// `try_table`.
    fn close<'a>(
        &self,
        imports: &mut Imports<'_>,
        tails: &[Tail<'a>],
        selector: u32,
        out: &mut Vec<Instruction<'a>>,
    ) -> Result<()> {
        self.hand_on_results(imports, out)?;
        if !tails.is_empty() {
            out.push(Instruction::End);
            self.guard(imports, 0, out)?;
            let results = imports.block_type(self.results)?;
            for (position, tail) in tails.iter().enumerate() {
                let last = position + 1 == tails.len();
                if !last {
                    out.extend([
                        Instruction::LocalGet(selector),
                        Instruction::I32Const(i32::try_from(position)?),
                        Instruction::I32Eq,
                        Instruction::If(results),
                    ]);
                }
                for &(local, ty) in &tail.operands {
                    out.push(Instruction::LocalGet(local));
                    if matches!(ty, ValType::Ref(ty) if !ty.is_nullable()) {
                        out.push(Instruction::RefAsNonNull);
                    }
                }
                out.push(tail.call.clone());
                if !last {
                    out.push(Instruction::Else);
                }
            }
            for _ in 1..tails.len() {
                out.push(Instruction::End);
            }
            out.push(Instruction::End);
            self.hand_on_results(imports, out)?;
        }
        out.extend([
            Instruction::End,
            Instruction::ThrowRef,
            Instruction::End,
            Instruction::LocalSet(self.exception),
            Instruction::Drop,
            Instruction::LocalGet(self.exception),
            Instruction::ThrowRef,
            Instruction::End,
        ]);
        // Hand the exception to the caller, or throw it when there is none.
        let detach = imports.detach()?;
        out.extend([
            Instruction::LocalSet(self.exception),
            Instruction::Call(detach.leave),
            Instruction::LocalTee(self.slot),
            Instruction::I32Eqz,
            Instruction::If(wasm_encoder::BlockType::Empty),
            Instruction::LocalGet(self.exception),
            Instruction::ThrowRef,
            Instruction::End,
        ]);
        for &ty in self.results {
            out.push(match ty {
                ValType::I32 => Instruction::I32Const(0),
                ValType::I64 => Instruction::I64Const(0),
                ValType::F32 => Instruction::F32Const(0.0.into()),
                ValType::F64 => Instruction::F64Const(0.0.into()),
                ValType::V128 => Instruction::V128Const(0),
                ValType::Ref(ty) => Instruction::RefNull(
                    imports
                        .heap_type(ty.heap_type())
                        .map_err(|error| anyhow::anyhow!("{error:?}"))?,
                ),
            });
        }
        out.push(Instruction::LocalGet(self.exception));
        self.call_caller(imports, out)?;
        out.push(Instruction::End);
        Ok(())
    }

    /// With `R_F` on the operand stack: tail-call the saved caller's resume
    /// function with it, or return when no caller is saved. Only a
    /// continuation's own outermost function has none: its entry, which
    /// returns nothing, or the dispatcher's callee, which returns an `i32`.
    fn hand_on_results(
        &self,
        imports: &mut Imports<'_>,
        out: &mut Vec<Instruction<'_>>,
    ) -> Result<()> {
        let detach = imports.detach()?;
        let through = if self.results.is_empty() {
            wasm_encoder::BlockType::Empty
        } else {
            wasm_encoder::BlockType::FunctionType(
                imports.function_type(self.results, self.results),
            )
        };
        out.extend([
            Instruction::Block(through),
            Instruction::Call(detach.leave),
            Instruction::LocalTee(self.slot),
            Instruction::I32Eqz,
            Instruction::BrIf(0),
            Instruction::RefNull(wasm_encoder::HeapType::Abstract {
                shared: false,
                ty: wasm_encoder::AbstractHeapType::Exn,
            }),
        ]);
        self.call_caller(imports, out)?;
        out.push(Instruction::End);
        out.push(match self.results {
            [] => Instruction::I32Const(0),
            [ValType::I32] => Instruction::Return,
            _ => Instruction::Unreachable,
        });
        if self.results.is_empty() {
            out.push(Instruction::Return);
        }
        Ok(())
    }

    fn call_caller(&self, imports: &mut Imports<'_>, out: &mut Vec<Instruction<'_>>) -> Result<()> {
        let sites = imports.detach()?.sites;
        out.extend([
            Instruction::LocalGet(self.slot),
            Instruction::ReturnCallIndirect {
                type_index: saved_type(imports, self.results),
                table_index: sites,
            },
        ]);
        Ok(())
    }
}

/// Code at the end of a landing whose values the continuation drops: the
/// in-flight call's arguments, or a construct's parameters and condition.
struct Dead {
    /// Where the dead code starts; the operand height there is the height
    /// to keep.
    from: usize,
    /// Starts of the two-instruction stores inside it that must still run,
    /// in order.
    stores: Vec<usize>,
}

impl Dead {
    /// Find dead code ending at `end` above operand height `keep`: back
    /// from `end`, while each instruction is pure and leaves the values at
    /// or below `keep` alone, to where the height first returns to `keep`.
    /// A store of a value pushed just before it (`i32.const k; local.set
    /// l`, the instrumenter's call-site marker) is self-contained and is
    /// kept. The code ran once already without trapping, so skipping it
    /// changes nothing else. Without such a point, nothing is dead.
    fn find(
        ops: &[Operator<'_>],
        heights: &[usize],
        start: usize,
        end: usize,
        keep: usize,
    ) -> Self {
        let mut stores = Vec::new();
        let mut at = end;
        while heights[at] > keep && at > start {
            if at >= start + 2
                && matches!(
                    ops[at - 1],
                    Operator::LocalSet { .. } | Operator::GlobalSet { .. }
                )
                && matches!(
                    ops[at - 2],
                    Operator::LocalGet { .. }
                        | Operator::GlobalGet { .. }
                        | Operator::I32Const { .. }
                        | Operator::I64Const { .. }
                        | Operator::F32Const { .. }
                        | Operator::F64Const { .. }
                )
            {
                stores.push(at - 2);
                at -= 2;
            } else if pure(&ops[at - 1]) {
                at -= 1;
            } else {
                break;
            }
        }
        if heights[at] != keep {
            return Self {
                from: end,
                stores: Vec::new(),
            };
        }
        stores.reverse();
        Self { from: at, stores }
    }
}

/// Whether removing `op` cannot change what the program does after it: it
/// only reads state and pushes at most one value.
fn pure(op: &Operator<'_>) -> bool {
    use Operator as O;
    matches!(
        op,
        O::Nop
            | O::LocalGet { .. }
            | O::GlobalGet { .. }
            | O::I32Const { .. }
            | O::I64Const { .. }
            | O::F32Const { .. }
            | O::F64Const { .. }
            | O::RefNull { .. }
            | O::RefFunc { .. }
            | O::I32Load { .. }
            | O::I64Load { .. }
            | O::F32Load { .. }
            | O::F64Load { .. }
            | O::I32Load8S { .. }
            | O::I32Load8U { .. }
            | O::I32Load16S { .. }
            | O::I32Load16U { .. }
            | O::I64Load8S { .. }
            | O::I64Load8U { .. }
            | O::I64Load16S { .. }
            | O::I64Load16U { .. }
            | O::I64Load32S { .. }
            | O::I64Load32U { .. }
            | O::I32Eqz
            | O::I32Eq
            | O::I32Ne
            | O::I32LtS
            | O::I32LtU
            | O::I32GtS
            | O::I32GtU
            | O::I32LeS
            | O::I32LeU
            | O::I32GeS
            | O::I32GeU
            | O::I64Eqz
            | O::I64Eq
            | O::I64Ne
            | O::I64LtS
            | O::I64LtU
            | O::I64GtS
            | O::I64GtU
            | O::I64LeS
            | O::I64LeU
            | O::I64GeS
            | O::I64GeU
            | O::I32Add
            | O::I32Sub
            | O::I32Mul
            | O::I32And
            | O::I32Or
            | O::I32Xor
            | O::I32Shl
            | O::I32ShrS
            | O::I32ShrU
            | O::I32Rotl
            | O::I32Rotr
            | O::I64Add
            | O::I64Sub
            | O::I64Mul
            | O::I64And
            | O::I64Or
            | O::I64Xor
            | O::I64Shl
            | O::I64ShrS
            | O::I64ShrU
            | O::I64Rotl
            | O::I64Rotr
            | O::I32WrapI64
            | O::I64ExtendI32S
            | O::I64ExtendI32U
            | O::Select
            | O::TypedSelect { .. }
    )
}

/// Frame restore code: moves saved scalars from the payload to their slots.
///
/// It reaches program memory only through the program's memory accessors
/// (`KANDELO_FORK_RESUME_MAP_SECTION`), never with its own loads, stores or
/// copies. A program whose memory accesses are rewritten after
/// instrumentation (shared-memory translation) has its accessors rewritten
/// too, so this code addresses memory as the program's own code does.
/// Addresses are summed with an add of the memory's pointer type where a
/// memarg offset would trap on overflow; the payload and scratch addresses
/// come from frame storage and the program's own stack, so the sum does not
/// wrap.
struct Restore<'l> {
    /// The program's cursor global, at this frame's node.
    cursor: u32,
    /// Whether the program's memory is 64-bit, so addresses are i64.
    wide: bool,
    /// Where the payload starts in a node.
    node_payload: u32,
    locals: &'l [ValType],
    /// The local holding the scratch base, once restored.
    scratch: Option<u32>,
    /// Generated-module indices of the load i32, load i64 and copy
    /// accessors.
    access: [u32; 3],
}

impl Restore<'_> {
    /// This frame's payload pointer: the payload of the node at the cursor,
    /// which the prologue advances only at its end.
    fn payload(&self) -> [Instruction<'static>; 3] {
        [
            Instruction::GlobalGet(self.cursor),
            self.pointer(self.node_payload),
            self.add(),
        ]
    }

    /// `value` as a constant of the memory's pointer type.
    fn pointer(&self, value: u32) -> Instruction<'static> {
        if self.wide {
            Instruction::I64Const(i64::from(value))
        } else {
            Instruction::I32Const(value as i32)
        }
    }

    /// The add of the memory's pointer type.
    fn add(&self) -> Instruction<'static> {
        if self.wide { Instruction::I64Add } else { Instruction::I32Add }
    }

    /// Push `address + offset`.
    fn address(&self, out: &mut Vec<Instruction<'_>>, address: &[Instruction<'static>], offset: u32) {
        out.extend_from_slice(address);
        if offset != 0 {
            out.push(self.pointer(offset));
            out.push(self.add());
        }
    }

    /// Push the `ty` value at `address + offset`.
    fn load(
        &self,
        out: &mut Vec<Instruction<'_>>,
        address: &[Instruction<'static>],
        offset: u32,
        ty: ValType,
    ) -> Result<()> {
        let word = |out: &mut Vec<Instruction<'_>>, offset: u32, wide: bool| {
            self.address(out, address, offset);
            out.push(Instruction::Call(self.access[usize::from(wide)]));
        };
        match ty {
            ValType::I32 => word(out, offset, false),
            ValType::I64 => word(out, offset, true),
            ValType::F32 => {
                word(out, offset, false);
                out.push(Instruction::F32ReinterpretI32);
            }
            ValType::F64 => {
                word(out, offset, true);
                out.push(Instruction::F64ReinterpretI64);
            }
            ValType::V128 => {
                word(out, offset, true);
                out.push(Instruction::I64x2Splat);
                word(out, offset.checked_add(8).context("payload offset overflow")?, true);
                out.push(Instruction::I64x2ReplaceLane(1));
            }
            ValType::Ref(_) => bail!("reference field in scalar frame"),
        }
        Ok(())
    }

    /// Copy `bytes` from payload offset `from` to `offset` past the address
    /// in local `base`.
    fn copy(&self, out: &mut Vec<Instruction<'_>>, base: u32, offset: u32, from: u32, bytes: u32) {
        self.address(out, &[Instruction::LocalGet(base)], offset);
        self.address(out, &self.payload(), from);
        out.push(self.pointer(bytes));
        out.push(Instruction::Call(self.access[2]));
    }

    fn field(&self, out: &mut Vec<Instruction<'_>>, field: &Field) -> Result<()> {
        match field.slot {
            Slot::Local(local) => {
                ensure!(
                    self.locals.get(local as usize) == Some(&field.ty),
                    "resume map field does not match its local"
                );
                self.load(out, &self.payload(), field.offset, field.ty)?;
                out.push(Instruction::LocalSet(local));
            }
            Slot::Scratch(offset) => {
                let base = self
                    .scratch
                    .context("scratch slot without scratch storage")?;
                // The value's bytes go back unchanged, whatever its type.
                self.copy(out, base, offset, field.offset, width(field.ty));
            }
        }
        Ok(())
    }

    fn get(&self, out: &mut Vec<Instruction<'_>>, slot: Slot, ty: ValType) -> Result<()> {
        match slot {
            Slot::Local(local) => {
                ensure!(
                    self.locals.get(local as usize) == Some(&ty),
                    "resume map slot does not match its local"
                );
                out.push(Instruction::LocalGet(local));
            }
            Slot::Scratch(offset) => {
                let base = self
                    .scratch
                    .context("scratch slot without scratch storage")?;
                self.load(out, &[Instruction::LocalGet(base)], offset, ty)?;
            }
        }
        Ok(())
    }
}

impl<'a> Peeler<'_, 'a, '_> {
    /// Give every tail call of the source its operand locals.
    fn plan_tails(&mut self, locals: &mut Vec<ValType>) -> Result<()> {
        for index in 0..self.ops.len() {
            let (ty, callee, call) = match self.ops[index] {
                Operator::ReturnCall { function_index } => (
                    *self
                        .program
                        .functions
                        .get(function_index as usize)
                        .context("tail call target out of range")?,
                    None,
                    Operator::Call { function_index },
                ),
                Operator::ReturnCallIndirect { type_index, table_index } => (
                    type_index,
                    Some(match self.program.tables.get(table_index as usize) {
                        Some(table) if table.table64 => ValType::I64,
                        _ => ValType::I32,
                    }),
                    Operator::CallIndirect { type_index, table_index },
                ),
                Operator::ReturnCallRef { type_index } => (
                    type_index,
                    Some(ValType::Ref(
                        wasmparser::RefType::new(
                            true,
                            wasmparser::HeapType::Concrete(
                                wasmparser::UnpackedIndex::Module(type_index),
                            ),
                        )
                        .context("tail call type out of range")?,
                    )),
                    Operator::CallRef { type_index },
                ),
                _ => continue,
            };
            let params = self.program.func_type(ty)?.params().to_vec();
            let operands = params
                .into_iter()
                .chain(callee)
                .map(|ty| {
                    locals.push(nullable(ty));
                    (locals.len() as u32 - 1, ty)
                })
                .collect();
            let call = self.imports.op(call)?;
            self.tail_of.insert(index, self.tails.len());
            self.tails.push(Tail { operands, call });
        }
        if !self.tails.is_empty() {
            locals.push(ValType::I32);
            self.tail_selector = locals.len() as u32 - 1;
        }
        Ok(())
    }

    fn open_wrapper(&mut self, level: usize) -> Result<()> {
        let frame = &self.frames[level];
        let (params, results) = self.block_signature(frame.block_type)?;
        let out = self.imports.block_type(&results)?;
        match frame.kind {
            Kind::Loop => {
                self.out.push(Instruction::Block(out));
                let restart = self.imports.block_type(&params)?;
                self.out.push(Instruction::Block(restart));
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
                    .push(Instruction::TryTable(out, Cow::Owned(catches)));
            }
            _ => {
                self.out.push(Instruction::Block(out));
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
        let tag = |imports: &mut Imports<'_>, tag| {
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

    /// Copy `start..dead.from` and the stores inside the dead code.
    fn translate_live(&mut self, start: usize, dead: &Dead, level: usize) -> Result<()> {
        self.translate(start..dead.from, level, false)?;
        for &store in &dead.stores {
            self.translate(store..store + 2, level, false)?;
        }
        Ok(())
    }

    /// Whether the call at `index` is a fork sink's, to the code that resumes
    /// it in place: `RESUME_IN_PLACE`, the entry's table slot, the call.
    ///
    /// WHY such a call becomes a tail call here: the new code is this frame
    /// from the same point, so it replaces this copy. Were it only called, a
    /// loop that forks would leave one copy on the stack for each fork, with
    /// the instance holding its code, until the stack or memory ran out. The
    /// new code also gives back the frame's scratch storage, to the same
    /// address, so nothing after the call is lost. The shipped body's own call
    /// stays: it runs once, below every generated copy.
    fn resumes_in_place(&self, index: usize) -> bool {
        let Some(import) = self.program.resume_in_place else {
            return false;
        };
        index >= 2
            && matches!(self.ops[index - 1], Operator::I32Const { .. })
            && matches!(
                self.ops[index - 2],
                Operator::Call { function_index } if function_index == import
            )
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
            if self.detached {
                // The function's own label is the `try_table` around its
                // body, and the one outside that starts the tail calls.
                if let Some(&tail) = self.tail_of.get(&index) {
                    let label = self.remap(level, inner, inner + level as u32, copy)? + 1;
                    for &(local, _) in self.tails[tail].operands.iter().rev() {
                        self.out.push(Instruction::LocalSet(local));
                    }
                    self.out.extend([
                        Instruction::I32Const(i32::try_from(tail)?),
                        Instruction::LocalSet(self.tail_selector),
                        Instruction::Br(label),
                    ]);
                    continue;
                }
                if matches!(op, Operator::Return) {
                    let label = self.remap(level, inner, inner + level as u32, copy)?;
                    self.out.push(Instruction::Br(label));
                    continue;
                }
            }
            let instruction = match op {
                Operator::CallIndirect { type_index, table_index }
                    if !self.detached && self.resumes_in_place(index) =>
                {
                    dead |= inner == 0;
                    self.imports.op(Operator::ReturnCallIndirect { type_index, table_index })?
                }
                Operator::LocalGet { local_index } => Instruction::LocalGet(local_index),
                Operator::LocalSet { local_index } => Instruction::LocalSet(local_index),
                Operator::LocalTee { local_index } => Instruction::LocalTee(local_index),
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
            self.out.push(instruction);
        }
        Ok(!dead)
    }
}
