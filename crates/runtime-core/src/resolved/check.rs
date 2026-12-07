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
//!
//! # Which resource a step works on
//!
//! Every other step goes to the oldest resource with work: the one whose
//! first bytes were stored earliest. The steps between rotate through the
//! rest in the order they became pending, and a resource that becomes
//! pending joins the back. So a stream of small files cannot hold up a
//! large one, which finishes in at most about twice the steps it would
//! take alone, and a small file is still checked within about two steps
//! per resource ahead of it instead of waiting behind a large one. Once
//! the oldest finishes, the next oldest takes its place, so every resource
//! gets its turn. A resource keeps its age while it waits for more bytes
//! and when its transfer restarts; only a forgotten resource starts over.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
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
    /// When the resource's first bytes were stored, as a sequence number:
    /// lower is older. See the module documentation.
    age: u64,
    stored: Stored,
    hashed: u64,
    hasher: Sha256,
    outcome: Option<Result<Arrival, Errno>>,
}

impl Check {
    fn new(age: u64, stored: Stored) -> Self {
        Check { age, stored, hashed: 0, hasher: Sha256::new(), outcome: None }
    }

    /// Whether a step has anything to do for this resource now.
    fn has_work(&self) -> bool {
        self.outcome.is_none() && (self.hashed < self.stored.length || self.stored.complete)
    }
}

struct Checker {
    checks: BTreeMap<Vec<u8>, Check>,
    /// Resources a step has work for, by age: the first is the oldest.
    pending: BTreeMap<u64, Vec<u8>>,
    /// The ages of the same resources, in turn order.
    rotation: VecDeque<u64>,
    /// Whether the next step goes to the oldest resource.
    oldest_turn: bool,
    /// The age the next new resource gets.
    next_age: u64,
    /// Reused between steps, so a step allocates nothing.
    buffer: Vec<u8>,
}

static CHECKER: Mutex<Checker> = Mutex::new(Checker {
    checks: BTreeMap::new(),
    pending: BTreeMap::new(),
    rotation: VecDeque::new(),
    oldest_turn: true,
    next_age: 0,
    buffer: Vec::new(),
});

/// Make the resource of `age` pending, at the back of the rotation.
fn enqueue(pending: &mut BTreeMap<u64, Vec<u8>>, rotation: &mut VecDeque<u64>, age: u64, uri: &[u8]) -> Result<(), Errno> {
    if pending.contains_key(&age) {
        return Ok(());
    }
    rotation.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
    pending.insert(age, owned(uri)?);
    rotation.push_back(age);
    Ok(())
}

/// The resource of `age` has no work for now.
fn dequeue(pending: &mut BTreeMap<u64, Vec<u8>>, rotation: &mut VecDeque<u64>, age: u64) {
    if pending.remove(&age).is_some() {
        if let Some(index) = rotation.iter().position(|&queued| queued == age) {
            rotation.remove(index);
        }
    }
}

/// Storage for `uri` now holds `stored`. Returns `true` when this made
/// checking work pending where none was, so the caller should ask the host
/// to run steps; while work is pending the host keeps running them.
pub fn observe(uri: &[u8], stored: Stored) -> Result<bool, Errno> {
    let mut guard = CHECKER.lock();
    let checker = &mut *guard;
    let was_idle = checker.pending.is_empty();
    let (age, has_work) = match checker.checks.get_mut(uri) {
        Some(check) => {
            if check.stored.generation != stored.generation
                || stored.length < check.hashed
                || (check.stored.complete && stored != check.stored)
            {
                // The stored bytes were rewritten; the resource keeps its age.
                *check = Check::new(check.age, stored);
            } else {
                check.stored = stored;
            }
            (check.age, check.has_work())
        }
        None => {
            let check = Check::new(checker.next_age, stored);
            let has_work = check.has_work();
            checker.checks.insert(owned(uri)?, check);
            checker.next_age += 1;
            (checker.next_age - 1, has_work)
        }
    };
    if has_work {
        enqueue(&mut checker.pending, &mut checker.rotation, age, uri)?;
    } else {
        dequeue(&mut checker.pending, &mut checker.rotation, age);
    }
    Ok(was_idle && !checker.pending.is_empty())
}

/// Stop checking `uri`; its stored bytes are gone.
pub fn forget(uri: &[u8]) {
    let mut guard = CHECKER.lock();
    let checker = &mut *guard;
    if let Some(check) = checker.checks.remove(uri) {
        dequeue(&mut checker.pending, &mut checker.rotation, check.age);
    }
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
/// check once every byte of a complete resource is hashed. The module
/// documentation says which resource.
pub fn step(read: &mut dyn FnMut(u64, &mut [u8]) -> Result<(), Errno>) -> StepResult {
    let mut guard = CHECKER.lock();
    let checker = &mut *guard;
    let Some((&oldest, _)) = checker.pending.first_key_value() else {
        return StepResult::default();
    };
    let age = if checker.oldest_turn || checker.pending.len() == 1 {
        oldest
    } else {
        // The front of the rotation, skipping the oldest, which has its
        // own turns; whichever is taken moves to the back.
        let mut age = checker.rotation.pop_front().expect("every pending resource is in the rotation");
        checker.rotation.push_back(age);
        if age == oldest {
            age = checker.rotation.pop_front().expect("more than one resource is pending");
            checker.rotation.push_back(age);
        }
        age
    };
    checker.oldest_turn = !checker.oldest_turn;
    let uri = checker.pending.get(&age).expect("a pending resource has a URI").clone();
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
        dequeue(&mut checker.pending, &mut checker.rotation, age);
    }
    StepResult { more: !checker.pending.is_empty(), settled }
}

/// Forget every check. Only tests need this.
#[cfg(test)]
pub(crate) fn reset() {
    let mut checker = CHECKER.lock();
    checker.checks.clear();
    checker.pending.clear();
    checker.rotation.clear();
    checker.oldest_turn = true;
}

/// Record a finished check without hashing, for tests whose fixture hosts
/// serve bytes themselves.
#[cfg(test)]
pub(crate) fn record_for_test(uri: &[u8], stored: Stored, arrival: Arrival) {
    let mut guard = CHECKER.lock();
    let checker = &mut *guard;
    if let Some(old) = checker.checks.remove(uri) {
        dequeue(&mut checker.pending, &mut checker.rotation, old.age);
    }
    let mut check = Check::new(checker.next_age, stored);
    checker.next_age += 1;
    check.hashed = stored.length;
    check.outcome = Some(Ok(arrival));
    checker.checks.insert(uri.to_vec(), check);
}

fn owned(uri: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut owned = Vec::new();
    owned.try_reserve_exact(uri.len()).map_err(|_| Errno::ENOMEM)?;
    owned.extend_from_slice(uri);
    Ok(owned)
}
