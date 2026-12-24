//! Instrumentation policy and artifact admission over exact source bytes.
use crate::{
    PlanSource,
    facts::{FactsReport, storage::StorageLimits},
    streaming::*,
};
use std::collections::BTreeSet;

mod admission;
pub use admission::reject_instrumented_input;
mod analysis;
mod instrument;
mod metadata;
pub(crate) mod reports;
pub use analysis::{analyze, participates};
pub use instrument::{
    Artifact, Limits, instrument, instrument_side_module_with_storage, instrument_with_debug,
    instrument_with_optional_debug, validate,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct AnalysisLimits {
    pub storage: StorageLimits,
    pub program: sink::ProgramLimits,
    pub sinks: sink::SinkLimits,
}

#[derive(Debug)]
pub struct Decision {
    pub participates: bool,
    pub side_module: bool,
    pub dynamic_linker: bool,
    pub entry_imports: Vec<u32>,
    pub source: PlanSource,
    pub facts: Option<FactsReport>,
    pub facts_error: Option<String>,
    pub dlopen_contract: Option<String>,
}

/// Original identities stay stable across facts, sinks and function emission.
/// The private facts database is released before this result is returned.
pub struct Analysis<'a> {
    pub scan: Scan<'a>,
    pub reaching: ReachingPlan,
    pub boundaries: BTreeSet<u32>,
    pub decision: Decision,
    /// The SDK continuation provider of a pre-lowered module, instrumented
    /// together with the fork closure.
    pub combined: Option<crate::streaming::combined::CombinedSource>,
    /// No function is on a fork path: every activation is there for
    /// guest-local continuations.
    pub continuations_only: bool,
    /// The program takes no part in a fork or a side module load either, so
    /// its output has no fork surface.
    pub continuations_alone: bool,
    /// Emit capture code only, with a resume map (`--resume=on-demand`).
    pub on_demand: bool,
}

impl<'a> Analysis<'a> {
    /// Complete the frozen native assembly after releasing analysis storage.
    /// Nonparticipating modules take the separate unchanged-copy path.
    pub fn freeze(self, limits: PipelineLimits) -> anyhow::Result<(NativePipeline<'a>, Decision)> {
        anyhow::ensure!(
            self.decision.participates,
            "module does not participate in a fork transaction"
        );
        let pipeline = NativePipeline::plan(
            self.scan,
            self.reaching,
            PipelineOptions {
                shared_codecs: true,
                boundaries: self.boundaries,
                side_module: self.decision.side_module,
                combined: self.combined,
                continuations_only: self.continuations_only,
                continuations_alone: self.continuations_alone,
                on_demand: self.on_demand,
                ..Default::default()
            },
            limits,
        )?;
        Ok((pipeline, self.decision))
    }
}
