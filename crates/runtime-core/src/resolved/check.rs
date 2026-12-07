//! Checking stored resources against their images, in bounded steps.
//!
//! # Why this is separate from resolution
//!
//! Resolution ([`super`]) moves a resource's bytes into storage; checking
//! hashes what storage holds. They are different concerns, and neither
//! depends on how the other is going. A resource delivered in one giant
//! piece is hashed [`STEP_BYTES`] at a time, exactly like one delivered in
//! many small pieces, and hashing proceeds on stored bytes while more are
//! still arriving, so a resource is usually checked soon after its last
//! byte. The two share only the description of what storage holds,
//! [`Stored`].
//!
//! Each step is one bounded piece of the kernel's background work. The
//! host runs steps on its task queue between other work, and a step never
//! hashes more than [`STEP_BYTES`], so no single step can hold the kernel
//! (hashing a whole file in one call used to hold the kernel Worker, and
//! with it every process and the audio relay, for 150-412 ms).

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::ops::Bound;
use sha2::{Digest, Sha256};
use spin::Mutex;
use wasm_posix_shared::Errno;

/// The most bytes one [`step`] hashes: a fraction of a millisecond.
pub const STEP_BYTES: usize = 64 * 1024;

/// What storage holds for one resource.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stored {
    /// Where the resource's bytes start in the store.
    pub offset: u64,
    /// How many bytes from `offset` are stored.
    pub length: u64,
    /// Whether `length` is final: no more bytes will arrive.
    pub complete: bool,
    /// Changes whenever stored bytes are rewritten or discarded. Hashing
    /// done for another generation is void.
    pub generation: u64,
}

/// What checking a complete resource found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Arrival {
    pub length: u64,
    pub digest: [u8; 32],
}

/// What one [`step`] did.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StepResult {
    /// More checking is pending.
    pub more: bool,
    /// A resource's check finished, so readers waiting on it should retry.
    pub settled: bool,
}

struct Check {
    stored: Stored,
    hashed: u64,
    hasher: Sha256,
    outcome: Option<Result<Arrival, Errno>>,
}

impl Check {
    fn new(stored: Stored) -> Self {
        Check { stored, hashed: 0, hasher: Sha256::new(), outcome: None }
    }

    /// Whether a step has anything to do for this resource now.
    fn has_work(&self) -> bool {
        self.outcome.is_none() && (self.hashed < self.stored.length || self.stored.complete)
    }
}

struct Checker {
    checks: BTreeMap<Vec<u8>, Check>,
    /// Resources a step has work for.
    pending: BTreeSet<Vec<u8>>,
    /// The resource the last step worked on. Steps take turns between
    /// pending resources, so a small file is checked soon after it arrives
    /// even while a large one is still being hashed.
    last: Option<Vec<u8>>,
    /// Reused between steps, so a step allocates nothing.
    buffer: Vec<u8>,
}

static CHECKER: Mutex<Checker> = Mutex::new(Checker {
    checks: BTreeMap::new(),
    pending: BTreeSet::new(),
    last: None,
    buffer: Vec::new(),
});

/// Storage for `uri` now holds `stored`. Returns `true` when this made
/// checking work pending where none was, so the caller should ask the host
/// to run steps; while work is pending the host keeps running them.
pub fn observe(uri: &[u8], stored: Stored) -> Result<bool, Errno> {
    let mut checker = CHECKER.lock();
    let was_idle = checker.pending.is_empty();
    let has_work = match checker.checks.get_mut(uri) {
        Some(check) => {
            if check.stored.generation != stored.generation
                || stored.length < check.hashed
                || (check.stored.complete && stored != check.stored)
            {
                *check = Check::new(stored);
            } else {
                check.stored = stored;
            }
            check.has_work()
        }
        None => {
            let check = Check::new(stored);
            let has_work = check.has_work();
            checker.checks.insert(owned(uri)?, check);
            has_work
        }
    };
    if has_work {
        if !checker.pending.contains(uri) {
            checker.pending.insert(owned(uri)?);
        }
    } else {
        checker.pending.remove(uri);
    }
    Ok(was_idle && !checker.pending.is_empty())
}

/// Stop checking `uri`; its stored bytes are gone.
pub fn forget(uri: &[u8]) {
    let mut checker = CHECKER.lock();
    checker.checks.remove(uri);
    checker.pending.remove(uri);
}

/// The finished check of generation `generation` of `uri`, if there is one.
pub fn outcome(uri: &[u8], generation: u64) -> Option<Result<Arrival, Errno>> {
    let checker = CHECKER.lock();
    let check = checker.checks.get(uri)?;
    if check.stored.generation != generation {
        return None;
    }
    check.outcome
}

/// One bounded step of checking: hash at most [`STEP_BYTES`] of one
/// resource's stored bytes, reading them back with `read`, and finish its
/// check once every byte of a complete resource is hashed.
pub fn step(read: &mut dyn FnMut(u64, &mut [u8]) -> Result<(), Errno>) -> StepResult {
    let mut guard = CHECKER.lock();
    let checker = &mut *guard;
    let after = match &checker.last {
        Some(last) => checker.pending.range::<[u8], _>((Bound::Excluded(last.as_slice()), Bound::Unbounded)).next(),
        None => None,
    };
    let Some(uri) = after.or_else(|| checker.pending.first()).cloned() else {
        return StepResult::default();
    };
    let mut settled = false;
    let check = checker.checks.get_mut(&uri).expect("a pending check exists");
    let count = (check.stored.length - check.hashed).min(STEP_BYTES as u64) as usize;
    if count > 0 {
        let hashed = if checker.buffer.len() < count
            && checker.buffer.try_reserve_exact(count - checker.buffer.len()).is_err()
        {
            Err(Errno::ENOMEM)
        } else {
            if checker.buffer.len() < count {
                checker.buffer.resize(count, 0);
            }
            read(check.stored.offset + check.hashed, &mut checker.buffer[..count])
        };
        match hashed {
            Ok(()) => {
                check.hasher.update(&checker.buffer[..count]);
                check.hashed += count as u64;
            }
            Err(error) => {
                check.outcome = Some(Err(error));
                settled = true;
            }
        }
    }
    if check.outcome.is_none() && check.stored.complete && check.hashed == check.stored.length {
        let hasher = core::mem::replace(&mut check.hasher, Sha256::new());
        check.outcome = Some(Ok(Arrival { length: check.hashed, digest: hasher.finalize().into() }));
        settled = true;
    }
    if !check.has_work() {
        checker.pending.remove(&uri);
    }
    checker.last = Some(uri);
    StepResult { more: !checker.pending.is_empty(), settled }
}

/// Forget every check. Only tests need this.
#[cfg(test)]
pub(crate) fn reset() {
    let mut checker = CHECKER.lock();
    checker.checks.clear();
    checker.pending.clear();
    checker.last = None;
}

/// Record a finished check without hashing, for tests whose fixture hosts
/// serve bytes themselves.
#[cfg(test)]
pub(crate) fn record_for_test(uri: &[u8], stored: Stored, arrival: Arrival) {
    let mut checker = CHECKER.lock();
    let mut check = Check::new(stored);
    check.hashed = stored.length;
    check.outcome = Some(Ok(arrival));
    checker.pending.remove(uri);
    checker.checks.insert(uri.to_vec(), check);
}

fn owned(uri: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut owned = Vec::new();
    owned.try_reserve_exact(uri.len()).map_err(|_| Errno::ENOMEM)?;
    owned.extend_from_slice(uri);
    Ok(owned)
}
