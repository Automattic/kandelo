//! Module-wide activation declarations with one ephemeral local plan per pass.
//! Frozen catalogs retain helper recipes and compact entries, never body IR.
use crate::streaming::*;
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use wasm_encoder::{Function, Instruction, reencode::Reencode};
mod hooks;
mod planning;
#[cfg(test)]
mod tests;
pub use hooks::NativeSourceHooks;

#[derive(Clone, Copy, Debug)]
pub struct ActivationModuleLimits {
    pub metadata_bytes: usize,
    pub work: crate::limits::Work,
    pub ir: IrLimits,
    pub continuation: ContinuationLimits,
    pub tails: TailLimits,
}
impl Default for ActivationModuleLimits {
    fn default() -> Self {
        Self {
            metadata_bytes: crate::limits::MODULE_METADATA_BYTES,
            work: crate::limits::TOTAL_WORK,
            ir: IrLimits::default(),
            continuation: ContinuationLimits::default(),
            tails: TailLimits::default(),
        }
    }
}
#[derive(Default)]
pub struct ActivationModuleOptions {
    pub shared_codecs: bool,
    /// Original table index -> final reconciliation helper.
    pub table_guards: BTreeMap<u32, u32>,
    /// The fork sinks, by original function index.
    pub boundaries: BTreeSet<u32>,
}
#[derive(Clone, Copy, Debug)]
pub struct NativeActivationEntry {
    pub ordinal: u32,
}
pub struct NativeActivations<'a> {
    source: &'a [u8],
    runtime: NativeRuntimeIndices,
    types: SourceTypes,
    kinds: FrozenReferenceKinds,
    reaching: ReachingPlan,
    environment: FrameEnvironment,
    entries: BTreeMap<u32, NativeActivationEntry>,
    support: FrozenActivationSupport,
    codecs: FrozenFrameCodecs,
    declarations: FrozenDeclarations,
    options: ActivationModuleOptions,
    limits: ActivationModuleLimits,
}
impl<'a> NativeActivations<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn plan(
        scan: &Scan<'a>,
        runtime: &mut NativeRuntime,
        reaching: ReachingPlan,
        first_type: u32,
        first_function: u32,
        options: ActivationModuleOptions,
        limits: ActivationModuleLimits,
    ) -> Result<Self> {
        planning::plan(
            scan,
            runtime,
            reaching,
            first_type,
            first_function,
            options,
            limits,
        )
    }
    pub fn declarations(&self) -> &FrozenDeclarations {
        &self.declarations
    }
    /// The transport of the dispatcher's call to `enter`, the final index of
    /// the SDK provider's `enter_v3`.
    pub(crate) fn enter_transport(&self, enter: u32) -> Result<u32> {
        self.support.lookup_transport(
            ActivationCallTarget::Direct(enter),
            &[wasm_encoder::ValType::I32; 4],
            &[wasm_encoder::ValType::I32],
        )
    }
    pub fn entry(&self, source_function: u32) -> Option<NativeActivationEntry> {
        self.entries.get(&source_function).copied()
    }
    pub fn entries(&self) -> impl Iterator<Item = (u32, NativeActivationEntry)> + '_ {
        self.entries
            .iter()
            .map(|(&function, &entry)| (function, entry))
    }
    /// Whether a call of `function` needs no transport helper.
    fn throws_unwind_itself(&self, function: u32) -> bool {
        // The enter transport is where a local capture stops, so that call
        // always goes through it.
        if self
            .runtime
            .combined
            .is_some_and(|combined| combined.enter_source == function)
        {
            return false;
        }
        // WHY: an activation saves its frame and throws the private unwind
        // itself, so a helper that tests for one would only cost a call and
        // native stack. A fork-reaching tail can erase the callee's frame, so
        // that callee may return into an unwind and needs the test.
        self.entries.contains_key(&function)
            && self
                .reaching
                .tail_sites
                .range(
                    ProgramPoint {
                        function,
                        offset: 0,
                    }..=ProgramPoint {
                        function,
                        offset: usize::MAX,
                    },
                )
                .next()
                .is_none()
    }
    pub fn emit_helper(&self, ordinal: u32, limit: usize) -> Result<Function> {
        if ordinal < self.support.declarations().function_count() {
            self.support.emit_helper(ordinal, limit)
        } else {
            self.codecs.emit_helper(
                ordinal - self.support.declarations().function_count(),
                limit,
            )
        }
    }
    /// Rebuild, emit and release one local plan. Source hooks also run for
    /// transparent tail functions and functions outside the capture closure.
    pub fn emit_function<T: NativeSourceHooks>(
        &self,
        scan: &Scan<'a>,
        body: &FunctionIr<'_>,
        hooks: &mut T,
        limit: usize,
    ) -> Result<Function>
    where
        T::Error: std::error::Error + Send + Sync + 'static,
    {
        ensure!(
            std::ptr::eq(self.source, scan.input()),
            "activation catalog requires its original source bytes"
        );
        let summary = scan
            .functions
            .get(body.function as usize)
            .and_then(|function| function.body.as_ref())
            .context("activation emission requires a source body")?;
        ensure!(
            summary.range == body.source.range()
                && std::ptr::eq(&scan.input()[summary.range.clone()], body.source.as_bytes()),
            "activation emission requires the original body"
        );
        let tails = TailTransferPlan::from_frozen(
            scan,
            body,
            &self.types,
            hooks,
            &self.reaching.tail_sites,
            &self.support,
            self.limits.tails,
        )?;
        let Some(entry) = self.entries.get(&body.function) else {
            hooks.begin_plain_function(body);
            let mut output = hooks.new_function_with_parsed_locals(&body.source)?;
            for source in &body.instructions {
                let mapped = hooks.instruction(source.operation.clone())?;
                let instruction = tails.rewrite(source.point, mapped)?;
                hooks.emit_native_source(source, instruction, &mut output, limit)?;
                ensure!(
                    output.byte_len() <= limit,
                    "activation source exceeds output budget"
                );
            }
            return Ok(output);
        };
        let mut plan = NativeActivationPlan::plan(
            scan,
            body,
            &self.types,
            hooks,
            self.environment,
            &self.reaching.control_reachable,
            self.limits.continuation,
        )?;
        plan.bind_tail_transfers(tails)?;
        plan.bind_reference_io(&self.kinds, self.limits.metadata_bytes)?;
        plan.catches.bind_frozen_types(&self.support)?;
        let save_scalars = if self.options.shared_codecs {
            plan.continuation
                .frame
                .codec_shape(
                    plan.catches.selector.is_some(),
                    &plan.continuation.references,
                )
                .map(|shape| self.codecs.lookup(&shape))
                .transpose()?
        } else {
            None
        };
        let sink = self.options.boundaries.contains(&body.function);
        let emission = ActivationEmission {
            runtime: self.runtime,
            frame_select: self.support.frame_select(),
            function_ordinal: entry.ordinal,
            result_block: self.support.lookup_block_type(&[], &plan.results)?,
            exit: if sink {
                CaptureExit::Sink {
                    signature: self.support.lookup_nullary_type(&plan.results)?,
                }
            } else {
                match self.support.lookup_capture_end(&plan.results)? {
                    Some(helper) => CaptureExit::Helper(helper),
                    None => CaptureExit::Unwind,
                }
            },
            save_scalars,
        };
        let mut record = DispatchRecord::default();
        let output = emit_native_activation(
            body,
            &plan,
            emission,
            &mut hooks::Calls {
                catalog: self,
                scan,
                hooks,
            },
            DispatchLimits {
                output_bytes: limit,
                metadata_bytes: self.limits.continuation.metadata_bytes,
                work: self.limits.continuation.work,
            },
            &mut record,
        )?;
        hooks.record_activation_resume(
            body.function,
            plan.resume_record(entry.ordinal, emission.runtime, record)?,
        )?;
        Ok(output)
    }
}
