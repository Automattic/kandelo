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
//! byte. Checking sees only what storage holds, [`Stored`]; its owner
//! keeps each resource's [`Check`] with the resource and resets it whenever
//! the stored bytes are rewritten.
//!
//! Each step is one bounded piece of the kernel's background work. The
//! host runs steps on its task queue between other work, and a step never
//! hashes more than [`STEP_BYTES`], so no single step can hold the kernel
//! (hashing a whole file in one call used to hold the kernel Worker, and
//! with it every process and the audio relay, for 150-412 ms).
//!
//! # Which resource a step works on
//!
//! Every other step goes to the oldest resource with work: the one first
//! requested earliest. The steps between go through the resources with work
//! in order of age, continuing from the last one they served and wrapping
//! around. So a stream of new small files cannot hold up an older large
//! one, which finishes in at most about twice the steps it would take
//! alone, and a new small file waits at most about two steps per resource
//! ahead of it. Once the oldest finishes, the next oldest takes its place,
//! so every resource gets its turn. A resource keeps its age for as long as
//! the kernel knows it, through restarted and refused transfers.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Bound;
use sha2::{Digest, Sha256};
use wasm_posix_shared::Errno;

/// The most bytes one step hashes: a fraction of a millisecond.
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
}

/// What checking a complete resource found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Arrival {
    pub length: u64,
    pub digest: [u8; 32],
}

/// What one step did.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StepResult {
    /// More checking may be pending.
    pub more: bool,
    /// A resource's check finished, so readers waiting on it should retry.
    pub settled: bool,
}

/// One resource's check, kept with the resource.
pub struct Check {
    /// When the resource was first requested, as a sequence number: lower
    /// is older. See the module documentation.
    age: u64,
    hashed: u64,
    hasher: Sha256,
    outcome: Option<Result<Arrival, Errno>>,
}

impl Check {
    fn aged(age: u64) -> Self {
        Check { age, hashed: 0, hasher: Sha256::new(), outcome: None }
    }

    /// Start over: the stored bytes are being rewritten. The resource keeps
    /// its age.
    pub fn reset(&mut self) {
        *self = Check::aged(self.age);
    }

    /// The finished check, once every byte of a complete resource is hashed.
    pub fn outcome(&self) -> Option<Result<Arrival, Errno>> {
        self.outcome
    }

    /// Record a finished check without hashing, for tests whose fixture
    /// hosts serve bytes themselves.
    #[cfg(test)]
    pub(crate) fn record_for_test(&mut self, arrival: Arrival) {
        self.hashed = arrival.length;
        self.outcome = Some(Ok(arrival));
    }

    /// Whether a step has anything to do for this resource now.
    fn has_work(&self, stored: Stored) -> bool {
        self.outcome.is_none() && (self.hashed < stored.length || stored.complete)
    }

    /// Hash the next stored piece, at most [`STEP_BYTES`], and finish once
    /// every byte of a complete resource is hashed. Returns whether the
    /// check finished.
    fn advance(
        &mut self,
        stored: Stored,
        buffer: &mut Vec<u8>,
        read: &mut dyn FnMut(u64, &mut [u8]) -> Result<(), Errno>,
    ) -> bool {
        let count = stored.length.saturating_sub(self.hashed).min(STEP_BYTES as u64) as usize;
        if count > 0 {
            if buffer.len() < count {
                if buffer.try_reserve_exact(count - buffer.len()).is_err() {
                    self.outcome = Some(Err(Errno::ENOMEM));
                    return true;
                }
                buffer.resize(count, 0);
            }
            if let Err(error) = read(stored.offset + self.hashed, &mut buffer[..count]) {
                self.outcome = Some(Err(error));
                return true;
            }
            self.hasher.update(&buffer[..count]);
            self.hashed += count as u64;
        }
        if stored.complete && self.hashed == stored.length {
            let hasher = core::mem::replace(&mut self.hasher, Sha256::new());
            self.outcome = Some(Ok(Arrival { length: self.hashed, digest: hasher.finalize().into() }));
            return true;
        }
        false
    }
}

/// Decides which resource each step checks.
pub struct Checker {
    /// Resources that may have work, by age: the first is the oldest. An
    /// entry stays until a step finds its resource has no work and removes
    /// it. Only steps remove entries, so while any remain the host is still
    /// running steps, and adding one to an empty queue is what wakes it.
    queue: BTreeMap<u64, Vec<u8>>,
    /// The age the last in-order turn served.
    cursor: Option<u64>,
    /// Whether the next step goes to the oldest resource.
    oldest_turn: bool,
    /// The age the next new resource gets.
    next_age: u64,
    /// Reused between steps, so a step allocates nothing.
    buffer: Vec<u8>,
}

impl Checker {
    pub const fn new() -> Self {
        Checker { queue: BTreeMap::new(), cursor: None, oldest_turn: false, next_age: 0, buffer: Vec::new() }
    }

    /// Whether no resource has work.
    pub fn is_idle(&self) -> bool {
        self.queue.is_empty()
    }

    /// The check for a newly requested resource: younger than every other.
    pub fn check(&mut self) -> Check {
        self.next_age += 1;
        Check::aged(self.next_age - 1)
    }

    /// Storage for `uri`, whose check is `check`, now holds `stored`.
    /// Returns `true` when this made checking work pending where there was
    /// none, so the host must be woken to run steps.
    pub fn observe(&mut self, uri: &[u8], check: &Check, stored: Stored) -> Result<bool, Errno> {
        if !check.has_work(stored) || self.queue.contains_key(&check.age) {
            return Ok(false);
        }
        let was_idle = self.queue.is_empty();
        self.queue.insert(check.age, owned(uri)?);
        Ok(was_idle)
    }

    /// One bounded step of checking: hash at most [`STEP_BYTES`] of one
    /// resource in `resources`, reading its stored bytes back with `read`.
    /// `parts` gives a resource's check and what storage holds for it.
    pub fn step<R>(
        &mut self,
        resources: &mut BTreeMap<Vec<u8>, R>,
        parts: fn(&mut R) -> (&mut Check, Stored),
        read: &mut dyn FnMut(u64, &mut [u8]) -> Result<(), Errno>,
    ) -> StepResult {
        while let Some(age) = self.next() {
            let Some(resource) = resources.get_mut(self.queue[&age].as_slice()) else {
                self.queue.remove(&age);
                continue;
            };
            let (check, stored) = parts(resource);
            if check.age != age || !check.has_work(stored) {
                self.queue.remove(&age);
                continue;
            }
            let settled = check.advance(stored, &mut self.buffer, read);
            if !check.has_work(stored) {
                self.queue.remove(&age);
            }
            return StepResult { more: !self.queue.is_empty(), settled };
        }
        StepResult::default()
    }

    /// The age of the resource the next step works on: alternately the
    /// oldest, and the next in age order after the last one served.
    fn next(&mut self) -> Option<u64> {
        let oldest = *self.queue.first_key_value()?.0;
        let take_oldest = self.oldest_turn;
        self.oldest_turn = !take_oldest;
        if take_oldest {
            return Some(oldest);
        }
        let after = self.cursor.and_then(|cursor| {
            self.queue.range((Bound::Excluded(cursor), Bound::Unbounded)).next().map(|(&age, _)| age)
        });
        let age = after.unwrap_or(oldest);
        self.cursor = Some(age);
        Some(age)
    }
}

fn owned(uri: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut owned = Vec::new();
    owned.try_reserve_exact(uri.len()).map_err(|_| Errno::ENOMEM)?;
    owned.extend_from_slice(uri);
    Ok(owned)
}
