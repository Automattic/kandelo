//! The kernel inspects and controls the SDK's shared wait queue. Unlinking a
//! node wakes its owner; only that returning waiter may recycle the node.

use super::physical::PhysicalMemory;
use wasm_posix_shared::{program_extensions::memory_group_v3 as L, Errno};

const Q: u32 = L::WAIT_HEADER;
const FIRST: u32 = L::WAIT_NODES;
const STEP: u32 = L::WAIT_NODE_BYTES;
const CAPACITY: u32 = (L::PAGE_BYTES - FIRST) / STEP;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WaitState {
    None,
    Waiting,
    Returning,
}

fn node(address: u32) -> bool {
    (FIRST..L::PAGE_BYTES).contains(&address) && (address - FIRST) % STEP == 0
}
fn load(memory: &(impl PhysicalMemory + ?Sized), address: u32) -> Result<u32, Errno> {
    memory.atomic_load(address)
}

struct WaitLink {
    previous: u32,
    node: u32,
    next: u32,
}

/// With the queue locked, validate the whole chain before any publication.
/// If requested, retain the first matching link from that same traversal.
fn validate(memory: &(impl PhysicalMemory + ?Sized), target: Option<u32>) -> Result<Option<WaitLink>, Errno> {
    let mut selected = None;
    let mut at = load(memory, Q + 4)?;
    let mut previous = 0;
    let mut count = 0;
    while at != 0 {
        if !node(at) || count >= CAPACITY || load(memory, at)? != L::WAIT_WAITING {
            return Err(Errno::EIO);
        }
        let next = load(memory, at + 4)?;
        if let Some(address) = target {
            if selected.is_none() && load(memory, at + 8)? == address {
                selected = Some(WaitLink { previous, node: at, next });
            }
        }
        count += 1;
        previous = at;
        at = next;
    }
    let allocated = load(memory, Q + 16)?;
    if load(memory, Q + 8)? != previous || allocated > CAPACITY || allocated < count {
        return Err(Errno::EIO);
    }
    Ok(selected)
}

fn locked<T, M: PhysicalMemory + ?Sized>(
    memory: &mut M,
    operation: impl FnOnce(&mut M) -> Result<T, Errno>,
) -> Result<T, Errno> {
    if memory.atomic_compare_exchange(Q, 0, 1)? != 0 {
        return Err(Errno::EAGAIN);
    }
    let result = validate(memory, None).and_then(|_| operation(memory));
    memory.atomic_store(Q, 0)?;
    memory.atomic_notify(Q, 1)?;
    result
}

fn replica(memory: &(impl PhysicalMemory + ?Sized), root: u32, control: u32) -> Result<(), Errno> {
    if root < L::PAGE_BYTES
        || root % L::PAGE_BYTES != 0
        || control < L::PAGE_BYTES
        || control % L::REPLICA_BYTES != 0
        || u64::from(control) + u64::from(L::REPLICA_BYTES)
            > u64::from(memory.current_pages()?) * u64::from(L::PAGE_BYTES)
        || load(memory, control + L::REPLICA_ROOT)? != root
        || load(memory, control + L::REPLICA_MAGIC_OFFSET)? != L::REPLICA_MAGIC
    {
        return Err(Errno::EIO);
    }
    Ok(())
}

/// Validated exact registration, including already-unlinked returning nodes.
fn registration(
    memory: &(impl PhysicalMemory + ?Sized),
    root: u32,
    control: u32,
) -> Result<(u32, u32, u32), Errno> {
    let at = memory.atomic_load(control + L::REPLICA_WAIT_NODE)?;
    let mut linked = 0;
    let mut predecessor = 0;
    let mut previous = 0;
    let mut next = memory.atomic_load(Q + 4)?;
    while next != 0 {
        if memory.atomic_load(next + 16)? == control {
            linked += 1;
            if next != at {
                return Err(Errno::EIO);
            }
            predecessor = previous;
        }
        previous = next;
        next = memory.atomic_load(next + 4)?;
    }
    if at == 0 {
        return if linked == 0 {
            Ok((0, 0, 0))
        } else {
            Err(Errno::EIO)
        };
    }
    if !node(at) || memory.atomic_load(at + 12)? != root || memory.atomic_load(at + 16)? != control
    {
        return Err(Errno::EIO);
    }
    let state = memory.atomic_load(at)?;
    if !(L::WAIT_WAITING..=L::WAIT_STOPPED).contains(&state)
        || memory.atomic_load(Q + 16)? == 0
        || (state == L::WAIT_WAITING && linked != 1)
        || (state != L::WAIT_WAITING && linked != 0)
    {
        return Err(Errno::EIO);
    }
    Ok((at, state, predecessor))
}

pub(crate) fn inspect(
    memory: &mut (impl PhysicalMemory + ?Sized),
    root: u32,
    control: u32,
) -> Result<WaitState, Errno> {
    replica(memory, root, control)?;
    locked(memory, |memory| {
        let (at, state, _) = registration(memory, root, control)?;
        Ok(if at == 0 {
            WaitState::None
        } else if state == L::WAIT_WAITING {
            WaitState::Waiting
        } else {
            WaitState::Returning
        })
    })
}

pub(crate) fn pause(
    memory: &mut (impl PhysicalMemory + ?Sized),
    root: u32,
    control: u32,
    epoch: u32,
) -> Result<(), Errno> {
    replica(memory, root, control)?;
    if epoch == 0 || load(memory, control + L::REPLICA_REQUEST)? != epoch {
        return Err(Errno::ESRCH);
    }
    locked(memory, |memory| {
        let (at, state, _) = registration(memory, root, control)?;
        if state == L::WAIT_STOPPED {
            return Err(Errno::ESRCH);
        }
        if at != 0 {
            // Parked waiters are quiescent for PTE replacement, but their
            // target pages remain pinned through native return and recycling.
            memory.atomic_store(control + L::REPLICA_ACK, epoch)?;
            memory.atomic_notify(control + L::REPLICA_ACK, u32::MAX)?;
        }
        Ok(())
    })
}

pub(crate) fn stop(
    memory: &mut (impl PhysicalMemory + ?Sized),
    root: u32,
    control: u32,
) -> Result<(), Errno> {
    replica(memory, root, control)?;
    memory.atomic_store(control + L::REPLICA_RUN, 0)?;
    // A paused SDK checkpoint can pass its final alive check before this
    // stop, then enter wait32 after our notify. Change the wait predicate
    // before notifying; a notification alone is lost in that ordering.
    memory.atomic_store(control + L::REPLICA_REQUEST, 0)?;
    let gate = control + L::REPLICA_FORK_REPLAY;
    let pending = memory.atomic_compare_exchange(gate, L::REPLAY_PENDING, L::REPLAY_CANCELLED)?;
    if pending == L::REPLAY_PAUSED { memory.atomic_compare_exchange(gate, L::REPLAY_PAUSED, L::REPLAY_CANCELLED)?; }
    memory.atomic_notify(control + L::REPLICA_FORK_REPLAY, u32::MAX)?;
    memory.atomic_notify(control + L::REPLICA_REQUEST, u32::MAX)?;
    memory.atomic_notify(control + L::REPLICA_ACK, u32::MAX)?;
    locked(memory, |memory| {
        let (at, state, previous) = registration(memory, root, control)?;
        if at == 0 {
            return Ok(());
        }
        if state == L::WAIT_WAITING {
            let next = memory.atomic_load(at + 4)?;
            memory.atomic_store(if previous == 0 { Q + 4 } else { previous + 4 }, next)?;
            if memory.atomic_load(Q + 8)? == at {
                memory.atomic_store(Q + 8, previous)?;
            }
        }
        memory.atomic_store(at, L::WAIT_STOPPED)?;
        memory.atomic_notify(at, 1)?;
        Ok(())
    })
}

/// Give back the queue entry of a stopped Worker that is gone, and cannot do
/// so itself.
pub(crate) fn recycle(
    memory: &mut (impl PhysicalMemory + ?Sized),
    root: u32,
    control: u32,
) -> Result<(), Errno> {
    replica(memory, root, control)?;
    locked(memory, |memory| {
        let (at, state, _) = registration(memory, root, control)?;
        if at == 0 {
            return Ok(());
        }
        if state == L::WAIT_WAITING {
            return Err(Errno::EBUSY);
        }
        memory.atomic_store(control + L::REPLICA_WAIT_NODE, 0)?;
        memory.atomic_store(at, L::WAIT_FREE)?;
        let count = memory.atomic_load(Q + 16)?;
        memory.atomic_store(Q + 16, count - 1)
    })
}

/// The Worker that waited for `control` ended with the host of a frozen
/// machine (`crate::freeze`) and never returns. Unlink its node and recycle
/// it, as the returning waiter does.
pub(crate) fn forget(
    memory: &mut (impl PhysicalMemory + ?Sized),
    root: u32,
    control: u32,
) -> Result<(), Errno> {
    replica(memory, root, control)?;
    locked(memory, |memory| {
        let (at, state, previous) = registration(memory, root, control)?;
        if at == 0 {
            return Ok(());
        }
        if state == L::WAIT_WAITING {
            let next = memory.atomic_load(at + 4)?;
            memory.atomic_store(if previous == 0 { Q + 4 } else { previous + 4 }, next)?;
            if memory.atomic_load(Q + 8)? == at {
                memory.atomic_store(Q + 8, previous)?;
            }
        }
        memory.atomic_store(control + L::REPLICA_WAIT_NODE, 0)?;
        memory.atomic_store(at, L::WAIT_FREE)?;
        let allocated = memory.atomic_load(Q + 16)?;
        memory.atomic_store(Q + 16, allocated - 1)
    })
}

/// The actual kernel publishes a retained result while owning Q. A busy lock
/// is the only retryable outcome; foreign failures after entry are uncertain.
pub(crate) fn publish<M: PhysicalMemory + ?Sized>(memory: &mut M, address: u32,
    publication: impl FnOnce(&mut M) -> Result<(), Errno>,
) -> Result<(), super::storage::completion::PublicationFailure> {
    use super::storage::completion::PublicationFailure as F;
    if memory.atomic_compare_exchange(Q, 0, 1).map_err(F::Fault)? != 0 { return Err(F::Busy); }
    let result = (|| {
        let selected = validate(memory, Some(address))?;
        // The completion writes only to the image's checked private pages.
        // Page zero still holds the same locked queue after that publication.
        publication(memory)?;
        if let Some(WaitLink { previous, node, next }) = selected {
            memory.atomic_store(if previous == 0 { Q + 4 } else { previous + 4 }, next)?;
            if next == 0 { memory.atomic_store(Q + 8, previous)?; }
            memory.atomic_store(node, L::WAIT_NOTIFIED)?;
            memory.atomic_notify(node, 1)?;
        }
        Ok(())
    })();
    let unlocked = memory.atomic_store(Q, 0).and_then(|()| memory.atomic_notify(Q, 1));
    result.map_err(F::Fault)?;
    unlocked.map_err(F::Fault)?;
    memory.atomic_notify(address, 1).map_err(F::Fault)?;
    Ok(())
}

/// Enumerate every allocated node, not just the linked queue: notification
/// and stop leave native target pins until the waiting SDK call returns.
pub(crate) fn visit_pins(
    memory: &mut (impl PhysicalMemory + ?Sized),
    mut visit: impl FnMut(u32, u32, u32),
) -> Result<(), Errno> {
    locked(memory, |memory| {
        let mut count = 0;
        for at in (FIRST..L::PAGE_BYTES).step_by(STEP as usize) {
            let state = memory.atomic_load(at)?;
            if state == L::WAIT_FREE {
                continue;
            }
            if !(L::WAIT_WAITING..=L::WAIT_STOPPED).contains(&state) {
                return Err(Errno::EIO);
            }
            count += 1;
            let target = memory.atomic_load(at + 8)?;
            if target % 4 != 0
                || u64::from(target) + 4
                    > u64::from(memory.current_pages()?) * u64::from(L::PAGE_BYTES)
            {
                return Err(Errno::EIO);
            }
            visit(
                memory.atomic_load(at + 12)?,
                memory.atomic_load(at + 16)?,
                target,
            );
        }
        if count != memory.atomic_load(Q + 16)? {
            return Err(Errno::EIO);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_group::physical::tests::Memory;
    const ROOT: u32 = L::PAGE_BYTES;
    const CONTROL: u32 = 2 * L::PAGE_BYTES;
    fn queued() -> Memory {
        let mut memory = Memory::new(8);
        memory.grow(3).unwrap();
        for (at, value) in [
            (CONTROL + L::REPLICA_ROOT, ROOT),
            (CONTROL + L::REPLICA_MAGIC_OFFSET, L::REPLICA_MAGIC),
            (CONTROL + L::REPLICA_RUN, 1),
            (CONTROL + L::REPLICA_REQUEST, 7),
            (CONTROL + L::REPLICA_WAIT_NODE, FIRST),
            (Q + 4, FIRST),
            (Q + 8, FIRST),
            (Q + 16, 1),
            (FIRST, L::WAIT_WAITING),
            (FIRST + 8, ROOT + 100),
            (FIRST + 12, ROOT),
            (FIRST + 16, CONTROL),
        ] {
            memory.atomic_store(at, value).unwrap();
        }
        memory
    }
    #[test]
    fn publication_selects_the_first_waiter_while_validating_the_whole_chain() {
        let mut memory = queued();
        let second = FIRST + STEP;
        memory.atomic_store(FIRST + 4, second).unwrap();
        memory.atomic_store(FIRST + 8, ROOT).unwrap();
        memory.atomic_store(second, L::WAIT_WAITING).unwrap();
        memory.atomic_store(second + 8, ROOT).unwrap();
        memory.atomic_store(Q + 8, second).unwrap();
        memory.atomic_store(Q + 16, 2).unwrap();
        memory.watch_loads(FIRST + 4);
        publish(&mut memory, ROOT, |mem| mem.atomic_store(ROOT, 123)).unwrap();
        assert_eq!(memory.watched_loads(), 1);
        assert_eq!(memory.atomic_load(Q + 4).unwrap(), second);
        assert_eq!(memory.atomic_load(Q + 8).unwrap(), second);
        assert_eq!(memory.atomic_load(FIRST).unwrap(), L::WAIT_NOTIFIED);
        assert_eq!(memory.atomic_load(second).unwrap(), L::WAIT_WAITING);

        // A malformed tail after a matching waiter must prevent publication.
        memory.atomic_store(second + 4, second + 1).unwrap();
        assert!(publish(&mut memory, ROOT, |mem| mem.atomic_store(ROOT, 456)).is_err());
        assert_eq!(memory.atomic_load(ROOT).unwrap(), 123);
        assert_eq!(memory.atomic_load(second).unwrap(), L::WAIT_WAITING);
        assert_eq!(memory.atomic_load(Q).unwrap(), 0);
    }

    #[test]
    fn pause_acknowledges_a_parked_replica_without_retiring_its_target() {
        let mut memory = queued();
        pause(&mut memory, ROOT, CONTROL, 7).unwrap();
        assert_eq!(memory.atomic_load(CONTROL + L::REPLICA_ACK).unwrap(), 7);
        assert_eq!(
            inspect(&mut memory, ROOT, CONTROL).unwrap(),
            WaitState::Waiting
        );
        let mut pins = 0;
        visit_pins(&mut memory, |_, _, target| {
            assert_eq!(target, ROOT + 100);
            pins += 1;
        })
        .unwrap();
        assert_eq!(pins, 1);
    }
    #[test]
    fn stopped_unlinked_nodes_remain_pinned_until_the_waiter_recycles_them() {
        let mut memory = queued();
        stop(&mut memory, ROOT, CONTROL).unwrap();
        assert_eq!(memory.atomic_load(Q + 4).unwrap(), 0);
        assert_eq!(
            inspect(&mut memory, ROOT, CONTROL).unwrap(),
            WaitState::Returning
        );
        let mut pins = 0;
        visit_pins(&mut memory, |_, _, _| pins += 1).unwrap();
        assert_eq!(pins, 1);
        assert_eq!(pause(&mut memory, ROOT, CONTROL, 7), Err(Errno::ESRCH));
    }
    #[test]
    fn the_entry_of_a_waiter_that_is_gone_is_free_again() {
        let mut memory = queued();
        assert_eq!(recycle(&mut memory, ROOT, CONTROL), Err(Errno::EBUSY));
        stop(&mut memory, ROOT, CONTROL).unwrap();
        for _ in 0..2 {
            recycle(&mut memory, ROOT, CONTROL).unwrap();
            assert_eq!(inspect(&mut memory, ROOT, CONTROL).unwrap(), WaitState::None);
            visit_pins(&mut memory, |_, _, _| panic!("a pin is left")).unwrap();
        }
    }
    #[test]
    fn forgetting_a_waiter_recycles_its_node_and_keeps_the_others_queued() {
        let mut memory = queued();
        let (other, second) = (3 * L::PAGE_BYTES, FIRST + STEP);
        memory.grow(1).unwrap();
        for (at, value) in [
            (other + L::REPLICA_ROOT, ROOT),
            (other + L::REPLICA_MAGIC_OFFSET, L::REPLICA_MAGIC),
            (other + L::REPLICA_WAIT_NODE, second),
            (FIRST + 4, second),
            (Q + 8, second),
            (Q + 16, 2),
            (second, L::WAIT_WAITING),
            (second + 8, ROOT + 200),
            (second + 12, ROOT),
            (second + 16, other),
        ] {
            memory.atomic_store(at, value).unwrap();
        }
        forget(&mut memory, ROOT, CONTROL).unwrap();
        assert_eq!(inspect(&mut memory, ROOT, CONTROL).unwrap(), WaitState::None);
        assert_eq!(inspect(&mut memory, ROOT, other).unwrap(), WaitState::Waiting);
        assert_eq!(memory.atomic_load(FIRST).unwrap(), L::WAIT_FREE);
        assert_eq!(memory.atomic_load(Q + 4).unwrap(), second);
        assert_eq!(memory.atomic_load(Q + 16).unwrap(), 1);
        forget(&mut memory, ROOT, other).unwrap();
        assert_eq!(memory.atomic_load(Q + 4).unwrap(), 0);
        assert_eq!(memory.atomic_load(Q + 8).unwrap(), 0);
        assert_eq!(memory.atomic_load(Q + 16).unwrap(), 0);
        forget(&mut memory, ROOT, other).unwrap();
    }
    #[test]
    fn stop_invalidates_a_checkpoint_wait_even_before_queue_drain() {
        for busy in [false, true] {
            let mut memory = queued();
            // A source safe point is paused outside the syscall wait queue.
            for at in [CONTROL + L::REPLICA_WAIT_NODE, Q + 4, Q + 8, Q + 16, FIRST] {
                memory.atomic_store(at, 0).unwrap();
            }
            let epoch = memory.atomic_load(CONTROL + L::REPLICA_REQUEST).unwrap();
            assert_ne!(epoch, 0);
            // vm_checkpoint has read the pause epoch and its last alive check,
            // but has not entered memory.atomic.wait32(request, epoch) yet.
            assert_eq!(memory.atomic_load(CONTROL + L::REPLICA_RUN).unwrap(), 1);
            memory.atomic_store(Q, u32::from(busy)).unwrap();
            assert_eq!(stop(&mut memory, ROOT, CONTROL), if busy { Err(Errno::EAGAIN) } else { Ok(()) });
            assert_eq!(memory.atomic_load(CONTROL + L::REPLICA_RUN).unwrap(), 0);
            // A notify before the native wait is not retained. Its predicate
            // must differ so that a late wait returns not-equal, never sleeps.
            assert_ne!(memory.atomic_load(CONTROL + L::REPLICA_REQUEST).unwrap(), epoch);
        }
    }

    #[test]
    fn contention_and_forged_registration_do_not_authorize_progress() {
        let mut memory = queued();
        memory.atomic_store(Q, 1).unwrap();
        assert_eq!(pause(&mut memory, ROOT, CONTROL, 7), Err(Errno::EAGAIN));
        assert_eq!(memory.atomic_load(CONTROL + L::REPLICA_ACK).unwrap(), 0);
        memory.atomic_store(Q, 0).unwrap();
        memory.atomic_store(FIRST + 16, CONTROL + 64).unwrap();
        assert_eq!(inspect(&mut memory, ROOT, CONTROL), Err(Errno::EIO));
        assert_eq!(memory.atomic_load(Q).unwrap(), 0);
    }
}
