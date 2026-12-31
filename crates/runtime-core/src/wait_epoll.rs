//! Epoll wait arguments and copyout survive a park in the guest's address space.

use wasm_posix_shared::{Errno, WasmEpollEvent, epoll::MAX_EVENTS};

use crate::guest_ptr::{access, check_writable};
use crate::process::{HostIO, Process};
use crate::signal::SignalMaskWaitKind;
use crate::syscalls::{self, GuestTask, ParkOutcome};
use crate::wait_park::{self, Resume};
use crate::wait_queue::{MonotonicNs, WaitKind, WakeSource};

/// The token of the epoll wait of `tid`, and what the wait waits for now.
pub fn waits_for(proc: &Process, tid: u32) -> Option<(u64, alloc::vec::Vec<WakeSource>)> {
    let (_, lease) = proc.epoll_waits.iter().find(|(owner, _)| *owner == tid)?;
    let sources = crate::epoll::wake_sources(lease.index);
    Some((lease.token, sources.into_iter().flatten().collect()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request {
    fd: i32,
    events: u64,
    capacity: i32,
    pub started: MonotonicNs,
    pub token: u64,
    pub timeout_ns: Option<u64>,
    /// What it waits for changed while its process was stopped.
    pub missed: bool,
}

impl Request {
    fn new(
        host: &mut dyn HostIO,
        task: GuestTask,
        fd: i32,
        events: u64,
        capacity: i32,
        timeout_ms: i32,
    ) -> Result<Self, Errno> {
        if !(1..=MAX_EVENTS).contains(&capacity) {
            return Err(Errno::EINVAL);
        }
        let size = (capacity as u32) * (size_of::<WasmEpollEvent>() as u32);
        if events == 0 {
            return Err(Errno::EFAULT);
        }
        check_writable(host, task.pid as i32, events, size as usize)?;
        Ok(Self {
            fd,
            events,
            capacity,
            started: 0,
            token: 0,
            timeout_ns: (timeout_ms > 0).then(|| timeout_ms as u64 * 1_000_000),
            missed: false,
        })
    }

    /// One attempt of an in-thread `epoll_wait`, which sleeps in its own
    /// Worker instead of parking here. `EAGAIN` means it would wait; the
    /// task's lease on the instance then stays, so the instance notes its
    /// waiter, and the caller tries again or ends the wait with
    /// `epoll::finish_wait`. Any other answer ends it.
    #[allow(clippy::too_many_arguments)]
    pub fn attempt_unparked(
        proc: &mut Process,
        peers: &mut [&mut Process],
        host: &mut dyn HostIO,
        task: GuestTask,
        fd: i32,
        events: u64,
        capacity: i32,
        timeout_ms: i32,
    ) -> Result<i32, Errno> {
        let result = Self::new(host, task, fd, events, capacity, timeout_ms)
            .and_then(|request| request.attempt(proc, peers, host, timeout_ms, None));
        if !matches!(result, Err(Errno::EAGAIN)) {
            crate::epoll::finish_wait(proc, task.tid);
        }
        result
    }

    pub fn start(
        proc: &mut Process,
        peers: &mut [&mut Process],
        host: &mut dyn HostIO,
        task: GuestTask,
        fd: i32,
        events: u64,
        capacity: i32,
        timeout_ms: i32,
        mask_address: u64,
        mask_size: u64,
    ) -> Result<ParkOutcome, Errno> {
        if mask_address != 0 && mask_size != 8 {
            return Err(Errno::EINVAL);
        }
        let mut request = Self::new(host, task, fd, events, capacity, timeout_ms)?;
        let mask = if mask_address != 0 {
            let mut bytes = [0; size_of::<u64>()];
            if host.proc_read_bytes(task.pid as i32, mask_address, &mut bytes) < 0 {
                return Err(Errno::EFAULT);
            }
            Some(u64::from_le_bytes(bytes))
        } else {
            None
        };
        match request.attempt(proc, peers, host, timeout_ms, mask) {
            Ok(count) => Ok(ParkOutcome::Done(count)),
            Err(Errno::EAGAIN) => {
                let result = (|| {
                    request.started = wait_park::now_ns(host)?;
                    let (token, sources) = waits_for(proc, task.tid).ok_or(Errno::EIO)?;
                    request.token = token;
                    let deadline = request
                        .timeout_ns
                        .map(|ns| request.started.saturating_add(ns as i64));
                    wait_park::with(|parks| {
                        parks.park(
                            task.pid,
                            task.tid,
                            WaitKind::EpollWait,
                            sources,
                            deadline,
                            Resume::Epoll(request),
                        )
                    })
                    .map(ParkOutcome::Parked)
                })();
                if result.is_err() {
                    crate::epoll::finish_wait(proc, task.tid);
                    proc.finish_signal_mask_wait_for(task.tid, SignalMaskWaitKind::EpollPwait);
                }
                result
            }
            Err(error) => Err(error),
        }
    }

    pub fn retry(
        self,
        proc: &mut Process,
        peers: &mut [&mut Process],
        host: &mut dyn HostIO,
        tid: u32,
    ) -> Result<i32, Errno> {
        if !proc
            .epoll_waits
            .iter()
            .any(|(owner, lease)| *owner == tid && lease.token == self.token)
        {
            return Err(Errno::ESRCH);
        }
        if matches!(
            syscalls::epoll_wait_still_blocked(proc, host, tid, self.token, peers),
            Ok(true)
        ) {
            return Err(Errno::EAGAIN);
        }
        // The memory may have changed since the wait began, and the attempt
        // takes the events before it writes them.
        check_writable(host, proc.pid as i32, self.events, self.capacity as usize * size_of::<WasmEpollEvent>())?;
        self.attempt(proc, peers, host, -1, None)
    }

    fn attempt(
        self,
        proc: &mut Process,
        peers: &mut [&mut Process],
        host: &mut dyn HostIO,
        timeout_ms: i32,
        mask: Option<u64>,
    ) -> Result<i32, Errno> {
        let (count, events) = syscalls::sys_epoll_pwait_with_peers(
            proc,
            host,
            self.fd,
            self.capacity,
            timeout_ms,
            mask,
            peers,
        )?;
        if count > 0 {
            const EVENTS_PER_COPY: usize = 64;
            const EVENT_BYTES: usize = size_of::<WasmEpollEvent>();
            // The ready queue has already consumed these events. Reuse a
            // bounded buffer so copyout cannot lose them to a heap allocation.
            let mut bytes = [0; EVENTS_PER_COPY * EVENT_BYTES];
            let mut address = self.events;
            for batch in events.chunks(EVENTS_PER_COPY) {
                let output = &mut bytes[..batch.len() * EVENT_BYTES];
                for (record, &(flags, data)) in output.chunks_exact_mut(EVENT_BYTES).zip(batch) {
                    record[..4].copy_from_slice(&flags.to_le_bytes());
                    record[8..16].copy_from_slice(&data.to_le_bytes());
                }
                access(host.proc_write_bytes(proc.pid as i32, address, output))?;
                address += output.len() as u64;
            }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait_park::{Due, Parks};

    const READY: WakeSource = WakeSource::EpollReady(3);

    fn park(parks: &mut Parks, timeout_ns: Option<u64>, token: u64) -> u64 {
        let request =
            Request { fd: 4, events: 1_024, capacity: 1, started: 0, token, timeout_ns, missed: false };
        parks
            .park(
                2,
                2,
                WaitKind::EpollWait,
                alloc::vec![READY, WakeSource::Readiness],
                timeout_ns.map(|ns| ns as i64),
                Resume::Epoll(request),
            )
            .unwrap()
    }

    fn due(parks: &mut Parks, now: Option<i64>, stopped: bool) -> alloc::vec::Vec<crate::wait_queue::WaiterId> {
        let dirty = parks.take_dirty_sources();
        let taken = parks.take_due(&dirty, now, &|_| stopped);
        taken.into_iter().map(|(id, _, _, due)| { assert!(matches!(due, Due::Epoll(_))); id }).collect()
    }

    #[test]
    fn an_epoll_wait_looks_when_told_and_when_its_time_is_up() {
        let mut parks = Parks::new();
        let generation = park(&mut parks, Some(8), 61);
        assert_eq!(parks.next_timeout_ns(0), Some(8));
        assert!(due(&mut parks, Some(7), false).is_empty());
        assert_eq!(due(&mut parks, Some(8), false).len(), 1);
        assert_eq!(parks.expire(8), [(2, 2, 8)]);
        let complete = parks.take_completions();
        assert_eq!(complete.len(), 1);
        assert_eq!((complete[0].generation, complete[0].value), (generation, 0));
        assert_eq!(parks.take_finished_epoll(), [(2, 2, 61, true)]);
        assert_eq!(parks.next_timeout_ns(8), None);
    }

    #[test]
    fn an_epoll_wait_never_looks_for_itself() {
        let mut parks = Parks::new();
        park(&mut parks, None, 41);
        assert_eq!(parks.next_timeout_ns(0), None, "an idle machine sleeps");
        assert_eq!(due(&mut parks, Some(1_000_000_000), false), []);
        parks.note_source_ready(WakeSource::Readiness);
        let id = due(&mut parks, None, false)[0];
        // Everything that it watches now reports to it directly.
        assert!(parks.watch(id, alloc::vec![READY]));
        parks.note_source_ready(WakeSource::Readiness);
        assert_eq!(due(&mut parks, None, false), []);
        parks.note_source_ready(READY);
        assert_eq!(due(&mut parks, None, false), [id]);
    }

    #[test]
    fn a_stopped_process_looks_once_it_goes_on() {
        let mut parks = Parks::new();
        park(&mut parks, None, 41);
        parks.note_source_ready(READY);
        assert!(due(&mut parks, None, true).is_empty());
        assert_eq!(due(&mut parks, None, false).len(), 1);
        assert!(due(&mut parks, None, false).is_empty());
    }

    #[test]
    fn whatever_a_device_reports_reaches_every_epoll() {
        use crate::epoll::Source;
        use crate::ofd::FileType;
        wait_park::with(|parks| {
            *parks = Parks::new();
            park(parks, None, 41);
        });
        let told = || wait_park::with(|parks| parks.take_dirty_sources().contains(&WakeSource::Readiness));
        let elsewhere = i64::MIN + 9;
        for source in [
            Source::Description(crate::lock::OfdId(u64::MAX - 9)),
            Source::Backing(FileType::TimerFd, elsewhere),
            Source::Device(elsewhere),
            Source::Pty(u32::MAX - 9, true),
            Source::DatagramCapacity(u64::MAX - 9),
        ] {
            crate::epoll::notify(source, 1);
            assert!(told(), "{source:?}");
        }
        crate::epoll::notify(Source::Pipe(u32::MAX - 9, crate::wakeup::WAKE_READABLE), 1);
        assert!(!told(), "an epoll that watches a pipe is told of that pipe");
        wait_park::with(|parks| *parks = Parks::new());
    }

    #[test]
    fn an_answer_never_reaches_a_later_wait() {
        let mut parks = Parks::new();
        let old = park(&mut parks, None, 41);
        parks.note_source_ready(READY);
        let first = due(&mut parks, None, false);
        assert_eq!(first.len(), 1);
        parks.retire_process(2);
        let current = park(&mut parks, None, 42);
        assert_ne!(old, current);
        parks.finish_epoll_waiter(first[0], 1);
        assert!(parks.take_completions().is_empty());
        parks.note_source_ready(READY);
        let second = due(&mut parks, None, false);
        parks.finish_epoll_waiter(second[0], 1);
        assert_eq!(parks.take_completions()[0].generation, current);
    }
}
