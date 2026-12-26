//! Generous computational sanity ceilings, independent of memory allowances.

/// A count of analysis work units.
///
/// WHY: 64 bits on every host. Work ceilings are sanity bounds on computation,
/// not memory, so they must not shrink with the pointer width. As `usize`,
/// `TOTAL_WORK` saturated to `u32::MAX` in a wasm32 build (the instrumenter
/// inside `kandelo-cc` in the guest), about 3,700 times less than a 64-bit
/// build allows, and a module that instruments on the build machine failed
/// in the guest with "exceeds work budget".
pub(crate) type Work = u64;

// Work includes state copies, graph revisits and generated-code traversal,
// rather than only input operators. These counters allocate no memory. Normal
// memory savings come from compact summaries, disk facts and local IR lifetimes.
pub(crate) const TOTAL_WORK: Work = 16_000_000_000_000;

// The interpreter reserves a body's allowance before specializing callees.
// Preserve headroom for nesting and escape retries.
pub(crate) const LOCAL_WORK: Work = TOTAL_WORK / 16;

// WHY: keep the ceilings out of reach of a 32-bit count, so a wasm32 build
// fails to compile rather than instrument with a 3,700 times smaller budget.
const _: () = assert!(LOCAL_WORK > u32::MAX as Work);

// SQLite counts VM instructions and also charges a batch for short queries.
// Those units differ from interpreter work and can be numerous on large inputs.
pub(crate) const SQL_WORK: u64 = 1_000_000_000_000_000;

// Module catalogs count activations and control-reachable functions separately.
// Keep their preflight allowance generous for large modules. Catalogs grow with
// their actual entries; this value is never an allocation request.
pub(crate) const MODULE_METADATA_BYTES: usize = 1024 * 1024 * 1024;

/// `n` items or instructions as work units. Lossless: `usize` is 32 or 64
/// bits on every target this crate builds for.
pub(crate) const fn units(n: usize) -> Work {
    n as Work
}
