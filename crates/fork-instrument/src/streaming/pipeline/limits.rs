use super::*;

/// Independent catalog/body limits remain explicit. Their bounded sum, plus
/// the scanner's compact source summaries, bounds resident planning storage.
#[derive(Clone, Copy, Debug)]
pub struct PipelineLimits {
    pub metadata_bytes: usize,
    pub state_rewrite_work: crate::limits::Work,
    pub exceptions: ExceptionCodecLimits,
    pub bootstrap: BootstrapLimits,
    pub roots: RootStateLimits,
    pub tables: TableStateLimits,
    pub activations: ActivationModuleLimits,
    pub emission: EmitLimits,
}
impl Default for PipelineLimits {
    fn default() -> Self {
        Self {
            metadata_bytes: crate::limits::MODULE_METADATA_BYTES,
            state_rewrite_work: crate::limits::TOTAL_WORK,
            exceptions: Default::default(),
            bootstrap: Default::default(),
            roots: Default::default(),
            tables: Default::default(),
            activations: Default::default(),
            emission: Default::default(),
        }
    }
}
