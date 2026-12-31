//! The executor's Wasm boundary: the `ge_*` exports the GPU worker shell
//! calls.
//!
//! Ownership: the shell owns transport and the WebGL 2 context; this file owns
//! only the crossing. It adapts raw pointers into slices, then hands every
//! decision to `crate::Executor`, which renders through `crate::webgl`.
//!
//! WHY the exports police pointers: the module has a private memory the
//! shell writes into, and the executor promises never to trap. Every pointer
//! the shell passes must therefore lie inside a live `ge_alloc` allocation;
//! anything else is refused with `-EFAULT` instead of becoming an
//! out-of-bounds access, an alias of the executor's own heap, or a corrupt
//! `free`. The shell treats a negative `ge_handle` result as a transport
//! fault, not as a completion.
//!
//! Single-threaded by construction: one GPU worker instantiates one module
//! and calls it from its event loop, never re-entrantly.

extern crate alloc;

use alloc::collections::BTreeMap;
use core::alloc::Layout;
use core::cell::UnsafeCell;

use wasm_posix_shared::Errno;
use wasm_posix_shared::kgpu::{
    COMPLETION_SIZE, EXTENT_SIZE, Extent, KGPU_MAX_EXTENTS, KGPU_PROTOCOL_VERSION, encode_completion,
};

use crate::Executor;
use crate::clock::VblankClock;
use crate::intake::Intake;
use crate::webgl::WebglBackend;

// The renderer's upload imports read extent arrays in place, in the record
// wire layout.
const _: () = assert!(core::mem::size_of::<Extent>() == EXTENT_SIZE);

struct Global<T>(UnsafeCell<T>);
// One GPU worker, one thread: see the module comment.
unsafe impl<T> Sync for Global<T> {}

static EXECUTOR: Global<Executor<WebglBackend>> = Global(UnsafeCell::new(Executor::new(WebglBackend::new())));
static INTAKE: Global<Intake> = Global(UnsafeCell::new(Intake::new()));
static CLOCK: Global<VblankClock> = Global(UnsafeCell::new(VblankClock::new()));
/// Live `ge_alloc` allocations, start -> length.
static ALLOCATIONS: Global<BTreeMap<u32, u32>> = Global(UnsafeCell::new(BTreeMap::new()));

/// Bounds one allocation. A maximal submission record (`KGPU_MAX_BUFFERS`
/// buffers of `KGPU_MAX_EXTENTS` extents) is about 4.2 MiB and a maximal
/// stream 1 MiB, so 16 MiB leaves headroom without letting one request
/// claim most of the 256 MiB memory.
const MAX_ALLOCATION: u32 = 16 << 20;
const ALIGN: usize = 8;
const EFAULT: i32 = -(Errno::EFAULT as i32);

fn allocations() -> &'static mut BTreeMap<u32, u32> {
    unsafe { &mut *ALLOCATIONS.0.get() }
}

/// Whether `[ptr, ptr+len)` lies inside one live allocation.
fn inside_allocation(ptr: u32, len: u32) -> bool {
    let Some((&start, &size)) = allocations().range(..=ptr).next_back() else {
        return false;
    };
    u64::from(ptr) + u64::from(len) <= u64::from(start) + u64::from(size)
}

fn region<'a>(ptr: u32, len: u32) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if !inside_allocation(ptr, len) {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(ptr as usize as *const u8, len as usize) })
}

#[unsafe(no_mangle)]
pub extern "C" fn ge_version() -> u32 {
    KGPU_PROTOCOL_VERSION
}

/// `crate::GE_INTERFACE_VERSION`, which the shell checks with `ge_version`.
#[unsafe(no_mangle)]
pub extern "C" fn ge_interface() -> u32 {
    crate::GE_INTERFACE_VERSION
}

/// The shell has a WebGL 2 context for the `gl` imports: render with it. The
/// shell of a machine with no renderer never calls this. `display` is 1 on a
/// display machine.
#[unsafe(no_mangle)]
pub extern "C" fn ge_open(display: u32) {
    unsafe { &mut *EXECUTOR.0.get() }.backend_mut().open(display != 0);
}

/// Allocate `len` bytes for the shell to fill, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn ge_alloc(len: u32) -> u32 {
    if len == 0 || len > MAX_ALLOCATION {
        return 0;
    }
    let Ok(layout) = Layout::from_size_align(len as usize, ALIGN) else {
        return 0;
    };
    let ptr = unsafe { alloc::alloc::alloc(layout) } as usize as u32;
    if ptr != 0 {
        allocations().insert(ptr, len);
    }
    ptr
}

/// Free an allocation by its exact `ge_alloc` pointer and length; anything
/// else is ignored rather than corrupting the heap.
#[unsafe(no_mangle)]
pub extern "C" fn ge_free(ptr: u32, len: u32) {
    if allocations().get(&ptr) != Some(&len) {
        return;
    }
    allocations().remove(&ptr);
    unsafe {
        alloc::alloc::dealloc(
            ptr as usize as *mut u8,
            Layout::from_size_align_unchecked(len as usize, ALIGN),
        )
    }
}

/// The least room `ge_handle` takes: a context whose run the record's
/// owner change ended with a failed check, then the record's own. It
/// writes every completion it decided, up to `out_cap` (interface 4).
pub const HANDLE_COMPLETIONS: u32 = 2;

/// `GE_DEVICE_FAULT` as the signed answer of `ge_handle` and `ge_poll`.
const DEVICE_FAULT: i32 = crate::GE_DEVICE_FAULT as i32;

/// Take the next `len` bytes of forwarded submissions from `ptr`: 0, or
/// `-EFAULT` for a bad range.
#[unsafe(no_mangle)]
pub extern "C" fn ge_submissions(ptr: u32, len: u32) -> i32 {
    let Some(chunk) = region(ptr, len) else { return EFAULT };
    unsafe { &mut *INTAKE.0.get() }.push(chunk);
    0
}

/// `ge_next`'s answer when no whole record is left.
pub const NO_RECORD: i32 = -1;
/// The room `ge_next` needs: the record's place, then its stream's extents.
pub const NEXT_BYTES: u32 = 16 + KGPU_MAX_EXTENTS * EXTENT_SIZE as u32;

/// Find the next whole submission, which `ge_handle` then takes. Writes to `out_ptr`
/// (`cap` bytes, at least `NEXT_BYTES`) where the record lies in this memory
/// (offset u32, length u32, 8 bytes of padding) and then the extents of its
/// command stream, whose bytes the shell copies out of the group's backing. Returns
/// how many extents, `NO_RECORD`, `-EFAULT` for a bad range, or `-EPROTO` for bytes
/// that are no record.
#[unsafe(no_mangle)]
pub extern "C" fn ge_next(out_ptr: u32, cap: u32) -> i32 {
    if cap < NEXT_BYTES || !inside_allocation(out_ptr, cap) {
        return EFAULT;
    }
    let intake = unsafe { &mut *INTAKE.0.get() };
    let extents = match intake.next() {
        Ok(Some(extents)) => extents,
        Ok(None) => return NO_RECORD,
        Err(_) => return -(Errno::EPROTO as i32),
    };
    let record = intake.record().unwrap_or_default();
    // SAFETY: `inside_allocation` proved `cap` bytes at `out_ptr`, and a decoded
    // record has at most `KGPU_MAX_EXTENTS` extents.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, cap as usize) };
    out[..4].copy_from_slice(&(record.as_ptr() as usize as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(record.len() as u32).to_le_bytes());
    for (slot, extent) in out[16..].chunks_exact_mut(EXTENT_SIZE).zip(&extents) {
        slot[..8].copy_from_slice(&extent.offset.to_le_bytes());
        slot[8..12].copy_from_slice(&extent.len.to_le_bytes());
        slot[12..].fill(0);
    }
    extents.len() as i32
}

/// Handle the submission `ge_next` found, whose stream's bytes the shell put at
/// `stream_ptr`, and write the completions it decided now
/// to `out_ptr` (`out_cap` bytes, at least `HANDLE_COMPLETIONS` of them):
/// first any context the record's owner change faulted (ruling G4), then
/// the record's own, unless it is a submit that ran (its `Retired` comes
/// from `ge_poll`). Returns the bytes written, `-EFAULT` (writing nothing)
/// if there is no such submission, any range is not inside a live allocation, or
/// the completions do not fit `out_cap`, or `GE_DEVICE_FAULT`.
#[unsafe(no_mangle)]
pub extern "C" fn ge_handle(stream_ptr: u32, stream_len: u32, out_ptr: u32, out_cap: u32) -> i32 {
    let need = HANDLE_COMPLETIONS * COMPLETION_SIZE as u32;
    if out_cap < need || !inside_allocation(out_ptr, out_cap) {
        return EFAULT;
    }
    let intake = unsafe { &mut *INTAKE.0.get() };
    let (Some(record), Some(stream)) = (intake.record(), region(stream_ptr, stream_len)) else {
        return EFAULT;
    };
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    let done = executor.handle(record, stream);
    if executor.device_faulted() {
        return DEVICE_FAULT;
    }
    intake.note(&done);
    // SAFETY: `inside_allocation` proved `out_cap` bytes at `out_ptr`.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, out_cap as usize) };
    match crate::encode_completions(out, &done) {
        Some(len) => len as i32,
        // More than the shell gave room for: fail loudly, never drop one.
        None => EFAULT,
    }
}

/// End the pump's batch (`Executor::flush`): 0, or `GE_DEVICE_FAULT`.
#[unsafe(no_mangle)]
pub extern "C" fn ge_flush() -> u32 {
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    executor.flush();
    if executor.device_faulted() { crate::GE_DEVICE_FAULT } else { 0 }
}

/// Write up to `cap / COMPLETION_SIZE` decided completions to `out_ptr`;
/// returns the bytes written, or `-EFAULT` (polling nothing) if the range
/// is not inside a live allocation.
#[unsafe(no_mangle)]
pub extern "C" fn ge_poll(out_ptr: u32, cap: u32) -> i32 {
    // A capacity below one completion polls nothing and names no memory,
    // so no slice is made over a possibly null `out_ptr`.
    if cap < COMPLETION_SIZE as u32 {
        return 0;
    }
    if !inside_allocation(out_ptr, cap) {
        return EFAULT;
    }
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    let done = executor.poll(cap as usize / COMPLETION_SIZE);
    if executor.device_faulted() {
        return DEVICE_FAULT;
    }
    unsafe { &mut *INTAKE.0.get() }.note(&done);
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, done.len() * COMPLETION_SIZE) };
    for (bytes, completion) in out.chunks_exact_mut(COMPLETION_SIZE).zip(&done) {
        if encode_completion(bytes, completion).is_err() {
            return EFAULT;
        }
    }
    out.len() as i32
}

/// One vblank of the shell's clock at `time_us` (`Executor::vblank`,
/// slice 5 Tasks 8a and 8b): the presenter draws at `display_w` x
/// `display_h` (0 x 0: the mode's size) if the screen changed and
/// `sink_ready` is 1. Write its `Vblank` completion to `out_ptr` (`cap`
/// bytes, at least one completion). Returns the bytes written, `-EFAULT`
/// if the range is not inside a live allocation, or `GE_DEVICE_FAULT`
/// (also when the presenter's device work failed).
#[unsafe(no_mangle)]
pub extern "C" fn ge_vblank(time_us: u64, display_w: u32, display_h: u32, sink_ready: u32, out_ptr: u32, cap: u32)
    -> i32 {
    if cap < COMPLETION_SIZE as u32 || !inside_allocation(out_ptr, cap) {
        return EFAULT;
    }
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    if executor.device_faulted() {
        return DEVICE_FAULT;
    }
    let done = executor.vblank(time_us, [display_w, display_h], sink_ready != 0);
    if executor.device_faulted() {
        return DEVICE_FAULT;
    }
    // SAFETY: `inside_allocation` proved `cap` bytes at `out_ptr`.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, COMPLETION_SIZE) };
    match encode_completion(out, &done) {
        Ok(len) => len as i32,
        Err(_) => EFAULT,
    }
}

/// Run the display's clock while the executor needs vblanks (`VblankClock::sync`):
/// when the shell's timer must fire, on the clock of `now` (ms), or -1 while the
/// clock is stopped. `frames`: whether the shell can request display frames. While
/// the clock runs, the shell keeps one requested.
#[unsafe(no_mangle)]
pub extern "C" fn ge_clock(now: f64, frames: u32) -> f64 {
    let wanted = unsafe { &*EXECUTOR.0.get() }.clock_wanted();
    unsafe { &mut *CLOCK.0.get() }.sync(wanted, frames != 0, now).unwrap_or(-1.0)
}

/// The display showed a frame with timestamp `time`: 1 if it is a vblank.
#[unsafe(no_mangle)]
pub extern "C" fn ge_frame(time: f64) -> u32 {
    u32::from(unsafe { &mut *CLOCK.0.get() }.frame(time))
}

/// The shell's timer fired at `now`: 1 if that is a vblank.
#[unsafe(no_mangle)]
pub extern "C" fn ge_timer(now: f64) -> u32 {
    u32::from(unsafe { &mut *CLOCK.0.get() }.timer(now))
}

/// Whether the shell must poll again (`Executor::pending`).
#[unsafe(no_mangle)]
pub extern "C" fn ge_pending() -> u32 {
    unsafe { &*EXECUTOR.0.get() }.pending()
}

/// Read the contents of the device into the shell's snapshot bytes, for a
/// machine checkpoint (`Executor::snapshot`), and write the index of them
/// to `out_ptr` (`cap` bytes). The shell calls it when it has handled every
/// record forwarded to it. Returns the bytes written, `-EFAULT` if the
/// range is not inside a live allocation, `-ENOSPC` if the index does not
/// fit `cap`, or `GE_DEVICE_FAULT`.
#[unsafe(no_mangle)]
pub extern "C" fn ge_snapshot(out_ptr: u32, cap: u32) -> i32 {
    if !inside_allocation(out_ptr, cap) {
        return EFAULT;
    }
    let Some(index) = unsafe { &mut *EXECUTOR.0.get() }.snapshot() else { return DEVICE_FAULT };
    if index.len() > cap as usize {
        return -(Errno::ENOSPC as i32);
    }
    // SAFETY: `inside_allocation` proved `cap` bytes at `out_ptr`.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, index.len()) };
    out.copy_from_slice(&index);
    index.len() as i32
}

/// Take the index of the checkpoint this machine was restored from
/// (`Executor::restore`), `len` bytes at `ptr`, before the first record:
/// 0, `-EFAULT` for a bad range, or `-EINVAL` for bytes that are no index.
#[unsafe(no_mangle)]
pub extern "C" fn ge_restore(ptr: u32, len: u32) -> i32 {
    let Some(index) = region(ptr, len) else { return EFAULT };
    if unsafe { &mut *EXECUTOR.0.get() }.restore(index) { 0 } else { -(Errno::EINVAL as i32) }
}

/// The replay being fed (`ge_replay_feed`), and the last failure's message.
static REPLAYER: Global<Option<crate::replay::Replayer>> = Global(UnsafeCell::new(None));
static REPLAY_MESSAGE: Global<alloc::string::String> = Global(UnsafeCell::new(alloc::string::String::new()));

/// Regression replays (slice 7 J8), test-only. `op` 1 starts capturing
/// what the executor consumes (the shell's `capture_*` imports receive
/// it); 2 names the last frame drawn as a present the capture may be
/// packed at, and keeps capturing; 0 ends the capture there.
#[unsafe(no_mangle)]
pub extern "C" fn ge_capture(op: u32) {
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    match op {
        1 if !executor.capturing() => executor.capture_start(),
        2 => executor.capture_mark(),
        0 => executor.capture_end(),
        _ => {}
    }
}

/// Feed the next `len` bytes of a replay (`crate::replay::Replayer`) to
/// this fresh executor, from `ptr` inside a live allocation: 0 when every
/// whole record has run (feed more), 1 when the presenter drew a recorded
/// frame (the shell takes it, then feeds again, with no bytes if none are
/// left), 2 at the named present, `-EFAULT` for a bad range, or -1 on a
/// failure whose message `ge_replay_message` copies out.
#[unsafe(no_mangle)]
pub extern "C" fn ge_replay_feed(ptr: u32, len: u32) -> i32 {
    let Some(bytes) = region(ptr, len) else { return EFAULT };
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    let replayer = unsafe { &mut *REPLAYER.0.get() }.get_or_insert_with(crate::replay::Replayer::new);
    let message = unsafe { &mut *REPLAY_MESSAGE.0.get() };
    match replayer.feed(executor, bytes) {
        Ok(crate::replay::Step::More) => 0,
        Ok(crate::replay::Step::Frame(_)) => 1,
        Ok(crate::replay::Step::End(_)) => 2,
        Err(fault) => {
            *message = fault.0;
            -1
        }
    }
}

/// The shell has fed every byte of the replay: 2 if it reached its named
/// present, else -1 with the reason for `ge_replay_message`.
#[unsafe(no_mangle)]
pub extern "C" fn ge_replay_finish() -> i32 {
    let replayer = unsafe { &mut *REPLAYER.0.get() }.get_or_insert_with(crate::replay::Replayer::new);
    match replayer.finish() {
        Ok(_) => 2,
        Err(fault) => {
            *unsafe { &mut *REPLAY_MESSAGE.0.get() } = fault.0;
            -1
        }
    }
}

/// Copy the last replay failure's UTF-8 message to `out_ptr` (at most
/// `cap` bytes, inside a live allocation); returns the bytes written.
#[unsafe(no_mangle)]
pub extern "C" fn ge_replay_message(out_ptr: u32, cap: u32) -> i32 {
    let message = unsafe { &*REPLAY_MESSAGE.0.get() };
    let n = message.len().min(cap as usize) as u32;
    if n == 0 {
        return 0;
    }
    if !inside_allocation(out_ptr, n) {
        return EFAULT;
    }
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, n as usize) };
    out.copy_from_slice(&message.as_bytes()[..n as usize]);
    n as i32
}
