//! What a kernel does with the channel of a thread whose program is in a memory
//! group: take the request, go on until it is answered or has to wait, and tell
//! the thread to leave when its program is over.

use super::*;
use crate::wait_queue::MonotonicNs;

const NS_PER_MS: MonotonicNs = 1_000_000;
/// How long a wait for room in the notification queue lasts before it is looked
/// at again. What it waits for may never change it, if the image stops.
const LOOK_AGAIN_MS: u32 = 10;

/// When a call has to be looked at again.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    /// When something happens to it: an answer, a signal, `SIGCONT`.
    Rest,
    Now,
    At(MonotonicNs),
    /// When this wait on a word of the group's memory is over.
    Word(u64),
    /// When the group's `MemoryGroups::room_changes` is another number.
    Room(u64),
}

/// How far a request got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// Serve this call, and then `complete_group_channel_request`.
    Serve { token: u64, flags: u32 },
    /// It is not over. `stopped`: its process has to go on first.
    Waits { stopped: bool },
    /// The thread has its answer, or there was no request. It may ask again.
    Over,
    /// Nobody waits for an answer in this channel any more.
    Gone,
}

/// How far the kernel is with the request of a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Its process was stopped when it came, so its call was not served yet.
    New,
    /// Its call was served, and `complete_group_channel_request` is to come.
    /// `cloned`: the thread that it made, which the host starts.
    Served { token: u64, syscall: u32, cloned: Option<u32> },
    /// Its answer is there, and only has to reach the thread.
    Answered,
}

impl ProcessTable {
    /// The group's record of thread `tid` of program `generation` of `pid`,
    /// also when the thread or its program has ended.
    pub fn group_channel_receipt(&mut self, pid: u32, tid: u32, generation: u64) -> Option<ReceiptRecord> {
        if self.get(pid).is_some_and(|process| process.exec_generation == generation) {
            // Most programs are in no group, and each of their calls asks here.
            if matches!(self.process_memory_group(pid), Ok(None)) {
                return None;
            }
            if let Ok(Some(admission)) = self.memory_group_task(pid, tid) {
                let receipt = admission.record();
                if receipt.generation == generation {
                    return Some(receipt);
                }
            }
        }
        self.group_completions_ref().bindings.values().map(|binding| binding.receipt)
            .find(|receipt| (receipt.pid, receipt.tid, receipt.generation) == (pid, tid, generation))
    }

    /// Take the request in the channel of thread `receipt` and go on with it.
    pub fn take_group_request(&mut self, receipt: ReceiptRecord, host: &mut dyn HostIO) -> Result<Left, Errno> {
        // The host may look at a channel whose thread is gone, or whose
        // request waits.
        if self.group_channel_gone(receipt) || self.group_request_outlived_image(receipt)? {
            return Ok(Left::Gone);
        }
        if self.completion_binding(receipt)?.call.is_none() {
            match self.capture_group_channel_request(receipt, host) {
                Ok(_) => {}
                // There is no request.
                Err(Errno::EBUSY) => return Ok(Left::Over),
                Err(error) => return Err(error),
            }
        }
        self.go_on_with_group_request(receipt, host)
    }

    /// Go on with the request of thread `receipt`, if it has one, until its
    /// call has to be served, or it is answered, or it has to wait.
    pub fn go_on_with_group_request(&mut self, receipt: ReceiptRecord, host: &mut dyn HostIO) -> Result<Left, Errno> {
        if self.group_channel_gone(receipt) {
            return Ok(Left::Gone);
        }
        let Some(Call { token, .. }) = self.completion_binding(receipt)?.call else { return Ok(Left::Over) };
        let later = |host: &mut dyn HostIO, ms: u32| {
            // Without a clock it is always time.
            crate::wait_park::now_ns(host).map_or(Look::Now, |now| Look::At(now + MonotonicNs::from(ms) * NS_PER_MS))
        };
        loop {
            let effect = match self.poll_group_channel_completion(receipt, token, host) {
                Err(Errno::ENOMEM) => Effect::Retry { delay: LOOK_AGAIN_MS },
                effect => effect?,
            };
            let mut stopped = false;
            let look = match effect {
                Effect::Dispatch => {
                    let flags = self.completion_binding(receipt)?.call.map_or(0, |call| call.flags);
                    return Ok(Left::Serve { token, flags });
                }
                Effect::Published { .. } | Effect::Discarded => {
                    self.acknowledge_group_channel_completion(receipt, token)?;
                    let again = matches!(effect, Effect::Published { relisten: true, .. });
                    return Ok(if again { Left::Over } else { Left::Gone });
                }
                Effect::InterruptTransport { receipt: other, token, .. } => {
                    self.report_group_completion_interrupt(other, token, false)?;
                    continue;
                }
                // The image is lost, and what its programs share may be too.
                Effect::Fatal => return Err(Errno::EIO),
                Effect::Captured => Look::Rest,
                Effect::WaitStopped => {
                    stopped = true;
                    Look::Rest
                }
                Effect::Retry { delay } => later(host, delay),
                Effect::WaitRoom(changes) => Look::Room(changes),
                Effect::Observe { wait, .. } | Effect::CancelObservation { wait, .. }
                    if self.group_request_look(receipt)? == Look::Word(wait.token) => Look::Word(wait.token),
                Effect::Observe { resource, wait } => {
                    let begun = host.group_memory_wait(resource, wait.address, wait.expected, LOOK_AGAIN_MS, wait.token);
                    if begun == Ok(true) {
                        Look::Word(wait.token)
                    } else {
                        self.settle_group_completion_observation(receipt, token, wait.token)?;
                        if begun.is_ok() {
                            continue;
                        }
                        later(host, 1)
                    }
                }
                // `Observe` begins the wait at once, so this one is under way.
                Effect::CancelObservation { .. } => return Err(Errno::EIO),
            };
            let mut binding = self.completion_binding(receipt)?;
            binding.call.as_mut().ok_or(Errno::EIO)?.look = look;
            self.set_completion_binding(binding);
            return Ok(Left::Waits { stopped });
        }
    }

    fn group_request_look(&self, receipt: ReceiptRecord) -> Result<Look, Errno> {
        Ok(self.completion_binding(receipt)?.call.ok_or(Errno::EIO)?.look)
    }

    /// The call of thread `receipt` was served and waits. A handler that a
    /// signal chose meanwhile interrupts it.
    pub fn group_request_waits(&mut self, receipt: ReceiptRecord, host: &mut dyn HostIO) -> Result<Left, Errno> {
        let mut binding = self.completion_binding(receipt)?;
        if binding.signal.is_some() && binding.call.is_some_and(|call| call.phase == Phase::Captured && call.dispatched) {
            binding.interrupt = true;
            self.set_completion_binding(binding);
        }
        self.go_on_with_group_request(receipt, host)
    }

    /// The `clone` of `receipt` made thread `made`.
    pub fn note_group_clone(&mut self, receipt: ReceiptRecord, made: u32) -> Result<(), Errno> {
        let mut binding = self.completion_binding(receipt)?;
        binding.call.as_mut().ok_or(Errno::ESRCH)?.cloned = Some(made);
        self.set_completion_binding(binding);
        Ok(())
    }

    /// The request of thread `receipt` that is not answered yet.
    pub fn taken_group_request(&self, receipt: ReceiptRecord) -> Option<Taken> {
        let Call { token, syscall, phase, dispatched, cloned, .. } = self.completion_binding(receipt).ok()?.call?;
        Some(match (phase, dispatched) {
            (Phase::Captured, false) => Taken::New,
            (Phase::Captured, true) => Taken::Served { token, syscall, cloned },
            _ => Taken::Answered,
        })
    }

    /// The program of thread `receipt`, or the thread, is over: answer its last
    /// request so that it leaves. Returns whether there was one.
    pub fn retire_group_request(&mut self, receipt: ReceiptRecord, host: &mut dyn HostIO) -> Result<bool, Errno> {
        if self.group_channel_gone(receipt) {
            return Ok(false);
        }
        let binding = self.completion_binding(receipt)?;
        if !binding.natural_exit && !binding.process_exit && !binding.exec_retired {
            return Err(Errno::ESRCH);
        }
        if self.group_request_outlived_image(receipt)? {
            return Ok(false);
        }
        if binding.call.is_none() {
            match self.capture_group_channel_request(receipt, host) {
                Ok(_) => {}
                Err(Errno::EBUSY) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        let mut binding = self.completion_binding(receipt)?;
        let call = binding.call.as_mut().ok_or(Errno::EIO)?;
        if call.phase == Phase::Captured {
            call.phase = Phase::Ready;
            self.set_completion_binding(binding);
        }
        self.go_on_with_group_request(receipt, host)?;
        Ok(true)
    }

    /// The host lets go of the channel of thread `receipt`.
    pub fn detach_group_channel(&mut self, receipt: ReceiptRecord, host: &mut dyn HostIO) -> Result<(), Errno> {
        if !self.group_channel_gone(receipt) {
            self.detach_group_completion_channel(receipt)?;
            self.go_on_with_group_request(receipt, host)?;
        }
        Ok(())
    }

    /// When a request has to be looked at next. The past means now.
    pub(crate) fn next_group_request(&self) -> Option<MonotonicNs> {
        self.group_completions_ref().bindings.values().filter_map(|binding| match binding.call?.look {
            Look::Now => Some(MonotonicNs::MIN),
            Look::At(at) => Some(at),
            Look::Room(changes) => (changes != self.group_room_changes(binding.receipt)).then_some(MonotonicNs::MIN),
            Look::Rest | Look::Word(_) => None,
        }).min()
    }

    /// Go on with every request for which it is time at `now`. The host hears of
    /// each answer (`Parks::tell_answered`).
    pub fn settle_group_requests(&mut self, now: MonotonicNs, host: &mut dyn HostIO) -> Result<(), Errno> {
        let mut after = Key(0, 0);
        while let Some((key, binding)) = self.group_completions_ref().bindings.next_after(&after)
            .map(|(key, binding)| (*key, *binding)) {
            after = key;
            let due = match binding.call.map(|call| call.look) {
                Some(Look::Now) => true,
                Some(Look::At(at)) => at <= now,
                Some(Look::Room(changes)) => changes != self.group_room_changes(binding.receipt),
                _ => false,
            };
            if due {
                match self.go_on_with_group_request(binding.receipt, host)? {
                    Left::Over => {
                        let ReceiptRecord { pid, tid, .. } = binding.receipt;
                        crate::wait_park::with(|parks| parks.tell_answered(pid, tid));
                    }
                    // Only a request that was served has a time to look again.
                    Left::Serve { .. } => unreachable!("a call is served when it is taken"),
                    Left::Waits { .. } | Left::Gone => {}
                }
            }
        }
        Ok(())
    }

    /// Wait `token` on the memory of `group` is over. Returns whether a request
    /// waited for it.
    pub(crate) fn group_request_woken(&mut self, group: u32, token: u64) -> bool {
        let waiting = self.group_completions_ref().bindings.values().copied().find(|binding| {
            binding.receipt.group == group
                && binding.call.is_some_and(|call| call.wait.is_some_and(|wait| wait.token == token))
        });
        let Some(mut binding) = waiting else { return false };
        let call = binding.call.as_mut().expect("found just now");
        call.wait = None;
        call.look = Look::Now;
        self.set_completion_binding(binding);
        true
    }
}
