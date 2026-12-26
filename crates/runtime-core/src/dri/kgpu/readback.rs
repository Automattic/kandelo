//! What the GPU worker reads back into guest memory.
//!
//! The worker never writes guest memory (ruling G5): in a browser it can outlive
//! `Worker.terminate()`, and would then write frames that a reset has released.
//! It hands each readback to the host, naming the submission, the buffer entry and
//! the offset, and the host asks the kernel where the bytes go. The kernel knows
//! what each submission may write, and counts the readbacks. A completion takes
//! effect only once every readback the worker posted before it has come in, so a
//! wait never returns before its bytes are there. The host writes them before it
//! calls the device again.

use alloc::collections::VecDeque;

use super::*;

/// One readback, as the worker describes it.
#[derive(Clone, Copy, Debug)]
pub struct Readback {
    /// How many readbacks the worker posted before (mod 2^32).
    pub ordinal: u32,
    pub context: u32,
    pub seqno: u64,
    /// The index of the entry in the submission's buffer table.
    pub buffer: u32,
    pub offset: u32,
    pub len: u32,
}

/// The readbacks of the device's worker, and the completions that wait for them.
pub(super) struct Readbacks {
    /// How many have come in (mod 2^32).
    received: u32,
    /// Completions in the worker's order, with the time each came in.
    held: VecDeque<(i64, Completion)>,
}

impl Readbacks {
    pub(super) const fn new() -> Self {
        Self { received: 0, held: VecDeque::new() }
    }

    pub(super) fn hold(&mut self, batch: Vec<Completion>, now_ns: i64) {
        self.held.extend(batch.into_iter().map(|record| (now_ns, record)));
    }

    pub(super) fn completion_is_due(&self) -> bool {
        self.held.front().is_some_and(|(_, record)| record.aux.wrapping_sub(self.received) as i32 <= 0)
    }

    pub(super) fn next_completion(&mut self, now_ns: i64) -> Option<Completion> {
        if !self.completion_is_due() {
            return None;
        }
        let (since, mut record) = self.held.pop_front()?;
        if record.kind == CompletionKind::Vblank {
            // Its age, which grew while it waited.
            record.time_us += u64::try_from(now_ns - since).unwrap_or(0) / 1000;
        }
        Some(record)
    }
}

impl KgpuDevice {
    /// Where the bytes of `readback` go, in order. `EPROTO` if it is not the next
    /// one, or names bytes its submission may not write.
    pub fn take_readback(&mut self, readback: Readback) -> Result<Vec<abi::Extent>, Errno> {
        let entry = self.in_flight.get(&readback.seqno)
            .filter(|work| work.context == readback.context && work.forwarded_ns.is_some())
            .and_then(|work| work.writes.iter().find(|(buffer, _)| *buffer == readback.buffer))
            .ok_or(Errno::EPROTO)?;
        let total: u64 = entry.1.iter().map(|extent| u64::from(extent.len)).sum();
        if readback.ordinal != self.readbacks.received
            || u64::from(readback.offset) + u64::from(readback.len) > total
        {
            return Err(Errno::EPROTO);
        }
        let (mut skip, mut left) = (readback.offset, readback.len);
        let mut out = Vec::new();
        for extent in &entry.1 {
            if left == 0 {
                break;
            }
            if skip >= extent.len {
                skip -= extent.len;
                continue;
            }
            let len = left.min(extent.len - skip);
            out.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            out.push(abi::Extent { offset: extent.offset + u64::from(skip), len, pad: 0 });
            left -= len;
            skip = 0;
        }
        self.readbacks.received = self.readbacks.received.wrapping_add(1);
        Ok(out)
    }
}
