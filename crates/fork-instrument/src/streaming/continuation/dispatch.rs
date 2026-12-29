//! Iterative emission of a source body around its continuation landings. Hooks
//! provide the frozen call transport and function-wide capture policy; this
//! emits no declarations.
use super::{CallContinuation, ContinuationLandingKind, ContinuationPlan, SequenceId};
use crate::streaming::{
    FrameLayout, FunctionIr, LocalKey, RegionId, SourceInstruction,
};
use anyhow::{Context, Result, ensure};
use std::{borrow::Cow, ops::Range};
use wasm_encoder::{Catch, Function, HeapType, Instruction, reencode::Reencode};

#[derive(Clone, Copy, Debug)]
pub struct DispatchEnvironment {
    /// Blocks installed by the function-wide capture wrapper, inside the
    /// original implicit function label, which source branches must cross.
    pub enclosing_blocks: usize,
    /// Optional wrapper block, numbered outside-to-inside, which receives
    /// source returns and branches to the original function label. A typed
    /// common exit lets scratch cleanup run after every such normal exit.
    pub function_exit_block: Option<usize>,
}
#[derive(Clone, Copy, Debug)]
pub struct DispatchLimits {
    pub output_bytes: usize,
    pub metadata_bytes: usize,
    pub work: crate::limits::Work,
}
impl Default for DispatchLimits {
    fn default() -> Self {
        Self {
            output_bytes: 32 * 1024 * 1024,
            metadata_bytes: 64 * 1024 * 1024,
            work: crate::limits::LOCAL_WORK,
        }
    }
}

/// Ordinary call/source hooks balance temporary control blocks. A source
/// region can additionally declare prefix wrappers, which remain tracked until
/// its matching region-end hook closes them.
pub trait ContinuationHooks: Reencode {
    /// Number of wrapper labels emitted immediately before a source opener.
    /// They are included in source branch/catch remapping and must all close
    /// in `emit_continuation_region_end`, after the original End is emitted.
    fn source_prefix_blocks(&self, _source: &SourceInstruction<'_>) -> usize {
        0
    }

    /// Handler depths are measured after the source End, while all declared
    /// wrapper labels are still open. Synthetic capture tails can adjust them
    /// as they close their wrappers and then branch to the original handlers.
    fn emit_continuation_region_end(
        &mut self,
        _region: RegionId,
        _handler_depths: &[u32],
        _layout: &FrameLayout,
        _output: &mut Function,
        _limit: usize,
    ) -> Result<()> {
        Ok(())
    }

    /// Arguments and carryovers are already on the operand stack. The complete
    /// transform must install frozen transport/resume routing and record this
    /// ordinal. This default preserves only the source lexical invocation.
    fn emit_continuation_call(
        &mut self,
        ordinal: u32,
        call: &CallContinuation,
        source: &SourceInstruction<'_>,
        _layout: &FrameLayout,
        output: &mut Function,
        _limit: usize,
    ) -> Result<()>
    where
        Self::Error: std::error::Error + Send + Sync + 'static,
    {
        let _ = ordinal;
        if matches!(call.kind, crate::streaming::ReferenceCallKind::Ref { .. }) {
            output.instruction(&Instruction::RefCastNonNull(HeapType::Concrete(
                call.signature,
            )));
        }
        output.instruction(&self.instruction(source.operation.clone())?);
        Ok(())
    }
    /// Source branch depths are already translated. Table/state/exit rewriting
    /// can build on this without losing the exact original program point.
    fn emit_continuation_source(
        &mut self,
        _source: &SourceInstruction<'_>,
        instruction: Instruction<'_>,
        _layout: &FrameLayout,
        output: &mut Function,
        _limit: usize,
    ) -> Result<()>
    where
        Self::Error: std::error::Error + Send + Sync + 'static,
    {
        output.instruction(&instruction);
        Ok(())
    }
}

/// Where an activation can be re-entered, as byte offsets into the
/// function being emitted (its encoded local declarations included). A
/// resume generator copies the restore code at each offset to rebuild the
/// operand stack and then enters the next construct or call; see
/// `docs/plans/2026-12-18-on-demand-fork-resume-design.md`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DispatchRecord {
    /// Indexed by call ordinal: `[restore_start, call_end]`. The call
    /// instruction is the last one in that range.
    pub calls: Vec<Option<[u32; 2]>>,
    /// Region landings, in emission order: `[restore_start, enter_start]`.
    /// `enter_start` is the first construct opener entered after the restore.
    pub regions: Vec<[u32; 2]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Label {
    Source(RegionId),
    SourceWrapper(RegionId),
    External,
}
enum Task {
    Sequence(SequenceId),
    Source(Range<usize>),
    /// The source up to a sequence's landing of that index, which follows it,
    /// or to its end. Each of the two queues the other.
    Chunk(SequenceId, usize),
    Landing(SequenceId, usize),
    Capture(SequenceId, usize),
    RegionEnd(RegionId),
}

struct Emitter<'a, 'b, T> {
    body: &'a FunctionIr<'b>,
    plan: &'a ContinuationPlan,
    hooks: &'a mut T,
    output: &'a mut Function,
    environment: DispatchEnvironment,
    limits: DispatchLimits,
    labels: Vec<Label>,
    tasks: Vec<Task>,
    sequence_by_region: Vec<Vec<SequenceId>>,
    source_wrappers: Vec<usize>,
    work: crate::limits::Work,
    record: &'a mut DispatchRecord,
}

/// Emit the original function's content, excluding its final End, inside an
/// already-declared body. Frame restore/capture and scratch lifetime belong to
/// the function-wide wrapper. Every helper/index must be frozen beforehand.
pub fn emit_continuation_dispatch<T: ContinuationHooks>(
    body: &FunctionIr<'_>,
    plan: &ContinuationPlan,
    hooks: &mut T,
    output: &mut Function,
    environment: DispatchEnvironment,
    limits: DispatchLimits,
    record: &mut DispatchRecord,
) -> Result<()>
where
    T::Error: std::error::Error + Send + Sync + 'static,
{
    ensure!(
        plan.function == body.function,
        "continuation plan names another function"
    );
    ensure!(
        environment.enclosing_blocks < limits.metadata_bytes / 64,
        "dispatch wrapper labels exceed metadata budget"
    );
    ensure!(
        plan.sequences.len() <= limits.metadata_bytes / 128
            && body.regions.len() <= limits.metadata_bytes / 128,
        "dispatch sequences exceed metadata budget"
    );
    let mut sequence_by_region = vec![Vec::new(); body.regions.len()];
    for (index, sequence) in plan.sequences.iter().enumerate() {
        sequence_by_region[sequence.region.0].push(SequenceId(index));
    }
    ensure!(
        environment
            .function_exit_block
            .is_none_or(|b| b < environment.enclosing_blocks),
        "function exit block is outside dispatch wrapper"
    );
    let mut labels = vec![if environment.function_exit_block.is_none() {
        Label::Source(RegionId(0))
    } else {
        Label::External
    }];
    labels.extend((0..environment.enclosing_blocks).map(|b| {
        if environment.function_exit_block == Some(b) {
            Label::Source(RegionId(0))
        } else {
            Label::External
        }
    }));
    *record = DispatchRecord {
        calls: vec![None; plan.calls.len()],
        regions: Vec::new(),
    };
    let mut emitter = Emitter {
        body,
        plan,
        hooks,
        output,
        environment,
        limits,
        labels,
        tasks: vec![Task::Sequence(SequenceId(0))],
        sequence_by_region,
        source_wrappers: vec![0; body.regions.len()],
        work: limits.work,
        record,
    };
    emitter.run()?;
    ensure!(
        emitter.labels.len() == environment.enclosing_blocks + 1,
        "unbalanced dispatch labels"
    );
    ensure!(
        emitter.record.calls.iter().all(Option::is_some),
        "dispatch did not record every call landing"
    );
    Ok(())
}

impl<T: ContinuationHooks> Emitter<'_, '_, T>
where
    T::Error: std::error::Error + Send + Sync + 'static,
{
    fn step(&mut self, count: usize) -> Result<()> {
        self.work = self
            .work
            .checked_sub(crate::limits::units(count))
            .context("dispatch emission exceeds work budget")?;
        Ok(())
    }
    fn check(&self) -> Result<()> {
        ensure!(
            self.output.byte_len() <= self.limits.output_bytes,
            "continuation dispatch exceeds output budget"
        );
        let records = self
            .labels
            .len()
            .checked_add(self.plan.sequences.len())
            .and_then(|n| n.checked_add(self.sequence_by_region.len()))
            .and_then(|n| n.checked_add(self.tasks.len()))
            .context("dispatch metadata overflow")?;
        let metadata = records
            .checked_mul(128)
            .context("dispatch metadata overflow")?;
        ensure!(
            metadata <= self.limits.metadata_bytes,
            "dispatch emission exceeds metadata budget"
        );
        Ok(())
    }
    fn push(&mut self, task: Task) -> Result<()> {
        self.tasks.push(task);
        self.check()
    }
    fn depth(&self, label: Label) -> Result<u32> {
        self.labels
            .iter()
            .rev()
            .position(|&l| l == label)
            .context("source branch target is not in emitted scope")
            .and_then(|d| Ok(u32::try_from(d)?))
    }
    fn run(&mut self) -> Result<()> {
        while let Some(task) = self.tasks.pop() {
            self.step(1)?;
            match task {
                Task::Sequence(id) => {
                    let sequence = &self.plan.sequences[id.0];
                    if sequence.calls.is_none() {
                        self.push(Task::Source(sequence.source.clone()))?;
                        continue;
                    }
                    for &key in sequence.input_parameters.iter().rev() {
                        self.plan
                            .frame
                            .emit_set(key, self.output, self.limits.output_bytes)?;
                    }
                    ensure!(!sequence.landings.is_empty(), "empty fork-bearing sequence");
                    self.push(Task::Chunk(id, 0))?;
                }
                Task::Source(span) => self.source_span(span)?,
                Task::Landing(sequence, index) => self.landing(sequence, index)?,
                Task::Chunk(sequence, index) => self.chunk(sequence, index)?,
                Task::Capture(sequence, index) => self.capture(sequence, index)?,
                Task::RegionEnd(region) => {
                    self.source_instruction(self.body.regions[region.0].end)?
                }
            }
            self.check()?;
        }
        Ok(())
    }
    fn chunk(&mut self, sequence: SequenceId, index: usize) -> Result<()> {
        let plan = &self.plan.sequences[sequence.0];
        if index == 0 {
            for &key in &plan.input_parameters {
                self.plan
                    .frame
                    .emit_get(key, self.output, self.limits.output_bytes)?;
            }
        }
        let span = plan.chunks[index].clone();
        if index < plan.landings.len() {
            self.push(Task::Landing(sequence, index))?;
        }
        // Capture must follow the complete chunk, including nested non-fork
        // regions. Source may queue further work when it enters a child.
        self.push(Task::Capture(sequence, index))?;
        self.push(Task::Source(span))?;
        Ok(())
    }
    fn offset(&self) -> Result<u32> {
        Ok(u32::try_from(self.output.byte_len())?)
    }
    fn landing(&mut self, sequence: SequenceId, index: usize) -> Result<()> {
        self.push(Task::Chunk(sequence, index + 1))?;
        let landing = &self.plan.sequences[sequence.0].landings[index];
        let restore_start = self.offset()?;
        match &landing.kind {
            ContinuationLandingKind::Call(ordinal) => {
                let call = &self.plan.calls[*ordinal as usize];
                for &key in &call.carryovers {
                    self.plan
                        .frame
                        .emit_get(key, self.output, self.limits.output_bytes)?;
                }
                call.arguments.emit_restore(
                    self.body,
                    &self.plan.frame,
                    self.hooks,
                    self.output,
                    self.limits.output_bytes,
                )?;
                self.hooks.emit_continuation_call(
                    *ordinal,
                    call,
                    &self.body.instructions[call.instruction],
                    &self.plan.frame,
                    self.output,
                    self.limits.output_bytes,
                )?;
                let call_end = self.offset()?;
                let slot = self
                    .record
                    .calls
                    .get_mut(*ordinal as usize)
                    .context("call ordinal is outside the plan")?;
                ensure!(slot.is_none(), "call landing emitted twice");
                *slot = Some([restore_start, call_end]);
            }
            ContinuationLandingKind::Region { region, inputs } => {
                inputs.emit_restore(
                    self.body,
                    &self.plan.frame,
                    self.hooks,
                    self.output,
                    self.limits.output_bytes,
                )?;
                let enter_start = self.offset()?;
                self.record.regions.push([restore_start, enter_start]);
                self.emit_region(*region)?;
            }
        }
        Ok(())
    }
    fn capture(&mut self, sequence: SequenceId, index: usize) -> Result<()> {
        let Some(landing) = self.plan.sequences[sequence.0].landings.get(index) else {
            return Ok(());
        };
        match &landing.kind {
            ContinuationLandingKind::Call(ordinal) => {
                let call = &self.plan.calls[*ordinal as usize];
                call.arguments.emit_capture(
                    &self.plan.frame,
                    self.output,
                    self.limits.output_bytes,
                )?;
                for &key in call.carryovers.iter().rev() {
                    self.plan
                        .frame
                        .emit_set(key, self.output, self.limits.output_bytes)?;
                }
            }
            ContinuationLandingKind::Region { inputs, .. } => {
                inputs.emit_capture(&self.plan.frame, self.output, self.limits.output_bytes)?
            }
        }
        Ok(())
    }
    fn emit_region(&mut self, region: RegionId) -> Result<()> {
        self.source_instruction(self.body.regions[region.0].opener.unwrap())?;
        self.push(Task::RegionEnd(region))?;
        let arms = self.sequence_by_region[region.0].clone();
        for (index, &arm) in arms.iter().enumerate().rev() {
            self.push(Task::Sequence(arm))?;
            if index != 0 {
                self.push(Task::Source(
                    self.plan.sequences[arm.0].source.start - 1
                        ..self.plan.sequences[arm.0].source.start,
                ))?;
            }
        }
        Ok(())
    }
    fn source_span(&mut self, span: Range<usize>) -> Result<()> {
        let mut index = span.start;
        while index < span.end {
            self.step(1)?;
            let source = &self.body.instructions[index];
            if let Some(region) = source.opens {
                let end = self.body.regions[region.0].end + 1;
                if !source.retained {
                    index = end;
                    continue;
                }
                self.push(Task::Source(end..span.end))?;
                self.emit_region(region)?;
                return Ok(());
            }
            self.source_instruction(index)?;
            index += 1;
        }
        Ok(())
    }
    fn source_instruction(&mut self, index: usize) -> Result<()> {
        use wasmparser::Operator;
        let source = &self.body.instructions[index];
        let closing = matches!(source.operation, Operator::End);
        if !source.retained && !closing && !matches!(source.operation, Operator::Else) {
            return Ok(());
        }
        if closing {
            ensure!(
                self.labels.pop() == Some(Label::Source(source.region)),
                "unbalanced original source label"
            );
        }
        match source.operation {
            Operator::LocalGet { local_index } => {
                return self.plan.frame.emit_get(
                    LocalKey(local_index),
                    self.output,
                    self.limits.output_bytes,
                );
            }
            Operator::LocalSet { local_index } => {
                return self.plan.frame.emit_set(
                    LocalKey(local_index),
                    self.output,
                    self.limits.output_bytes,
                );
            }
            Operator::LocalTee { local_index } => {
                return self.plan.frame.emit_tee(
                    LocalKey(local_index),
                    self.output,
                    self.limits.output_bytes,
                );
            }
            _ => {}
        }
        if let Some(transfer) = self
            .body
            .transfers
            .binary_search_by_key(&index, |t| t.instruction)
            .ok()
            .map(|i| &self.body.transfers[i])
        {
            ensure!(
                transfer.targets.len() <= self.limits.metadata_bytes / 64,
                "source branch table exceeds metadata budget"
            );
        }
        if let Some(region) = source.opens {
            let count = self.hooks.source_prefix_blocks(source);
            ensure!(
                count <= self.limits.metadata_bytes / 128,
                "source wrappers exceed metadata budget"
            );
            self.step(count)?;
            self.source_wrappers[region.0] = count;
            self.labels
                .extend(std::iter::repeat_n(Label::SourceWrapper(region), count));
            self.check()?;
        }
        let mut encoded = self.hooks.instruction(source.operation.clone())?;
        if matches!(encoded, Instruction::Return) && self.environment.function_exit_block.is_some()
        {
            encoded = Instruction::Br(self.depth(Label::Source(RegionId(0)))?);
        }
        if let Some(transfer) = self
            .body
            .transfers
            .binary_search_by_key(&index, |t| t.instruction)
            .ok()
            .map(|i| &self.body.transfers[i])
        {
            match &mut encoded {
                Instruction::Br(depth)
                | Instruction::BrIf(depth)
                | Instruction::BrOnNull(depth)
                | Instruction::BrOnNonNull(depth)
                | Instruction::BrOnCast {
                    relative_depth: depth,
                    ..
                }
                | Instruction::BrOnCastFail {
                    relative_depth: depth,
                    ..
                } => {
                    *depth = self.depth(Label::Source(transfer.targets[0]))?;
                }
                Instruction::BrTable(table, default) => {
                    self.step(transfer.targets.len())?;
                    let mapped = transfer
                        .targets
                        .iter()
                        .map(|&r| self.depth(Label::Source(r)))
                        .collect::<Result<Vec<_>>>()?;
                    *default = *mapped.last().unwrap();
                    *table = Cow::Owned(mapped[..mapped.len() - 1].to_vec());
                }
                _ => {}
            }
        }
        if let Instruction::TryTable(_, catches) = &mut encoded {
            let region = source.opens.unwrap();
            for (catch, handler) in catches
                .to_mut()
                .iter_mut()
                .zip(&self.body.regions[region.0].handlers)
            {
                let depth = self.depth(Label::Source(handler.target.unwrap()))?;
                match catch {
                    Catch::One { label, .. }
                    | Catch::OneRef { label, .. }
                    | Catch::All { label }
                    | Catch::AllRef { label } => *label = depth,
                }
            }
        }
        self.hooks.emit_continuation_source(
            source,
            encoded,
            &self.plan.frame,
            self.output,
            self.limits.output_bytes,
        )?;
        if let Some(region) = source.opens {
            self.labels.push(Label::Source(region));
        }
        if closing {
            let count = self.source_wrappers[source.region.0];
            if count != 0 {
                let handlers = &self.body.regions[source.region.0].handlers;
                ensure!(
                    handlers.len() <= self.limits.metadata_bytes / 128,
                    "handler depths exceed metadata budget"
                );
                self.step(handlers.len())?;
                let depths = handlers
                    .iter()
                    .map(|handler| {
                        let target = handler
                            .target
                            .context("wrapped handler has no source target")?;
                        self.depth(Label::Source(target))
                    })
                    .collect::<Result<Vec<_>>>()?;
                self.hooks.emit_continuation_region_end(
                    source.region,
                    &depths,
                    &self.plan.frame,
                    self.output,
                    self.limits.output_bytes,
                )?;
                for _ in 0..count {
                    ensure!(
                        self.labels.pop() == Some(Label::SourceWrapper(source.region)),
                        "unbalanced source wrapper label"
                    );
                }
            }
        }
        self.check()
    }
}
