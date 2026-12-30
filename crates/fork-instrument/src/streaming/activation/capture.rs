use super::{
    CatchLimits, FrozenReferenceKinds, NativeCatchPlan, NativeReferenceIo, TailTransferPlan,
    tails::is_tail_transfer,
};
use crate::streaming::runtime::{load, ptr_const, store};
use crate::streaming::{
    CallContinuation, ContinuationHooks, ContinuationLimits, ContinuationPlan,
    DispatchEnvironment, DispatchLimits, DispatchRecord, FrameEnvironment, FrameLayout, FrameSave, FunctionIr,
    LocalKey, NativeRuntimeIndices, RegionId, RegionKind, Scan, SourceInstruction, SourceTypes,
    emit_continuation_dispatch, plan_continuations_with,
};
use anyhow::{Context, Result, ensure};
use std::{borrow::Cow, collections::BTreeSet};
use wasm_encoder::{
    BlockType, Catch, Function, Instruction, MemArg, ValType,
    reencode::{Error, Reencode},
};

pub struct NativeActivationPlan {
    pub continuation: ContinuationPlan,
    pub call_selector: Option<LocalKey>,
    pub results: Vec<ValType>,
    pub environment: FrameEnvironment,
    pub reference_io: Option<NativeReferenceIo>,
    pub tail_transfers: Option<TailTransferPlan>,
    pub catches: NativeCatchPlan,
}
impl NativeActivationPlan {
    /// The resume record of this activation after its emission.
    pub fn resume_record(
        &self,
        ordinal: u32,
        runtime: NativeRuntimeIndices,
        dispatch: DispatchRecord,
    ) -> Result<ActivationResumeRecord> {
        let layout = &self.continuation.frame;
        let slot = |key: LocalKey| -> Result<ResumeSlot> {
            Ok(
                match layout
                    .scratch
                    .as_ref()
                    .and_then(|scratch| scratch.offsets.get(&key))
                {
                    Some(&(_, offset)) => ResumeSlot::Scratch(offset),
                    None => ResumeSlot::Local(layout.local_index(key)?),
                },
            )
        };
        let mut fields = Vec::new();
        for field in &layout.fields {
            if is_stored_in_wasm_local(layout, field.local) {
                fields.push(ResumeField {
                    slot: slot(field.local)?,
                    ty: field.ty,
                    offset: field.offset,
                });
            }
        }
        let scratch = layout
            .scratch
            .as_ref()
            .map(|scratch| {
                Ok::<_, anyhow::Error>((
                    layout.local_index(scratch.base)?,
                    scratch.node_spill_start,
                    scratch.spill_bytes,
                ))
            })
            .transpose()?;
        let mut catch_arms = Vec::new();
        if self.catches.selector.is_some() {
            for arm in &layout.catch {
                let mut fields = Vec::with_capacity(arm.fields.len());
                for field in &arm.fields {
                    fields.push(ResumeField {
                        slot: slot(field.local)?,
                        ty: field.ty,
                        offset: field.offset,
                    });
                }
                catch_arms.push((arm.selector, fields));
            }
        }
        let plan = &self.continuation.references;
        let references = match &self.reference_io {
            Some(io)
                if !plan.slots.is_empty()
                    || plan.null_locals_by_call.iter().any(|n| !n.is_empty()) =>
            {
                let mut calls = Vec::with_capacity(plan.slots_by_call.len());
                for (slots, nulls) in plan.slots_by_call.iter().zip(&plan.null_locals_by_call) {
                    let slots = slots
                        .iter()
                        .map(|&index| {
                            Ok((
                                layout.local_index(plan.slots[index].local)?,
                                io.decoder(index, runtime.codecs)?,
                            ))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let nulls = nulls
                        .iter()
                        .map(|&(local, _)| layout.local_index(local))
                        .collect::<Result<Vec<_>>>()?;
                    calls.push((slots, nulls));
                }
                Some(ResumeReferences {
                    vector_get: runtime.reference_vector_get,
                    calls,
                })
            }
            Some(_) => None,
            None => {
                ensure!(
                    plan.slots.is_empty(),
                    "reference frame I/O is not installed for an activation"
                );
                None
            }
        };
        Ok(ActivationResumeRecord {
            ordinal,
            payload_size: layout.size,
            fields,
            scratch,
            selector: self.catches.selector.map(slot).transpose()?,
            catch_arms,
            references,
            dispatch,
        })
    }
    #[allow(clippy::too_many_arguments)]
    pub fn plan<T: Reencode>(
        scan: &Scan<'_>,
        body: &FunctionIr<'_>,
        source_types: &SourceTypes,
        map: &mut T,
        environment: FrameEnvironment,
        targets: &BTreeSet<u32>,
        limits: ContinuationLimits,
    ) -> Result<Self>
    where
        T::Error: std::error::Error + Send + Sync + 'static,
    {
        let types = scan.types.as_ref();
        let signature = types
            .get(types.core_type_at_in_module(body.type_index))
            .context("unknown activation signature")?
            .composite_type
            .unwrap_func();
        let results = signature
            .results()
            .iter()
            .map(|&t| source_types.value_type(map, t))
            .collect::<Result<Vec<_>>>()?;
        let mut catches = NativeCatchPlan::discover(
            scan,
            body,
            source_types,
            map,
            CatchLimits {
                metadata_bytes: limits.metadata_bytes,
                work: limits.work,
            },
        )?;
        let (continuation, call_selector) = plan_continuations_with(
            scan,
            body,
            source_types,
            map,
            environment,
            targets,
            limits,
            |frame, calls, _, references| {
                if is_large_interpreter(body, calls) {
                    frame.use_interpreter_scratch(body);
                }
                catches.allocate(frame, references)?;
                if calls.len() > 1 {
                    Ok(Some(frame.temporary(ValType::I32)?))
                } else {
                    Ok(None)
                }
            },
        )?;
        ensure!(
            !continuation.calls.is_empty(),
            "activation has no ordinary call landings"
        );
        Ok(Self {
            continuation,
            call_selector,
            results,
            environment,
            reference_io: None,
            tail_transfers: None,
            catches,
        })
    }
    pub fn bind_tail_transfers(&mut self, tails: TailTransferPlan) -> Result<()> {
        ensure!(
            tails.function() == self.continuation.function,
            "tail plan names another activation"
        );
        self.tail_transfers = Some(tails);
        Ok(())
    }
    pub fn bind_reference_io(&mut self, kinds: &FrozenReferenceKinds, budget: usize) -> Result<()> {
        self.reference_io = Some(NativeReferenceIo::plan(
            &self.continuation.references,
            kinds,
            budget,
        )?);
        Ok(())
    }
}

/// Whether `body` is a large interpreter: a loop around a switch of at least 64
/// cases, with a call that can be saved in the loop. Such a function keeps more
/// of its state in linear memory ([`FrameBuilder::use_interpreter_scratch`]).
///
/// WHY only these: the policy was chosen for functions compiled twice, once to
/// run and once to be re-entered, and that is why the choice depends on the
/// loop and the switch. The second copy is gone, and with it most of the reason,
/// but dropping the policy changes the code and the frames of the largest
/// interpreters, which needs measuring first.
///
/// [`FrameBuilder::use_interpreter_scratch`]: crate::streaming::FrameBuilder::use_interpreter_scratch
fn is_large_interpreter(body: &FunctionIr<'_>, calls: &[CallContinuation]) -> bool {
    if !(2_048..=16_384).contains(&body.instructions.len())
        || body
            .regions
            .iter()
            .any(|region| matches!(region.kind, RegionKind::TryTable | RegionKind::LegacyTry))
    {
        return false;
    }
    let largest_switch = body
        .instructions
        .iter()
        .filter_map(|source| match &source.operation {
            wasmparser::Operator::BrTable { targets } if source.retained && targets.len() >= 64 => {
                Some((targets.len(), source.region))
            }
            _ => None,
        })
        .max_by_key(|&(targets, _)| targets);
    let mut region = largest_switch.map(|(_, region)| region);
    while let Some(RegionId(index)) = region {
        let source = &body.regions[index];
        if let (RegionKind::Loop, Some(start)) = (source.kind, source.opener)
            && !matches!(source.signature, wasmparser::BlockType::FuncType(_))
        {
            return calls
                .iter()
                .any(|call| start < call.instruction && call.instruction < source.end);
        }
        region = source.parent;
    }
    false
}

/// How an activation leaves once its frame is saved.
#[derive(Clone, Copy, Debug)]
pub enum CaptureExit {
    /// Throw the private unwind on to the caller.
    Unwind,
    /// Call this `() -> results` helper, which does so unless frame storage has
    /// run out (`ActivationSupportCatalog::capture_end`).
    Helper(u32),
    /// A sink's callers never unwind, so its capture ends here, and it resumes
    /// in place through a function of type `signature`, `() -> results`.
    Sink { signature: u32 },
}

#[derive(Clone, Copy, Debug)]
pub struct ActivationEmission<'a> {
    pub runtime: NativeRuntimeIndices,
    pub frame_select: u32,
    pub function_ordinal: u32,
    pub result_block: BlockType,
    /// The shared helpers that save its scalars.
    pub save_scalars: Option<&'a FrameSave>,
    pub exit: CaptureExit,
}

/// Where a restored value goes: a Wasm local, or a byte offset from the
/// activation's scratch base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeSlot {
    Local(u32),
    Scratch(u32),
}

/// How each call's live reference locals come back: by position in the
/// frame's reference vector (the ordinal at payload offset 12), read with
/// `vector_get` and converted by a decoder helper, or set to null.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeReferences {
    pub vector_get: u32,
    /// Indexed by call ordinal: `(local, decoder)` per vector position, and
    /// the locals that are null at that call.
    pub calls: Vec<(Vec<(u32, u32)>, Vec<u32>)>,
}

/// A saved scalar: where it goes, its type and its payload offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResumeField {
    pub slot: ResumeSlot,
    pub ty: ValType,
    pub offset: u32,
}

/// What a resume generator needs to re-enter one activation, in
/// output index spaces. Offsets are relative to the start of the emitted
/// function body (its local declarations included).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivationResumeRecord {
    pub ordinal: u32,
    pub payload_size: u32,
    /// Saved scalars held in Wasm locals.
    pub fields: Vec<ResumeField>,
    /// Scratch spill storage: `(base local, payload offset, bytes)`; the
    /// generator copies the bytes back to the restored base.
    pub scratch: Option<(u32, u32, u32)>,
    /// Where the catch selector lives; it is saved at payload offset 8.
    pub selector: Option<ResumeSlot>,
    /// Per catch arm: its selector value and the payload it saves.
    pub catch_arms: Vec<(u32, Vec<ResumeField>)>,
    /// Reference locals, restored from the frame's reference vector.
    pub references: Option<ResumeReferences>,
    pub dispatch: DispatchRecord,
}

/// Emit the source with the wrapper that saves its frame. Generated code
/// resumes the frame and nothing re-enters this function, so the wrapper has
/// only the labels the capture itself uses. Without scratch storage:
///
/// ```text
/// block $captured
///   try_table (results) (catch $unwind $captured)
///     <source>
///   end
///   return
/// end
/// <save the frame and leave>
/// ```
///
/// Source returns stay returns. With scratch storage every way out has to
/// release it, so returns branch to an outer typed block instead, and
/// `$escaping` catches what the function throws:
///
/// ```text
/// <reserve>
/// block $exit (results)
///   block $escaping (exnref)
///     try_table (catch_all_ref $escaping)
///       <the code above, with `br $exit` for `return`>
///     end
///     unreachable
///   end
///   <release>
///   throw_ref
/// end
/// <release>
/// ```
///
/// A function without scratch does not catch what it does not handle: engines
/// pay for each handler and each throw, and Firefox searches every handler in
/// the module, in order, for each frame an exception reaches.
///
/// The resume generator copies this wrapper around the code after a saved call
/// (`crates/fork-resume/src/peel.rs`) and needs nothing here but a try_table
/// that catches the unwind outside the source.
pub fn emit_native_activation<T: ContinuationHooks>(
    body: &FunctionIr<'_>,
    plan: &NativeActivationPlan,
    emission: ActivationEmission<'_>,
    hooks: &mut T,
    limits: DispatchLimits,
    record: &mut DispatchRecord,
) -> Result<Function>
where
    T::Error: std::error::Error + Send + Sync + 'static,
{
    let layout = &plan.continuation.frame;
    let references = &plan.continuation.references;
    let runtime = emission.runtime;
    ensure!(
        plan.environment.memory.is_some(),
        "activation requires linear memory"
    );
    ensure!(
        plan.tail_transfers.is_some()
            || body
                .instructions
                .iter()
                .all(|source| !source.retained || !is_tail_transfer(&source.operation)),
        "native activation tail-transfer plan is not installed"
    );
    ensure!(
        plan.reference_io.is_some()
            || (references.slots.is_empty()
                && references.null_locals_by_call.iter().all(Vec::is_empty)),
        "native activation reference-frame I/O is not installed"
    );
    plan.catches.validate_emission()?;
    // Only a fork capture can run out of storage or end at a sink.
    ensure!(
        matches!(emission.exit, CaptureExit::Unwind) == runtime.in_place.is_none(),
        "activations leave a fork capture through the in-place resume entities"
    );
    let scratch = layout.scratch.is_some();
    let mut output = layout.new_function();
    if scratch {
        layout.emit_scratch_reserve(&mut output, limits.output_bytes)?;
        output.instruction(&Instruction::Block(emission.result_block));
        output.instruction(&Instruction::Block(BlockType::Result(ValType::EXNREF)));
        output.instruction(&Instruction::TryTable(
            BlockType::Empty,
            Cow::Owned(vec![Catch::AllRef { label: 0 }]),
        ));
    }
    output.instruction(&Instruction::Block(BlockType::Empty));
    output.instruction(&Instruction::TryTable(
        emission.result_block,
        Cow::Owned(vec![Catch::One {
            tag: runtime.unwind_tag,
            label: 0,
        }]),
    ));
    emit_continuation_dispatch(
        body,
        &plan.continuation,
        &mut CaptureHooks {
            hooks,
            selector: plan.call_selector,
            tails: plan.tail_transfers.as_ref(),
            catches: &plan.catches,
            runtime,
        },
        &mut output,
        DispatchEnvironment {
            enclosing_blocks: if scratch { 5 } else { 2 },
            function_exit_block: scratch.then_some(0),
        },
        limits,
        record,
    )?;
    output.instruction(&Instruction::End);
    // Inside `$captured`: `$exit` is three labels out.
    output.instruction(&if scratch {
        Instruction::Br(3)
    } else {
        Instruction::Return
    });
    output.instruction(&Instruction::End);
    emit_scratch_cleanup_outside_local_capture(layout, runtime, &mut output, |output| {
        layout.emit_scratch_reseed(runtime.state_global, output, limits.output_bytes)
    })?;
    select_frame(plan, emission, &mut output, limits.output_bytes)?;
    save_frame(plan, emission, &mut output, limits.output_bytes)?;
    let returns = match emission.exit {
        CaptureExit::Sink { signature } => {
            // `FrozenActivationSupport::capture_end` does this for a frame at
            // which storage ran out.
            runtime
                .in_place
                .context("a fork sink in a program that cannot fork")?
                .emit(signature, &mut output);
            true
        }
        CaptureExit::Helper(helper) => {
            output.instruction(&Instruction::Call(helper));
            true
        }
        CaptureExit::Unwind => {
            output.instruction(&Instruction::Throw(runtime.unwind_tag));
            false
        }
    };
    if scratch {
        if returns {
            output.instruction(&Instruction::Br(2)); // `$exit`
        }
        output.instruction(&Instruction::End);
        output.instruction(&Instruction::Unreachable);
        output.instruction(&Instruction::End);
        emit_scratch_cleanup_outside_local_capture(layout, runtime, &mut output, |output| {
            layout.emit_scratch_release(output, limits.output_bytes)
        })?;
        output.instruction(&Instruction::ThrowRef);
        output.instruction(&Instruction::End);
        layout.emit_scratch_release(&mut output, limits.output_bytes)?;
    }
    output.instruction(&Instruction::End);
    ensure!(
        output.byte_len() <= limits.output_bytes,
        "native activation exceeds output budget"
    );
    Ok(output)
}

/// Reserve storage for this activation's frame and record its call in it.
fn select_frame(
    plan: &NativeActivationPlan,
    emission: ActivationEmission<'_>,
    output: &mut Function,
    limit: usize,
) -> Result<()> {
    let layout = &plan.continuation.frame;
    if let Some(selector) = plan.call_selector {
        layout.emit_get(selector, output, limit)?;
    } else {
        output.instruction(&Instruction::I32Const(0));
    }
    output.instruction(&ptr_const(plan.environment.pointer, i64::from(layout.size)));
    output.instruction(&Instruction::Call(emission.frame_select));
    Ok(())
}

fn emit_scratch_cleanup_outside_local_capture(
    layout: &FrameLayout,
    runtime: NativeRuntimeIndices,
    output: &mut Function,
    emit_cleanup: impl FnOnce(&mut Function) -> Result<()>,
) -> Result<()> {
    if layout.scratch.is_none() {
        return Ok(());
    }
    // The SDK's local frame transport runs guest code on the suspended
    // stack. Keep its pointer below all live source frames until the
    // continuation dispatcher switches back to the caller's stack.
    if let Some(kind) = runtime.local_kind() {
        output.instruction(&Instruction::GlobalGet(kind));
        output.instruction(&Instruction::I32Eqz);
    } else {
        return emit_cleanup(output);
    }
    output.instruction(&Instruction::If(BlockType::Empty));
    emit_cleanup(output)?;
    output.instruction(&Instruction::End);
    Ok(())
}

fn frame_field(plan: &NativeActivationPlan, ty: ValType, offset: u32) -> MemArg {
    MemArg {
        offset: u64::from(offset),
        align: match ty {
            ValType::I32 | ValType::F32 => 2,
            ValType::I64 | ValType::F64 => 3,
            ValType::V128 => 4,
            _ => unreachable!(),
        },
        memory_index: plan.environment.memory.unwrap(),
    }
}
fn emit_frame_address(
    plan: &NativeActivationPlan,
    runtime: NativeRuntimeIndices,
    output: &mut Function,
) {
    output.instruction(&Instruction::GlobalGet(runtime.buf_global));
    output.instruction(&load(
        plan.environment.pointer,
        frame_field(plan, plan.environment.pointer, 0),
    ));
}
fn is_stored_in_wasm_local(layout: &FrameLayout, key: LocalKey) -> bool {
    !layout
        .scratch
        .as_ref()
        .is_some_and(|s| s.offsets.contains_key(&key))
}
fn save_frame(
    plan: &NativeActivationPlan,
    emission: ActivationEmission<'_>,
    output: &mut Function,
    limit: usize,
) -> Result<()> {
    let runtime = emission.runtime;
    let layout = &plan.continuation.frame;
    if let Some(save) = emission.save_scalars {
        let scalars: Vec<_> = layout
            .fields
            .iter()
            .map(|field| field.local)
            .filter(|&local| is_stored_in_wasm_local(layout, local))
            .collect();
        let (with_header, mut rest) = scalars.split_at(save.with_header);
        for group in &save.groups {
            output.instruction(&Instruction::I32Const(group.offset as i32));
            let (scalars, after) = rest.split_at(group.scalars);
            for &local in scalars {
                layout.emit_get(local, output, limit)?;
            }
            output.instruction(&Instruction::Call(group.function));
            rest = after;
        }
        output.instruction(&Instruction::I32Const(emission.function_ordinal as i32));
        if let Some(selector) = plan.catches.selector {
            layout.emit_get(selector, output, limit)?;
        }
        for &local in with_header {
            layout.emit_get(local, output, limit)?;
        }
        output.instruction(&Instruction::Call(save.header));
    } else {
        for (offset, value) in [(0, emission.function_ordinal), (8, 0), (12, 0)] {
            emit_frame_address(plan, runtime, output);
            if offset == 8 && plan.catches.selector.is_some() {
                layout.emit_get(plan.catches.selector.unwrap(), output, limit)?;
            } else {
                output.instruction(&Instruction::I32Const(value as i32));
            }
            output.instruction(&store(
                ValType::I32,
                frame_field(plan, ValType::I32, offset),
            ));
        }
        for field in &layout.fields {
            if is_stored_in_wasm_local(layout, field.local) {
                emit_frame_address(plan, runtime, output);
                layout.emit_get(field.local, output, limit)?;
                output.instruction(&store(field.ty, frame_field(plan, field.ty, field.offset)));
            }
        }
    }
    layout.emit_scratch_save(runtime.buf_global, output, limit)?;
    if let Some(selector) = plan.catches.selector {
        layout.emit_catch_scalars(runtime.buf_global, selector, output, limit)?;
    }
    if let Some(io) = &plan.reference_io {
        io.emit_save(
            &plan.continuation.references,
            layout,
            plan.environment,
            runtime,
            output,
            limit,
        )?;
    }
    if emission.save_scalars.is_none()
        || !layout
            .codec_shape(
                plan.catches.selector.is_some(),
                &plan.continuation.references,
            )
            .commits
    {
        emit_frame_address(plan, runtime, output);
        output.instruction(&Instruction::Call(runtime.frame_commit));
    }
    ensure!(
        output.byte_len() <= limit,
        "activation frame save exceeds output budget"
    );
    Ok(())
}

struct CaptureHooks<'a, T> {
    hooks: &'a mut T,
    selector: Option<LocalKey>,
    tails: Option<&'a TailTransferPlan>,
    catches: &'a NativeCatchPlan,
    runtime: NativeRuntimeIndices,
}
macro_rules! index {
    ($name:ident) => {
        fn $name(&mut self, index: u32) -> std::result::Result<u32, Error<Self::Error>> {
            self.hooks.$name(index)
        }
    };
}
impl<T: Reencode> Reencode for CaptureHooks<'_, T> {
    type Error = T::Error;
    index!(function_index);
    index!(table_index);
    index!(memory_index);
    index!(global_index);
    index!(tag_index);
    index!(type_index);
    index!(data_index);
    index!(element_index);
    fn instruction<'b>(
        &mut self,
        instruction: wasmparser::Operator<'b>,
    ) -> std::result::Result<Instruction<'b>, Error<Self::Error>> {
        self.hooks.instruction(instruction)
    }
}
impl<T: ContinuationHooks> ContinuationHooks for CaptureHooks<'_, T> {
    fn source_prefix_blocks(&self, source: &SourceInstruction<'_>) -> usize {
        source
            .opens
            .map_or(0, |region| self.catches.prefix_blocks(region))
            .saturating_add(self.hooks.source_prefix_blocks(source))
    }
    fn emit_continuation_region_end(
        &mut self,
        region: RegionId,
        handler_depths: &[u32],
        layout: &FrameLayout,
        output: &mut Function,
        limit: usize,
    ) -> Result<()> {
        if self.catches.prefix_blocks(region) != 0 {
            self.catches.emit_suffix(
                region,
                handler_depths,
                layout,
                self.runtime,
                output,
                limit,
            )?;
        }
        self.hooks
            .emit_continuation_region_end(region, handler_depths, layout, output, limit)
    }
    fn emit_continuation_call(
        &mut self,
        ordinal: u32,
        call: &CallContinuation,
        source: &SourceInstruction<'_>,
        layout: &FrameLayout,
        output: &mut Function,
        limit: usize,
    ) -> Result<()>
    where
        Self::Error: std::error::Error + Send + Sync + 'static,
    {
        if let Some(selector) = self.selector {
            output.instruction(&Instruction::I32Const(ordinal as i32));
            layout.emit_set(selector, output, limit)?;
        }
        self.hooks
            .emit_continuation_call(ordinal, call, source, layout, output, limit)
    }
    fn emit_continuation_source(
        &mut self,
        source: &SourceInstruction<'_>,
        instruction: Instruction<'_>,
        layout: &FrameLayout,
        output: &mut Function,
        limit: usize,
    ) -> Result<()>
    where
        Self::Error: std::error::Error + Send + Sync + 'static,
    {
        if let (Some(region), Instruction::TryTable(kind, _)) = (source.opens, &instruction) {
            if self.catches.prefix_blocks(region) != 0 {
                ensure!(
                    self.hooks.source_prefix_blocks(source) == 0,
                    "catch wrappers cannot overlap another source wrapper policy"
                );
                let instruction = self.catches.emit_prefix(
                    region,
                    *kind,
                    self.runtime.unwind_tag,
                    output,
                    limit,
                )?;
                self.hooks
                    .emit_continuation_source(source, instruction, layout, output, limit)?;
                return self
                    .catches
                    .emit_entry_reset(region, layout, self.runtime, output, limit);
            }
        }
        let instruction = if is_tail_transfer(&source.operation) {
            let tails = self
                .tails
                .context("native activation tail-transfer plan is not installed")?;
            let instruction = tails.rewrite(source.point, instruction)?;
            // A tail transfer eliminates this activation and its catches. Its
            // arguments are already on the stack; release scratch without
            // storing them in extra locals or converting the tail to a call.
            layout.emit_scratch_release(output, limit)?;
            instruction
        } else {
            instruction
        };
        self.hooks
            .emit_continuation_source(source, instruction, layout, output, limit)
    }
}
