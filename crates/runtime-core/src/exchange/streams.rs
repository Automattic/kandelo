//! Streamed exchange entries: FIFOs whose other end is the host.
//!
//! Both kinds are ordinary kernel FIFOs (`crate::fifo`): a tmpfs
//! `Special(S_IFIFO)` node, a path-keyed registry name and a
//! [`crate::pipe::PipeBuffer`] of 64 KiB. Guests use them with the usual
//! `open`/`read`/`write`/`poll` semantics; the host is the other endpoint.
//!
//! - **Inputs.** A host `ReadableStream` becomes a FIFO in its batch. The
//!   host holds a writer endpoint from the moment the batch appears, so a
//!   reader's open never blocks. A request brings bytes ([`feed`]), and if not
//!   all fit, it waits until readers made room: that is the backpressure. Ending the host
//!   stream marks the FIFO finished, so readers see end-of-file after the
//!   buffered bytes; a host stream error makes them fail with EIO instead.
//!   The host keeps its writer endpoint until the source is released, so a
//!   reader that opens late still never blocks. When
//!   no name and no reader remain, the source is released and the host
//!   cancels its stream.
//! - **Outputs.** A FIFO published from a session. The host becomes a
//!   reader at the first [`read_output`]: until then a blocking
//!   writer's open waits and an `O_NONBLOCK` one fails with ENXIO, as for
//!   any FIFO without a reader. When the host's lease ends, its reader
//!   closes, so writers get EPIPE and SIGPIPE.
//!
//! The exchange holds a path reference on every stream's pipe (as an
//! `O_PATH` descriptor does), so the pipe's slot is never freed and reused
//! while it is tracked here.
//!
//! The pipe layer reports readiness changes through `crate::wakeup::push`.
//! While any stream exists, [`on_wake`] marks the stream's pipe dirty.
//! [`collect`], which runs when the kernel settles, lets the request go on that
//! waits for such a pipe. With no streams the hook is one relaxed atomic load.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, Ordering};

use wasm_posix_shared::mode::S_IFIFO;
use wasm_posix_shared::Errno;
use wasm_posix_shared::device_notice_wire::KIND_COMPUTER_REQUEST;

use super::batches::{self, Notification};
use super::ids::ExchangeId;
use crate::pipe::{FifoOpenSide, PipeBuffer, DEFAULT_PIPE_CAPACITY};

/// Streamed outputs not yet finished and released (spec quota).
pub const MAX_UNFINISHED_OUTPUTS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    /// The host writes `source` into the FIFO while `host_writer` (until its
    /// stream ends). Its endpoint is held until the source is released.
    /// `waiting` is the owner's request that has more bytes than fit.
    Input { source: u64, host_writer: bool, waiting: Option<u32> },
    /// A published output; the host reads it once `host_reader`. `waiting` is
    /// the owner's request that wants bytes when there are none.
    Output { output: ExchangeId, host_reader: bool, waiting: Option<u32> },
}

struct Locked<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `locked` serializes every access; no reference escapes `with`.
unsafe impl<T> Sync for Locked<T> {}

impl<T> Locked<T> {
    const fn new(value: T) -> Self {
        Locked { locked: AtomicBool::new(false), value: UnsafeCell::new(value) }
    }

    fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        struct Unlock<'a>(&'a AtomicBool);
        impl Drop for Unlock<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _unlock = Unlock(&self.locked);
        // SAFETY: see `Locked`.
        f(unsafe { &mut *self.value.get() })
    }
}

/// Streams by pipe index. Pipe operations run while this is held, and they
/// call [`on_wake`], so [`WATCH`] is a separate lock that is never held
/// across a pipe operation.
static STREAMS: Locked<BTreeMap<usize, Stream>> = Locked::new(BTreeMap::new());

struct Watch {
    watched: BTreeSet<u32>,
    dirty: BTreeSet<u32>,
}

static WATCH: Locked<Watch> = Locked::new(Watch { watched: BTreeSet::new(), dirty: BTreeSet::new() });

/// Whether any stream exists: the wakeup hook's fast path.
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn pipes() -> &'static mut crate::pipe::PipeTable {
    // SAFETY: the kernel services one syscall at a time.
    unsafe { crate::pipe::global_pipe_table() }
}

fn watch(pipe_idx: usize) {
    WATCH.with(|watch| {
        watch.watched.insert(pipe_idx as u32);
        watch.dirty.insert(pipe_idx as u32);
    });
    ACTIVE.store(true, Ordering::Relaxed);
    super::mark_due();
}

fn unwatch(pipe_idx: usize) {
    let empty = WATCH.with(|watch| {
        watch.watched.remove(&(pipe_idx as u32));
        watch.dirty.remove(&(pipe_idx as u32));
        watch.watched.is_empty()
    });
    if empty {
        ACTIVE.store(false, Ordering::Relaxed);
    }
}

/// `crate::wakeup::push` saw a readiness change on pipe `idx`.
#[inline]
pub fn on_wake(idx: u32, wake_type: u8) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    // Somebody who opens the other end changes both at once.
    if wake_type & (crate::wakeup::WAKE_READABLE | crate::wakeup::WAKE_WRITABLE) == 0 {
        return;
    }
    mark(idx);
}

/// A stream's pipe changed in a way the pipe layer does not report (its last
/// name went away).
pub fn touch(pipe_idx: usize) {
    if ACTIVE.load(Ordering::Relaxed) {
        mark(pipe_idx as u32);
    }
}

fn mark(idx: u32) {
    let marked = WATCH.with(|watch| watch.watched.contains(&idx) && watch.dirty.insert(idx));
    if marked {
        super::mark_due();
    }
}

/// Create the input FIFO at `path` for host stream `source`, owned by `uid`
/// and the exchange group, mode 0440. The host is its writer from now on.
pub fn create_input(path: &[u8], source: u64, uid: u32, gid: u32) -> Result<(), Errno> {
    let pipe_idx = pipes().prepare_slot()?;
    let prepared_name = unsafe { crate::fifo::global_fifo_table() }.prepare_registration(path, pipe_idx)?;
    crate::tmpfs::mknod_special(path, 0o440, uid, gid, S_IFIFO)?;
    let metadata = crate::tmpfs::lstat(path)?;
    pipes().publish_prepared(pipe_idx, PipeBuffer::new_fifo(DEFAULT_PIPE_CAPACITY, metadata));
    assert!(unsafe { crate::fifo::global_fifo_table() }.publish_registration(prepared_name));
    STREAMS.with(|streams| {
        if let Some(pipe) = pipes().get_mut(pipe_idx) {
            pipe.add_fifo_path_ref();
            pipe.add_fifo_endpoint_ref(FifoOpenSide::Writer);
            pipe.publish_fifo_open(FifoOpenSide::Writer);
        }
        streams.insert(pipe_idx, Stream::Input { source, host_writer: true, waiting: None });
    });
    watch(pipe_idx);
    Ok(())
}

fn input_pipe(streams: &BTreeMap<usize, Stream>, source: u64) -> Option<(usize, bool)> {
    streams.iter().find_map(|(&pipe_idx, stream)| match *stream {
        Stream::Input { source: s, host_writer, .. } if s == source => Some((pipe_idx, host_writer)),
        _ => None,
    })
}

/// Write the bytes of `request` into input `source`'s FIFO: as many as fit,
/// possibly 0. If not all do, a notice for the request follows when there is
/// room. ENOENT once the source is released; EPIPE after the host ended it.
pub fn feed(request: u32, source: u64, data: &[u8]) -> Result<usize, Errno> {
    STREAMS.with(|streams| {
        let (pipe_idx, host_writer) = input_pipe(streams, source).ok_or(Errno::ENOENT)?;
        if !host_writer {
            return Err(Errno::EPIPE);
        }
        let pipe = pipes().get_mut(pipe_idx).ok_or(Errno::ENOENT)?;
        let count = pipe.try_write(data)?;
        let waiting = (count < data.len()).then_some(request);
        streams.insert(pipe_idx, Stream::Input { source, host_writer, waiting });
        Ok(count)
    })
}

/// The host stream for input `source` ended: cleanly (readers see
/// end-of-file after the buffered bytes) or with an error (they see EIO).
pub fn end_input(source: u64, failed: bool) -> Result<(), Errno> {
    let pipe_idx = STREAMS.with(|streams| {
        let (pipe_idx, host_writer) = input_pipe(streams, source).ok_or(Errno::ENOENT)?;
        if !host_writer {
            return Err(Errno::EPIPE);
        }
        if let Some(pipe) = pipes().get_mut(pipe_idx) {
            if failed {
                pipe.fail_reads_after_buffered(Errno::EIO);
            }
            // Keep the endpoint (a late reader's open must not block), but
            // let empty reads end.
            pipe.finish_writes();
        }
        streams.insert(pipe_idx, Stream::Input { source, host_writer: false, waiting: None });
        Ok(pipe_idx)
    })?;
    touch(pipe_idx);
    Ok(())
}

/// Track a published output FIFO.
pub fn register_output(pipe_idx: usize, output: ExchangeId) {
    STREAMS.with(|streams| {
        if let Some(pipe) = pipes().get_mut(pipe_idx) {
            pipe.add_fifo_path_ref();
        }
        streams.insert(pipe_idx, Stream::Output { output, host_reader: false, waiting: None });
    });
    watch(pipe_idx);
}

/// How many streamed outputs are published and not yet released.
pub fn unfinished_outputs() -> usize {
    STREAMS.with(|streams| streams.values().filter(|s| matches!(s, Stream::Output { .. })).count())
}

fn output_pipe(streams: &BTreeMap<usize, Stream>, output: &ExchangeId) -> Option<(usize, bool)> {
    streams.iter().find_map(|(&pipe_idx, stream)| match stream {
        Stream::Output { output: o, host_reader, .. } if o == output => Some((pipe_idx, *host_reader)),
        _ => None,
    })
}

/// Whether `output` is a streamed output.
pub fn is_output(output: &ExchangeId) -> bool {
    STREAMS.with(|streams| output_pipe(streams, output).is_some())
}

/// Read for `request` what a streamed output's writer has written. The first
/// read makes the host the FIFO's reader, and a writer waiting in `open`
/// proceeds. 0 is the end. `EAGAIN` if there is nothing while a writer may still
/// write, or has not opened yet: then a notice for the request follows.
pub fn read_output(request: u32, output: &ExchangeId, out: &mut [u8]) -> Result<usize, Errno> {
    STREAMS.with(|streams| {
        let (pipe_idx, host_reader) = output_pipe(streams, output).ok_or(Errno::ENOENT)?;
        let pipe = pipes().get_mut(pipe_idx).ok_or(Errno::ENOENT)?;
        if !host_reader {
            pipe.add_fifo_endpoint_ref(FifoOpenSide::Reader);
            pipe.publish_fifo_open(FifoOpenSide::Reader);
        }
        let mut now = |waiting| streams.insert(pipe_idx, Stream::Output { output: *output, host_reader: true, waiting });
        now(None);
        let count = pipe.read(out);
        if count > 0 {
            return Ok(count);
        }
        // The host's read-only endpoint makes the hang-up sticky once a writer
        // that opened has closed; before any writer opens there is no EOF.
        if !pipe.is_write_end_open() && pipe.read_end_has_hangup() {
            Ok(0)
        } else {
            now(Some(request));
            Err(Errno::EAGAIN)
        }
    })
}

/// Stop tracking a streamed output (released by the host or withdrawn by the
/// guest), closing the host's reader: writers then get EPIPE and SIGPIPE.
/// Returns the FIFO's pipe index if it was a stream.
pub fn close_output(output: &ExchangeId) -> Option<usize> {
    let pipe_idx = STREAMS.with(|streams| {
        let (pipe_idx, host_reader) = output_pipe(streams, output)?;
        // Whoever waits for its bytes learns that it is gone.
        if let Some(Stream::Output { waiting: Some(request), .. }) = streams.remove(&pipe_idx) {
            go_on(request);
        }
        if let Some(pipe) = pipes().get_mut(pipe_idx) {
            if host_reader {
                pipe.close_fifo_read_only();
            } else {
                // A writer waiting in open for a reader that will never come
                // proceeds, and its writes fail with EPIPE.
                pipe.release_fifo_open_waiters(FifoOpenSide::Writer);
            }
            pipe.close_fifo_path_ref();
        }
        pipes().free_if_closed(pipe_idx);
        Some(pipe_idx)
    })?;
    unwatch(pipe_idx);
    Some(pipe_idx)
}

/// Request `request` waits no longer for a stream.
pub fn give_up(request: u32) {
    STREAMS.with(|streams| {
        for stream in streams.values_mut() {
            let (Stream::Input { waiting, .. } | Stream::Output { waiting, .. }) = stream;
            if *waiting == Some(request) {
                *waiting = None;
            }
        }
    });
}

fn go_on(request: u32) {
    crate::device_notice::push_once(KIND_COMPUTER_REQUEST, request);
}

/// Look at every stream whose pipe changed. The request that waits for room in
/// an input, or for bytes or the end of an output, goes on. Inputs that no one
/// can reach any more are released.
pub fn collect() {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let dirty: Vec<u32> = WATCH.with(|watch| core::mem::take(&mut watch.dirty).into_iter().collect());
    let mut released = Vec::new();
    STREAMS.with(|streams| {
        for idx in dirty {
            let pipe_idx = idx as usize;
            let Some(stream) = streams.get_mut(&pipe_idx) else {
                continue;
            };
            match stream {
                Stream::Input { source, waiting, .. } => {
                    // The exchange's path reference keeps the pipe allocated.
                    let Some(pipe) = pipes().get_mut(pipe_idx) else {
                        continue;
                    };
                    if pipe.fifo_name_count() == 0 && !pipe.has_readers() {
                        // Unreachable: no name to open and no reader left.
                        // The host's endpoint is held until now, ended or not.
                        pipe.close_write_end();
                        pipe.close_fifo_path_ref();
                        pipes().free_if_closed(pipe_idx);
                        waiting.take().into_iter().for_each(go_on);
                        released.push((pipe_idx, *source));
                        streams.remove(&pipe_idx);
                    } else if pipe.free_space() > 0 {
                        waiting.take().into_iter().for_each(go_on);
                    }
                }
                Stream::Output { waiting, .. } => {
                    let Some(pipe) = pipes().get(pipe_idx) else {
                        continue;
                    };
                    let ended = !pipe.is_write_end_open() && pipe.read_end_has_hangup();
                    if pipe.available() > 0 || ended {
                        waiting.take().into_iter().for_each(go_on);
                    }
                }
            }
        }
    });
    for (pipe_idx, source) in released {
        unwatch(pipe_idx);
        batches::push_notification(Notification::SourceReleased { source });
    }
}

/// Forget every stream. Kernel teardown and tests.
pub fn reset() {
    STREAMS.with(|streams| streams.clear());
    WATCH.with(|watch| {
        watch.watched.clear();
        watch.dirty.clear();
    });
    ACTIVE.store(false, Ordering::Relaxed);
}
