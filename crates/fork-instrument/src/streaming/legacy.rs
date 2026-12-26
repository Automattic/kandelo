//! Function-local ownership planning for older WebAssembly exception syntax.
//!
//! Here “legacy” means Wasm `try`/`catch`/`rethrow`/`delegate`, rather than the
//! modern `try_table` encoding. This is part of the native transform, not a
//! retained instrumentation backend. Valid compiler output can use either
//! encoding; both must preserve exception ownership across fork replay.
//!
//! Handler IDs represent the nullable exception locals that lowering must
//! introduce. Cleanup ranges follow shared parent links instead of retaining
//! a copy of every enclosing handler for each branch or rethrow. This plan
//! neither changes original program points nor enables legacy replay by itself.

use super::{FunctionIr, ProgramPoint, RegionId, RegionKind, TransferKind};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, ops::Range};
use wasmparser::Operator;

mod discover;
mod native;
pub use native::*;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug)]
pub struct LegacyHandlerLimits {
    pub metadata_bytes: usize,
    pub work: crate::limits::Work,
}
impl Default for LegacyHandlerLimits {
    fn default() -> Self {
        Self {
            metadata_bytes: 64 * 1024 * 1024,
            work: crate::limits::LOCAL_WORK,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LegacyHandlerId(pub usize);

#[derive(Debug)]
pub struct LegacyHandler {
    pub region: RegionId,
    pub ordinal: usize,
    /// Original instruction indices, excluding catch and end markers.
    pub source: Range<usize>,
    pub parent: Option<LegacyHandlerId>,
}

/// Clear `first` and its parents, stopping before `keep`. The stop is always
/// an ancestor, checked within the discovery work budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LegacyCleanup {
    pub first: LegacyHandlerId,
    pub keep: Option<LegacyHandlerId>,
}

#[derive(Debug)]
pub struct LegacyRethrow {
    pub instruction: usize,
    pub point: ProgramPoint,
    pub exception: LegacyHandlerId,
    /// Ownership potentially exited by this rethrow. Actual release must
    /// wait for handler exit: an inner catch can intercept the exception.
    pub cleanup: LegacyCleanup,
}

/// A normalization input, not an emitted continuation. One exit entry can be
/// shared by every branch to the same source label from the same handler.
/// Its target's original signature supplies the typed cleanup shim signature.
#[derive(Debug, Default)]
pub struct LegacyHandlerPlan {
    handlers: Vec<LegacyHandler>,
    exits: BTreeMap<(LegacyHandlerId, RegionId), LegacyCleanup>,
    rethrows: Vec<LegacyRethrow>,
}
impl LegacyHandlerPlan {
    pub fn discover(body: &FunctionIr<'_>, limits: LegacyHandlerLimits) -> Result<Self> {
        discover::discover(body, limits)
    }
    pub fn handlers(&self) -> &[LegacyHandler] {
        &self.handlers
    }
    pub fn rethrows(&self) -> &[LegacyRethrow] {
        &self.rethrows
    }
    pub fn exits(&self) -> impl Iterator<Item = ((LegacyHandlerId, RegionId), LegacyCleanup)> + '_ {
        self.exits.iter().map(|(&key, &cleanup)| (key, cleanup))
    }
    pub(crate) fn exit_cleanup(
        &self,
        owner: LegacyHandlerId,
        target: RegionId,
    ) -> Option<LegacyCleanup> {
        self.exits.get(&(owner, target)).copied()
    }
    pub fn cleanup_handlers(
        &self,
        cleanup: LegacyCleanup,
    ) -> impl Iterator<Item = LegacyHandlerId> + '_ {
        std::iter::successors(Some(cleanup.first), |id| self.handlers[id.0].parent)
            .take_while(move |id| Some(*id) != cleanup.keep)
    }
}

struct Budget {
    metadata: usize,
    work: crate::limits::Work,
}
impl Budget {
    fn metadata(&mut self, count: usize) -> Result<()> {
        // Includes collection growth and tree-node overhead, before insertion.
        self.metadata = self
            .metadata
            .checked_sub(count.checked_mul(128).context("legacy metadata overflow")?)
            .context("legacy handler plan exceeds metadata budget")?;
        Ok(())
    }
    fn work(&mut self, count: usize) -> Result<()> {
        self.work = self
            .work
            .checked_sub(crate::limits::units(count))
            .context("legacy handler plan exceeds work budget")?;
        Ok(())
    }
}
