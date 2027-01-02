//! Implementation-neutral, playback-only PCM core with virtual channels.
//!
//! OSS `/dev/dsp` is a frontend in `syscalls.rs`. Every open of the device
//! gets its own virtual channel ([`mixer::Voice`]) with its own format,
//! geometry, position and underrun accounting, so each program sees
//! what looks like an exclusive device, as with FreeBSD's vchans. The
//! [`mixer::Mixer`] converts and sums the channels into one fixed device
//! stream, which a single versioned transport exposes. A host that can play
//! sound consumes that stream. Without one the kernel plays it to nowhere at
//! the same speed ([`play_silently`]), so programs run in time either way.
//! Conversion, mixing and every per-program decision stay here.

extern crate alloc;

pub mod mixer;

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, Ordering};

use mixer::{
    DEVICE_CHANNELS, DEVICE_FRAME_BYTES, DEVICE_RATE, LEAD_FLOOR_FRAMES, Mixer, Voice, VoiceFormat,
    VoiceState,
};
use alloc::vec::Vec;
use wasm_posix_shared::device_notice_wire::{KIND_AUDIO_STATE, KIND_COMPUTER_REQUEST};
use wasm_posix_shared::{Errno, pcm};

use crate::wait_queue::MonotonicNs;

const DEFAULT_RATE: u32 = DEVICE_RATE;
const DEFAULT_CHANNELS: u32 = DEVICE_CHANNELS;
const DEFAULT_FORMAT: u32 = pcm::PCM_FORMAT_S16_LE;
/// Default per-stream geometry: four 1 KiB fragments, 21.3 ms of 48 kHz
/// stereo S16.
const DEFAULT_FRAGMENT_BYTES: u32 = 1024;
const DEFAULT_FRAGMENT_COUNT: u32 = 4;
/// The device stream's period, which paces the silent sink: 256 frames.
const DEVICE_FRAGMENT_BYTES: u32 = 1024;
const DEVICE_FRAGMENT_COUNT: u32 = pcm::PCM_TRANSPORT_RING_BYTES / DEVICE_FRAGMENT_BYTES;
const MIN_RATE: u32 = 8_000;
const MAX_RATE: u32 = 192_000;
const MIN_FRAGMENT_EXP: u32 = 4;
const MAX_FRAGMENT_EXP: u32 = 16;
const PCM_WAKE_BASE: u32 = 0x2000_0000;

/// Backing of one logical PCM open file description. Forked process OFD
/// copies refer to the same backing table entry; `dup` aliases the local
/// OFD. The audio itself lives in the mixer voice, which can outlive this
/// backing as an orphaned tail.
#[derive(Debug)]
pub struct PcmStream {
    voice: usize,
    nonblock: bool,
    optr_played_base: u64,
    last_optr_blocks: u64,
}

/// Implementation-neutral output-buffer availability returned to frontends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmOutputSpace {
    pub available_fragments: u32,
    pub total_fragments: u32,
    pub fragment_bytes: u32,
    pub available_bytes: u32,
}

/// Implementation-neutral audio-clock playback position returned to frontends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmPosition {
    pub played_bytes: u64,
    pub completed_fragments: u32,
    pub ring_offset: u32,
}

#[repr(C)]
struct AtomicPcmControl {
    magic: AtomicU32,
    version: AtomicU32,
    header_bytes: AtomicU32,
    physical_capacity_bytes: AtomicU32,
    active_capacity_bytes: AtomicU32,
    format: AtomicU32,
    rate: AtomicU32,
    channels: AtomicU32,
    frame_bytes: AtomicU32,
    fragment_bytes: AtomicU32,
    fragment_count: AtomicU32,
    state: AtomicU32,
    generation: AtomicU32,
    flags: AtomicU32,
    transport_mode: AtomicU32,
    producer_seq: AtomicU32,
    producer_lo: AtomicU32,
    producer_hi: AtomicU32,
    consumer_seq: AtomicU32,
    consumer_lo: AtomicU32,
    consumer_hi: AtomicU32,
    discard_seq: AtomicU32,
    discard_lo: AtomicU32,
    discard_hi: AtomicU32,
    underruns: AtomicU32,
    wake_seq: AtomicU32,
    reserved: [AtomicU32; 6],
}

impl AtomicPcmControl {
    const fn new() -> Self {
        Self {
            magic: AtomicU32::new(pcm::PCM_TRANSPORT_MAGIC),
            version: AtomicU32::new(pcm::PCM_TRANSPORT_VERSION),
            header_bytes: AtomicU32::new(pcm::PCM_TRANSPORT_HEADER_BYTES),
            physical_capacity_bytes: AtomicU32::new(pcm::PCM_TRANSPORT_RING_BYTES),
            active_capacity_bytes: AtomicU32::new(pcm::PCM_TRANSPORT_RING_BYTES),
            format: AtomicU32::new(DEFAULT_FORMAT),
            rate: AtomicU32::new(DEFAULT_RATE),
            channels: AtomicU32::new(DEFAULT_CHANNELS),
            frame_bytes: AtomicU32::new(DEVICE_FRAME_BYTES),
            fragment_bytes: AtomicU32::new(DEVICE_FRAGMENT_BYTES),
            fragment_count: AtomicU32::new(DEVICE_FRAGMENT_COUNT),
            state: AtomicU32::new(pcm::PCM_STATE_CLOSED),
            generation: AtomicU32::new(0),
            flags: AtomicU32::new(0),
            transport_mode: AtomicU32::new(pcm::PCM_TRANSPORT_UNCLAIMED),
            producer_seq: AtomicU32::new(0),
            producer_lo: AtomicU32::new(0),
            producer_hi: AtomicU32::new(0),
            consumer_seq: AtomicU32::new(0),
            consumer_lo: AtomicU32::new(0),
            consumer_hi: AtomicU32::new(0),
            discard_seq: AtomicU32::new(0),
            discard_lo: AtomicU32::new(0),
            discard_hi: AtomicU32::new(0),
            underruns: AtomicU32::new(0),
            wake_seq: AtomicU32::new(0),
            reserved: [const { AtomicU32::new(0) }; 6],
        }
    }
}

#[repr(C, align(64))]
struct SharedTransport {
    control: AtomicPcmControl,
    ring: UnsafeCell<[u8; pcm::PCM_TRANSPORT_RING_BYTES as usize]>,
}

// SAFETY: ring bytes have one kernel producer and one host audio-clock
// consumer. Release/acquire publication of the cursors synchronizes access.
unsafe impl Sync for SharedTransport {}

static TRANSPORT: SharedTransport = SharedTransport {
    control: AtomicPcmControl::new(),
    ring: UnsafeCell::new([0; pcm::PCM_TRANSPORT_RING_BYTES as usize]),
};

struct KernelCursor(UnsafeCell<u64>);
// SAFETY: the kernel runs on one thread; only kernel entries touch this.
unsafe impl Sync for KernelCursor {}
static LAST_RECONCILED_CONSUMER: KernelCursor = KernelCursor(UnsafeCell::new(0));

fn read_cursor(seq: &AtomicU32, lo: &AtomicU32, hi: &AtomicU32) -> u64 {
    loop {
        let before = seq.load(Ordering::Acquire);
        if before & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        let low = lo.load(Ordering::Relaxed);
        let high = hi.load(Ordering::Relaxed);
        let after = seq.load(Ordering::Acquire);
        if before == after {
            return ((high as u64) << 32) | low as u64;
        }
    }
}

fn write_cursor(seq: &AtomicU32, lo: &AtomicU32, hi: &AtomicU32, value: u64) {
    seq.fetch_add(1, Ordering::AcqRel);
    lo.store(value as u32, Ordering::Relaxed);
    hi.store((value >> 32) as u32, Ordering::Relaxed);
    seq.fetch_add(1, Ordering::Release);
}

fn producer() -> u64 {
    let c = &TRANSPORT.control;
    read_cursor(&c.producer_seq, &c.producer_lo, &c.producer_hi)
}

fn consumer() -> u64 {
    let c = &TRANSPORT.control;
    read_cursor(&c.consumer_seq, &c.consumer_lo, &c.consumer_hi)
}

fn discard() -> u64 {
    let c = &TRANSPORT.control;
    read_cursor(&c.discard_seq, &c.discard_lo, &c.discard_hi)
}

fn effective_consumer() -> u64 {
    consumer().max(discard()).min(producer())
}

fn queued_bytes() -> u64 {
    producer().saturating_sub(effective_consumer())
}

fn publish_producer(value: u64) {
    let c = &TRANSPORT.control;
    write_cursor(&c.producer_seq, &c.producer_lo, &c.producer_hi, value);
}

fn publish_consumer(value: u64) {
    let c = &TRANSPORT.control;
    write_cursor(&c.consumer_seq, &c.consumer_lo, &c.consumer_hi, value);
}

fn publish_discard(value: u64) {
    let c = &TRANSPORT.control;
    write_cursor(&c.discard_seq, &c.discard_lo, &c.discard_hi, value);
}


// ---------------------------------------------------------------------------
// Mixer state
// ---------------------------------------------------------------------------

static MIXER: spin::Mutex<Option<Mixer>> = spin::Mutex::new(None);

fn with_mixer<R>(f: impl FnOnce(&mut Mixer) -> R) -> R {
    let mut guard = MIXER.lock();
    f(guard.get_or_insert_with(Mixer::new))
}

fn fatal() -> bool {
    TRANSPORT.control.flags.load(Ordering::Acquire) & pcm::PCM_FLAG_FATAL_ERROR != 0
}

/// Audio-clock position of the device stream, in device frames.
fn clock() -> u64 {
    effective_consumer() / u64::from(DEVICE_FRAME_BYTES)
}

pub fn stream_handle(idx: usize) -> i64 {
    -(idx as i64) - 1
}

pub fn stream_index(handle: i64) -> Result<usize, Errno> {
    if handle >= 0 {
        return Err(Errno::EBADF);
    }
    usize::try_from(-(handle + 1)).map_err(|_| Errno::EBADF)
}

fn wake_token(idx: usize) -> u32 {
    PCM_WAKE_BASE.saturating_add(idx as u32)
}

pub fn wake_token_for_handle(handle: i64) -> Result<u32, Errno> {
    Ok(wake_token(stream_index(handle)?))
}

fn with_stream<R>(handle: i64, f: impl FnOnce(&mut PcmStream) -> R) -> Result<R, Errno> {
    let idx = stream_index(handle)?;
    crate::descriptor_backing::with_pcm_streams(|table| table.get_mut(idx).map(f).ok_or(Errno::EBADF))
}

fn with_voice<R>(handle: i64, f: impl FnOnce(&mut Voice) -> R) -> Result<R, Errno> {
    let voice = with_stream(handle, |stream| stream.voice)?;
    with_mixer(|mixer| mixer.voice_mut(voice).map(f).ok_or(Errno::EBADF))
}

// ---------------------------------------------------------------------------
// Device transport publication
// ---------------------------------------------------------------------------

fn configure_transport() {
    let c = &TRANSPORT.control;
    c.active_capacity_bytes.store(pcm::PCM_TRANSPORT_RING_BYTES, Ordering::Release);
    c.format.store(pcm::PCM_FORMAT_S16_LE, Ordering::Release);
    c.rate.store(DEVICE_RATE, Ordering::Release);
    c.channels.store(DEVICE_CHANNELS, Ordering::Release);
    c.frame_bytes.store(DEVICE_FRAME_BYTES, Ordering::Release);
    c.fragment_bytes.store(DEVICE_FRAGMENT_BYTES, Ordering::Release);
    c.fragment_count.store(DEVICE_FRAGMENT_COUNT, Ordering::Release);
}

/// Publish the device configuration as one host-observable generation. The
/// configuring bit closes the interval in which the individual atomic fields
/// would otherwise form a torn snapshot for a concurrent host audio clock.
fn publish_configuration() {
    let c = &TRANSPORT.control;
    c.flags.fetch_or(pcm::PCM_FLAG_CONFIGURING, Ordering::AcqRel);
    configure_transport();
    c.generation.fetch_add(1, Ordering::AcqRel);
    c.flags.fetch_and(
        !(pcm::PCM_FLAG_CONFIGURING | pcm::PCM_FLAG_UNDERRUN_ACTIVE),
        Ordering::Release,
    );
}

fn clear_underrun_episode() {
    TRANSPORT.control.flags.fetch_and(!pcm::PCM_FLAG_UNDERRUN_ACTIVE, Ordering::AcqRel);
}

fn note_underrun_episode() {
    let was_active = TRANSPORT
        .control
        .flags
        .fetch_or(pcm::PCM_FLAG_UNDERRUN_ACTIVE, Ordering::AcqRel)
        & pcm::PCM_FLAG_UNDERRUN_ACTIVE
        != 0;
    if !was_active {
        TRANSPORT.control.underruns.fetch_add(1, Ordering::AcqRel);
    }
}

/// Whether something that a program wrote has yet to be played.
fn is_to_be_heard(mixer: &Mixer) -> bool {
    queued_bytes() != 0 || mixer.voices().any(|(_, v)| v.state != VoiceState::Stopped && !v.fully_mixed())
}

/// A request that waits until all sound has been played, or for its time to
/// be up: a page's audio clock can stand still.
struct EndWaiter {
    request: u32,
    deadline: MonotonicNs,
}

impl EndWaiter {
    fn tell(&self) {
        crate::device_notice::push_once(KIND_COMPUTER_REQUEST, self.request);
    }
}

static END_WAITERS: spin::Mutex<Vec<EndWaiter>> = spin::Mutex::new(Vec::new());

fn with_end_waiters<R>(f: impl FnOnce(&mut Vec<EndWaiter>) -> R) -> R {
    f(&mut END_WAITERS.lock())
}

/// `Ok` once all sound has been played, and `ETIMEDOUT` if it has not after
/// `timeout_ms` from the first call. `EAGAIN` says that `request` waits: a
/// notice says when to ask again.
pub fn await_end(request: u32, now: MonotonicNs, timeout_ms: u32) -> Result<(), Errno> {
    if !with_mixer(|mixer| is_to_be_heard(mixer)) {
        return Ok(());
    }
    with_end_waiters(|waiters| {
        if let Some(waiter) = waiters.iter().find(|waiter| waiter.request == request) {
            return Err(if waiter.deadline <= now { Errno::ETIMEDOUT } else { Errno::EAGAIN });
        }
        waiters.push(EndWaiter { request, deadline: now.saturating_add(i64::from(timeout_ms) * 1_000_000) });
        crate::wakeup::push_timer_deadline_changed();
        Err(Errno::EAGAIN)
    })
}

/// `request` waits no more.
pub fn forget_end(request: u32) {
    with_end_waiters(|waiters| waiters.retain(|waiter| waiter.request != request));
}

/// The device state the hosts see. The device is running while any voice is
/// running, so a device underrun means every running voice was late (or the
/// mixer was). Tails of drained or orphaned voices play as `DRAINING`.
fn publish_device_state(mixer: &Mixer) {
    let running = mixer.voices().any(|(_, v)| v.state == VoiceState::Running);
    let pending = is_to_be_heard(mixer);
    if !pending {
        with_end_waiters(|waiters| waiters.iter().for_each(EndWaiter::tell));
    }
    let state = if running {
        pcm::PCM_STATE_RUNNING
    } else if pending {
        pcm::PCM_STATE_DRAINING
    } else if !mixer.is_empty() {
        pcm::PCM_STATE_STOPPED
    } else {
        pcm::PCM_STATE_CLOSED
    };
    if state != pcm::PCM_STATE_RUNNING {
        clear_underrun_episode();
    }
    if TRANSPORT.control.state.swap(state, Ordering::AcqRel) != state {
        crate::device_notice::push(KIND_AUDIO_STATE, 0, state as i32);
        if !matches!(state, pcm::PCM_STATE_RUNNING | pcm::PCM_STATE_DRAINING) {
            *silent_clock() = None;
        } else if silent_clock().is_none() && is_silent() {
            crate::wakeup::push_timer_deadline_changed();
        }
    }
}

/// Mix into the device ring up to the mixer's target, keeping at least
/// `floor` frames ahead of the audio clock while a voice is running.
fn run_mixer(mixer: &mut Mixer, floor: u64) {
    if fatal() {
        return;
    }
    let capacity = u64::from(TRANSPORT.control.active_capacity_bytes.load(Ordering::Acquire));
    let frame = u64::from(DEVICE_FRAME_BYTES);
    let start = producer();
    let report = mixer.mix(clock(), start / frame, capacity / frame, floor, &mut |position, samples| {
        // SAFETY: the kernel is the ring's only producer and the host only
        // reads bytes below the published producer cursor.
        let ring = unsafe { &mut *TRANSPORT.ring.get() };
        let mut at = (position * frame % capacity) as usize;
        for sample in samples {
            let bytes = sample.to_le_bytes();
            ring[at] = bytes[0];
            ring[at + 1] = bytes[1];
            at = (at + 2) % capacity as usize;
        }
    });
    if report.frames != 0 {
        publish_producer(start + report.frames * frame);
    }
    release_finished_orphans(mixer);
    publish_device_state(mixer);
}

/// An orphan whose tail is entirely in the device ring no longer needs a
/// voice: no descriptor can observe its position, and the device plays the
/// tail. Releasing it here keeps orphans from holding channels while the
/// audio clock is stopped.
fn release_finished_orphans(mixer: &mut Mixer) {
    let fatal = fatal();
    for idx in 0..mixer::MAX_VOICES {
        let finished = mixer.voice(idx).is_some_and(|v| {
            v.owner.is_none() && (fatal || v.state == VoiceState::Stopped || v.fully_mixed())
        });
        if finished {
            mixer.retire_orphan(idx);
        }
    }
}

// ---------------------------------------------------------------------------
// Open, close and lifecycle
// ---------------------------------------------------------------------------

/// Open a new virtual playback channel. Fails with `EBUSY` when every one of
/// the [`mixer::MAX_VOICES`] channels belongs to an open descriptor.
pub fn open_stream() -> Result<i64, Errno> {
    let fmt = VoiceFormat { format: DEFAULT_FORMAT, rate: DEFAULT_RATE, channels: DEFAULT_CHANNELS };
    let voice = with_mixer(|mixer| mixer.allocate(fmt, DEFAULT_FRAGMENT_BYTES, DEFAULT_FRAGMENT_COUNT))
        .ok_or(Errno::EBUSY)?;
    let stream = PcmStream { voice, nonblock: false, optr_played_base: 0, last_optr_blocks: 0 };
    let idx = match crate::descriptor_backing::with_pcm_streams(|table| table.try_alloc(stream)) {
        Ok(idx) => idx,
        Err(error) => {
            with_mixer(|mixer| {
                mixer.free(voice);
                publish_device_state(mixer);
            });
            return Err(error);
        }
    };
    with_mixer(|mixer| {
        if let Some(v) = mixer.voice_mut(voice) {
            v.owner = Some(idx);
        }
        // The device stream is continuous across opens. Its configuration is
        // published only when the device is idle, so another program's
        // playback never sees a generation fence.
        if TRANSPORT.control.state.load(Ordering::Acquire) == pcm::PCM_STATE_CLOSED {
            publish_configuration();
        }
        publish_device_state(mixer);
    });
    Ok(stream_handle(idx))
}

pub fn rollback_open(handle: i64) {
    let Ok(idx) = stream_index(handle) else { return };
    let voice = crate::descriptor_backing::with_pcm_streams(|table| {
        let voice = table.get(idx).map(|s| s.voice);
        table.release(idx);
        voice
    });
    if let Some(voice) = voice {
        with_mixer(|mixer| {
            mixer.free(voice);
            publish_device_state(mixer);
        });
    }
}

/// Called after the final cross-process OFD reference disappears. A queued
/// tail becomes an orphan that keeps playing; it never holds the device, and
/// the voice is released as soon as the tail has been mixed.
pub fn on_last_ofd_released(idx: usize) {
    with_mixer(|mixer| {
        let Some(voice) = mixer.find_owner(idx) else { return };
        let v = mixer.voice_mut(voice).expect("owned voice");
        v.owner = None;
        if fatal() {
            // An unplayable tail: drop it rather than leave it queued.
            publish_discard(producer());
        }
        if !fatal() && v.state != VoiceState::Stopped {
            v.pad_terminal_frame();
            v.state = VoiceState::Draining;
        }
        run_mixer(mixer, LEAD_FLOOR_FRAMES);
        release_finished_orphans(mixer);
        publish_device_state(mixer);
    });
}

fn ensure_configurable(v: &Voice) -> Result<(), Errno> {
    match v.state {
        VoiceState::Running | VoiceState::Draining => Err(Errno::EBUSY),
        VoiceState::Stopped => Ok(()),
    }
}

fn reconfigure(handle: i64, apply: impl FnOnce(&mut VoiceFormat)) -> Result<VoiceFormat, Errno> {
    with_voice(handle, |v| {
        ensure_configurable(v)?;
        let mut fmt = v.fmt;
        apply(&mut fmt);
        if fmt != v.fmt {
            v.configure(fmt);
        }
        Ok(v.fmt)
    })?
}

pub fn set_rate(handle: i64, requested: u32) -> Result<u32, Errno> {
    if requested == 0 {
        return with_voice(handle, |v| v.fmt.rate);
    }
    reconfigure(handle, |fmt| fmt.rate = requested.clamp(MIN_RATE, MAX_RATE)).map(|f| f.rate)
}

pub fn set_channels(handle: i64, requested: u32) -> Result<u32, Errno> {
    if requested == 0 {
        return with_voice(handle, |v| v.fmt.channels);
    }
    reconfigure(handle, |fmt| fmt.channels = if requested == 1 { 1 } else { 2 }).map(|f| f.channels)
}

pub fn set_format(handle: i64, requested: u32) -> Result<u32, Errno> {
    if requested == pcm::PCM_FORMAT_UNKNOWN {
        return with_voice(handle, |v| v.fmt.format);
    }
    if !matches!(requested, pcm::PCM_FORMAT_U8 | pcm::PCM_FORMAT_S16_LE | pcm::PCM_FORMAT_S16_BE) {
        return Err(Errno::EINVAL);
    }
    reconfigure(handle, |fmt| fmt.format = requested).map(|f| f.format)
}

pub fn set_fragment(handle: i64, encoded: u32) -> Result<u32, Errno> {
    let consumer = clock();
    let (result, played) = with_voice(handle, |v| {
        ensure_configurable(v)?;
        let exp = (encoded & 0xffff).clamp(MIN_FRAGMENT_EXP, MAX_FRAGMENT_EXP);
        let fragment_bytes = 1u32 << exp;
        let requested_count = encoded >> 16;
        let max_count = (pcm::PCM_TRANSPORT_RING_BYTES / fragment_bytes).max(1);
        let fragment_count = if requested_count == 0 {
            max_count
        } else {
            requested_count.clamp(max_count.min(2), max_count)
        };
        v.set_geometry(fragment_bytes, fragment_count);
        Ok(((fragment_count << 16) | exp, v.played_bytes(consumer)))
    })??;
    with_stream(handle, |stream| {
        let fragment_bytes = 1u64 << (result & 0xffff);
        stream.last_optr_blocks = played.saturating_sub(stream.optr_played_base) / fragment_bytes;
    })?;
    Ok(result)
}

pub fn config(handle: i64) -> Result<(u32, u32, u32), Errno> {
    with_voice(handle, |v| (v.fmt.format, v.fmt.rate, v.fmt.channels))
}

pub fn geometry(handle: i64) -> Result<(u32, u32), Errno> {
    with_voice(handle, |v| (v.fragment_bytes, v.fragment_count))
}

pub fn set_nonblock(handle: i64, enabled: bool) -> Result<(), Errno> {
    with_stream(handle, |stream| stream.nonblock = enabled)
}

pub fn is_nonblock(handle: i64) -> Result<bool, Errno> {
    with_stream(handle, |stream| stream.nonblock)
}

/// Per-stream readiness history for edge-triggered polling: the stream's
/// played position and its reset/drain generation, plus the device's fatal
/// latch. Another stream's playback does not make this one ready.
pub fn readiness_generation(handle: i64) -> (u64, u32) {
    let consumer = clock();
    let fatal = u32::from(fatal());
    with_voice(handle, |v| (v.played_bytes(consumer), v.generation.wrapping_mul(2) | fatal))
        .unwrap_or((0, fatal))
}

pub fn has_fatal_error(handle: i64) -> Result<bool, Errno> {
    with_stream(handle, |_| fatal())
}

// ---------------------------------------------------------------------------
// Data path
// ---------------------------------------------------------------------------

pub fn write(handle: i64, data: &[u8], nonblock: bool) -> Result<usize, Errno> {
    if data.is_empty() {
        return Ok(0);
    }
    let voice = with_stream(handle, |stream| stream.voice)?;
    with_mixer(|mixer| {
        if fatal() {
            return Err(Errno::EIO);
        }
        let consumer = clock();
        let v = mixer.voice_mut(voice).ok_or(Errno::EBADF)?;
        let capacity = v.capacity() as usize;
        let free = v.free_bytes(consumer) as usize;
        if free == 0 {
            return Err(Errno::EAGAIN);
        }
        if !nonblock && data.len() <= capacity && free < data.len() {
            // A queued partial frame cannot be consumed by the audio clock.
            // Permit a short write when it completes that frame; insisting on
            // room for the entire request here would deadlock both sides.
            let frame = v.fmt.frame_bytes().max(1) as usize;
            let remainder = (v.ring().queued() % frame as u64) as usize;
            if remainder == 0 || free < frame - remainder {
                return Err(Errno::EAGAIN);
            }
        }
        let n = v.write(&data[..data.len().min(free)]);
        if n == 0 {
            return Err(Errno::EAGAIN);
        }
        run_mixer(mixer, LEAD_FLOOR_FRAMES);
        Ok(n)
    })
}

pub fn poll_writable(handle: i64) -> Result<bool, Errno> {
    if fatal() {
        with_stream(handle, |_| ())?;
        return Err(Errno::EIO);
    }
    let consumer = clock();
    with_voice(handle, |v| v.free_bytes(consumer) >= u64::from(v.fragment_bytes))
}

pub fn output_space(handle: i64) -> Result<PcmOutputSpace, Errno> {
    if fatal() {
        with_stream(handle, |_| ())?;
        return Err(Errno::EIO);
    }
    let consumer = clock();
    with_voice(handle, |v| {
        let free = v.free_bytes(consumer);
        PcmOutputSpace {
            available_fragments: (free / u64::from(v.fragment_bytes)) as u32,
            total_fragments: v.fragment_count,
            fragment_bytes: v.fragment_bytes,
            available_bytes: free as u32,
        }
    })
}

pub fn output_delay(handle: i64) -> Result<i32, Errno> {
    let consumer = clock();
    with_voice(handle, |v| v.delay_bytes(consumer).min(i32::MAX as u64) as i32)
}

pub fn output_pointer(handle: i64) -> Result<PcmPosition, Errno> {
    with_stream(handle, |_| ())?;
    // GETOPTR observes the audio clock, so first account for a consumer
    // publication that has not yet passed through the syscall path.
    reconcile();
    let consumer = clock();
    let (played, fragment_bytes, capacity) =
        with_voice(handle, |v| (v.played_bytes(consumer), v.fragment_bytes, v.capacity()))?;
    with_stream(handle, |stream| {
        let played = played.saturating_sub(stream.optr_played_base);
        let blocks = played / u64::from(fragment_bytes);
        let delta = blocks.saturating_sub(stream.last_optr_blocks);
        stream.last_optr_blocks = blocks;
        PcmPosition {
            played_bytes: played,
            completed_fragments: delta.min(u64::from(u32::MAX)) as u32,
            ring_offset: (played % u64::from(capacity)) as u32,
        }
    })
}

pub fn post(handle: i64) -> Result<(), Errno> {
    let voice = with_stream(handle, |stream| stream.voice)?;
    if fatal() {
        return Err(Errno::EIO);
    }
    with_mixer(|mixer| {
        if let Some(v) = mixer.voice_mut(voice) {
            v.state = VoiceState::Running;
        }
        run_mixer(mixer, LEAD_FLOOR_FRAMES);
    });
    Ok(())
}

/// Wait (`EAGAIN`, and look again) until every byte this stream wrote has been
/// played. Other streams keep playing and do not delay it.
fn drain(handle: i64, stop_when_drained: bool) -> Result<(), Errno> {
    let voice = with_stream(handle, |stream| stream.voice)?;
    reconcile();
    with_mixer(|mixer| {
        let consumer = clock();
        let v = mixer.voice_mut(voice).ok_or(Errno::EBADF)?;
        v.pad_terminal_frame();
        if v.drained(consumer) {
            if stop_when_drained {
                v.stop_after_drain();
            }
            publish_device_state(mixer);
            Ok(())
        } else {
            v.state = VoiceState::Draining;
            run_mixer(mixer, LEAD_FLOOR_FRAMES);
            Err(Errno::EAGAIN)
        }
    })
}

pub fn sync(handle: i64) -> Result<(), Errno> {
    with_stream(handle, |_| ())?;
    if fatal() {
        return Err(Errno::EIO);
    }
    drain(handle, true)
}

pub fn reset_stream(handle: i64) -> Result<(), Errno> {
    let voice = with_stream(handle, |stream| stream.voice)?;
    // Account for a shared-clock consumer update before the reset changes
    // what is queued; otherwise RESET could erase played position.
    reconcile();
    let played = with_mixer(|mixer| {
        let consumer = clock();
        let alone = !mixer.others_audible(voice, consumer);
        let v = mixer.voice_mut(voice).ok_or(Errno::EBADF)?;
        v.reset();
        let played = v.played_bytes(consumer);
        if alone && queued_bytes() != 0 {
            // Nobody else is in the device queue: drop this stream's mixed
            // tail too, exactly as an exclusive device would. With other
            // streams playing, the already-mixed part (bounded by the
            // shortest running stream's queue) still plays. An empty queue
            // has nothing to discard, so the host sees no new generation.
            publish_discard(producer());
            TRANSPORT.control.generation.fetch_add(1, Ordering::AcqRel);
        }
        publish_device_state(mixer);
        Ok::<_, Errno>(played)
    })?;
    reconcile();
    with_stream(handle, |stream| {
        stream.optr_played_base = played;
        stream.last_optr_blocks = 0;
    })
}

/// Explicit final close drains before fd/OFD removal. The close waits on this
/// `EAGAIN`, which leaves the descriptor valid.
pub fn preflight_close(handle: i64) -> Result<(), Errno> {
    let idx = stream_index(handle)?;
    let last = crate::descriptor_backing::with_pcm_streams(|table| table.ref_count(idx) == Some(1));
    if !last {
        return Ok(());
    }
    if fatal() {
        with_voice(handle, Voice::reset)?;
        return Err(Errno::EIO);
    }
    drain(handle, false)
}

/// A stream may have room now, or has failed. Its own waiters listen to its
/// token. An epoll that watches it does not know that token.
fn note_changed(owner: usize) {
    crate::wakeup::push(wake_token(owner), crate::wakeup::WAKE_WRITABLE);
    crate::wait_park::note_readiness();
}

/// Account audio-clock progress: update every stream's played position,
/// wake the descriptors whose state changed, and advance the mix.
pub fn reconcile() -> i32 {
    reconcile_and(true)
}

fn reconcile_and(mix: bool) -> i32 {
    let now = effective_consumer();
    let previous = unsafe { &mut *LAST_RECONCILED_CONSUMER.0.get() };
    let advanced = now > *previous;
    *previous = (*previous).max(now);
    with_mixer(|mixer| {
        // The tail of a program that has ended belongs to no voice, so the
        // state changes after the last voice has gone.
        if mixer.is_empty() && TRANSPORT.control.state.load(Ordering::Acquire) == pcm::PCM_STATE_CLOSED {
            return;
        }
        let changed = mixer.observe_clock(clock());
        if mix {
            run_mixer(mixer, LEAD_FLOOR_FRAMES);
        } else {
            release_finished_orphans(mixer);
            publish_device_state(mixer);
        }
        for (i, v) in mixer.voices() {
            if changed & (1 << i) != 0 || (advanced && v.state == VoiceState::Draining) {
                if let Some(owner) = v.owner {
                    note_changed(owner);
                }
            }
        }
        if fatal() {
            // A failed sink can never play queued audio. Wake every stream so
            // blocked writers and drains observe EIO.
            for (_, v) in mixer.voices() {
                if let Some(owner) = v.owner {
                    note_changed(owner);
                }
            }
            publish_discard(producer());
            publish_device_state(mixer);
        }
    });
    if advanced { 1 } else { 0 }
}

// ---------------------------------------------------------------------------
// Audio clocks
// ---------------------------------------------------------------------------

pub fn claim_transport(mode: u32) -> Result<(), Errno> {
    if !matches!(mode, pcm::PCM_TRANSPORT_SILENT | pcm::PCM_TRANSPORT_SHARED_CLOCK) {
        return Err(Errno::EINVAL);
    }
    let slot = &TRANSPORT.control.transport_mode;
    loop {
        let current = slot.load(Ordering::Acquire);
        if current == mode {
            return Ok(());
        }
        if current != pcm::PCM_TRANSPORT_UNCLAIMED {
            return Err(Errno::EBUSY);
        }
        if slot.compare_exchange(current, mode, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return Ok(());
        }
    }
}

/// Like a sound card interrupt: mix at least the frames the clock is about
/// to take, so a clock that asks for more than the standing lead is not
/// starved by mixer cadence.
fn premix(frames: u64) {
    with_mixer(|mixer| {
        if !mixer.is_empty() {
            mixer.observe_clock(clock());
            run_mixer(mixer, frames.max(LEAD_FLOOR_FRAMES));
        }
    });
}

fn is_silent() -> bool {
    TRANSPORT.control.transport_mode.load(Ordering::Acquire) == pcm::PCM_TRANSPORT_SILENT
}

/// When the silent sink began to play, and how many frames it has since.
type SilentClock = Option<(MonotonicNs, u64)>;

struct GlobalSilentClock(UnsafeCell<SilentClock>);
// SAFETY: the kernel is entered by one caller at a time.
unsafe impl Sync for GlobalSilentClock {}
static SILENT_CLOCK: GlobalSilentClock = GlobalSilentClock(UnsafeCell::new(None));

fn silent_clock() -> &'static mut SilentClock {
    // SAFETY: see `GlobalSilentClock`.
    unsafe { &mut *SILENT_CLOCK.0.get() }
}

/// When [`expire`] has something to do. An idle computer sleeps.
pub fn next_deadline() -> Option<MonotonicNs> {
    let end = with_end_waiters(|waiters| waiters.iter().map(|waiter| waiter.deadline).min());
    next_silent_period().into_iter().chain(end).min()
}

pub fn expire(now: MonotonicNs) {
    play_silently(now);
    with_end_waiters(|waiters| waiters.iter().filter(|waiter| waiter.deadline <= now).for_each(EndWaiter::tell));
}

/// When the silent sink takes its next period, while the device plays.
fn next_silent_period() -> Option<MonotonicNs> {
    let state = TRANSPORT.control.state.load(Ordering::Acquire);
    if !is_silent() || !matches!(state, pcm::PCM_STATE_RUNNING | pcm::PCM_STATE_DRAINING) {
        return None;
    }
    Some(silent_clock().map_or(0, |(since, played)| {
        let period = played + u64::from(DEVICE_FRAGMENT_BYTES / DEVICE_FRAME_BYTES);
        since + (u128::from(period) * 1_000_000_000 / u128::from(DEVICE_RATE)) as MonotonicNs
    }))
}

/// Play to nowhere what a sound card would have played by `now`, once a period
/// is due. Counting from the start keeps the rate exact however late a host's
/// timer is.
fn play_silently(now: MonotonicNs) {
    if next_silent_period().is_none_or(|due| now < due) {
        return;
    }
    let (since, played) = silent_clock().get_or_insert((now, 0));
    let total = ((now - *since) as u128 * u128::from(DEVICE_RATE) / 1_000_000_000) as u64;
    let frames = total - *played;
    *played = total;
    if frames != 0 {
        clock_update(u32::try_from(frames).unwrap_or(u32::MAX));
        // What this wakes may be drained nowhere else.
        crate::wakeup::push_timer_expired();
    }
}

fn clock_update(requested_frames: u32) -> u32 {
    premix(u64::from(requested_frames));
    let frame = u64::from(DEVICE_FRAME_BYTES);
    let available_frames = queued_bytes() / frame;
    let consumed_frames = available_frames.min(u64::from(requested_frames));
    let state = TRANSPORT.control.state.load(Ordering::Acquire);
    if consumed_frames != 0 || state != pcm::PCM_STATE_RUNNING {
        clear_underrun_episode();
    }
    if requested_frames != 0
        && consumed_frames < u64::from(requested_frames)
        && state == pcm::PCM_STATE_RUNNING
    {
        note_underrun_episode();
    }
    if consumed_frames != 0 {
        publish_consumer(effective_consumer() + consumed_frames * frame);
    }
    // The next update mixes ahead again.
    reconcile_and(false);
    consumed_frames as u32
}

/// Play as many device frames as fit `out` and return their bytes in it.
#[cfg(test)]
pub fn drain_into(out: &mut [u8]) -> usize {
    let frame = DEVICE_FRAME_BYTES as usize;
    premix((out.len() / frame) as u64);
    let capacity = TRANSPORT.control.active_capacity_bytes.load(Ordering::Acquire).max(1) as usize;
    let available = queued_bytes().min(capacity as u64) as usize;
    let n = out.len().min(available) / frame * frame;
    if n == 0 {
        return 0;
    }
    let before = effective_consumer();
    let start = (before % capacity as u64) as usize;
    let first = n.min(capacity - start);
    unsafe {
        let ring = (*TRANSPORT.ring.get()).as_ptr();
        core::ptr::copy_nonoverlapping(ring.add(start), out.as_mut_ptr(), first);
        if first < n {
            core::ptr::copy_nonoverlapping(ring, out.as_mut_ptr().add(first), n - first);
        }
    }
    publish_consumer(before + n as u64);
    reconcile();
    n
}

/// Mixed device bytes queued ahead of the audio clock.
#[cfg(test)]
pub fn pending_bytes() -> usize {
    queued_bytes() as usize
}

pub fn transport_ptr() -> *const u8 {
    core::ptr::addr_of!(TRANSPORT).cast()
}

pub const fn transport_len() -> u32 {
    pcm::PCM_TRANSPORT_BYTES
}

#[cfg(test)]
pub static TEST_AUDIO_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub fn reset_for_test() {
    *MIXER.lock() = None;
    crate::descriptor_backing::with_pcm_streams(|table| {
        for idx in 0..64 {
            while table.ref_count(idx).is_some() {
                if table.release(idx) {
                    break;
                }
            }
        }
    });
    let c = &TRANSPORT.control;
    c.state.store(pcm::PCM_STATE_CLOSED, Ordering::Release);
    c.transport_mode.store(pcm::PCM_TRANSPORT_UNCLAIMED, Ordering::Release);
    c.flags.store(0, Ordering::Release);
    c.underruns.store(0, Ordering::Release);
    publish_producer(0);
    publish_consumer(0);
    publish_discard(0);
    unsafe { *LAST_RECONCILED_CONSUMER.0.get() = 0 };
    *silent_clock() = None;
    let _ = crate::device_notice::take(usize::MAX);
}

#[cfg(test)]
pub fn mark_fatal_error_for_test() {
    TRANSPORT.control.flags.fetch_or(pcm::PCM_FLAG_FATAL_ERROR, Ordering::AcqRel);
}

/// Streams still owned by an open file description (orphaned tails excluded).
#[cfg(test)]
pub fn owned_streams_for_test() -> usize {
    with_mixer(|m| m.voices().filter(|(_, v)| v.owner.is_some()).count())
}

#[cfg(test)]
pub fn voice_underruns_for_test(handle: i64) -> u32 {
    with_voice(handle, |v| v.underruns).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{offset_of, size_of};

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_AUDIO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        guard
    }

    fn fresh() -> (std::sync::MutexGuard<'static, ()>, i64) {
        let guard = lock();
        let handle = open_stream().unwrap();
        (guard, handle)
    }

    fn release(handle: i64) {
        let idx = stream_index(handle).unwrap();
        assert!(crate::descriptor_backing::with_pcm_streams(|table| table.release(idx)));
        on_last_ofd_released(idx);
    }

    fn frames(values: &[(i16, i16)]) -> Vec<u8> {
        values.iter().flat_map(|(l, r)| [l.to_le_bytes(), r.to_le_bytes()].concat()).collect()
    }

    fn samples(bytes: &[u8]) -> Vec<i16> {
        bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
    }

    #[test]
    fn atomic_transport_matches_shared_layout() {
        assert_eq!(size_of::<AtomicPcmControl>(), pcm::PCM_TRANSPORT_HEADER_BYTES as usize);
        assert_eq!(offset_of!(SharedTransport, ring), pcm::PCM_TRANSPORT_HEADER_BYTES as usize);
        assert_eq!(size_of::<SharedTransport>(), pcm::PCM_TRANSPORT_BYTES as usize);
    }

    #[test]
    fn device_stream_is_fixed_and_published_on_first_open() {
        let _guard = lock();
        assert_eq!(TRANSPORT.control.state.load(Ordering::Acquire), pcm::PCM_STATE_CLOSED);
        let before = TRANSPORT.control.generation.load(Ordering::Acquire);
        let a = open_stream().unwrap();
        assert_eq!(TRANSPORT.control.generation.load(Ordering::Acquire), before.wrapping_add(1));
        set_rate(a, 22_050).unwrap();
        // A second open never fences the device generation another stream
        // may be playing under.
        let b = open_stream().unwrap();
        assert_eq!(TRANSPORT.control.generation.load(Ordering::Acquire), before.wrapping_add(1));
        assert_eq!(TRANSPORT.control.rate.load(Ordering::Acquire), DEVICE_RATE);
        assert_eq!(TRANSPORT.control.format.load(Ordering::Acquire), pcm::PCM_FORMAT_S16_LE);
        assert_eq!(config(a).unwrap().1, 22_050);
        assert_eq!(config(b).unwrap().1, 48_000);
    }

    #[test]
    fn ring_wraparound_preserves_pcm() {
        let (_guard, handle) = fresh();
        set_fragment(handle, (2 << 16) | 4).unwrap();
        assert_eq!(write(handle, &[1u8; 28], false).unwrap(), 28);
        let mut drained = [0u8; 24];
        assert_eq!(drain_into(&mut drained), 24);
        assert_eq!(write(handle, &[2u8; 24], false).unwrap(), 24);
        let mut all = [0u8; 28];
        assert_eq!(drain_into(&mut all), 28);
        assert_eq!(&all[..4], &[1; 4]);
        assert_eq!(&all[4..], &[2; 24]);
    }

    #[test]
    fn blocking_and_nonblocking_backpressure() {
        let (_guard, handle) = fresh();
        set_fragment(handle, (2 << 16) | 4).unwrap();
        assert_eq!(write(handle, &[0u8; 32], false).unwrap(), 32);
        assert_eq!(write(handle, &[0; 4], false), Err(Errno::EAGAIN));
        assert_eq!(drain_into(&mut [0u8; 8]), 8);
        assert_eq!(write(handle, &[0; 12], false), Err(Errno::EAGAIN));
        assert_eq!(write(handle, &[0; 12], true).unwrap(), 8);
    }

    #[test]
    fn blocking_write_can_complete_a_queued_partial_frame() {
        let (_guard, handle) = fresh();
        set_fragment(handle, (2 << 16) | 4).unwrap();
        assert_eq!(write(handle, &[1], false).unwrap(), 1);
        // Waiting for all 32 bytes would deadlock: the audio clock cannot
        // consume the queued single byte until this write completes a frame.
        assert_eq!(write(handle, &[2; 32], false).unwrap(), 31);
        assert_eq!(pending_bytes(), 32);
        assert_eq!(drain_into(&mut [0; 32]), 32);
    }

    #[test]
    fn reset_of_a_played_out_stream_discards_nothing() {
        let (_guard, handle) = fresh();
        write(handle, &[0; 16], false).unwrap();
        assert_eq!(drain_into(&mut [0; 16]), 16);
        let generation = TRANSPORT.control.generation.load(Ordering::Acquire);
        reset_stream(handle).unwrap();
        assert_eq!(discard(), 0);
        assert_eq!(TRANSPORT.control.generation.load(Ordering::Acquire), generation);
    }

    #[test]
    fn reset_discards_without_rewinding_monotonic_producer() {
        let (_guard, handle) = fresh();
        write(handle, &[0; 16], false).unwrap();
        let before = producer();
        reset_stream(handle).unwrap();
        assert_eq!(pending_bytes(), 0);
        assert_eq!(producer(), before);
        assert_eq!(discard(), before);
        assert_eq!(output_delay(handle).unwrap(), 0);
    }

    #[test]
    fn fragment_encoding_clamps_and_zero_count_means_maximum() {
        let (_guard, handle) = fresh();
        assert_eq!(set_fragment(handle, 3).unwrap(), (4096 << 16) | 4);
        assert_eq!(geometry(handle).unwrap(), (16, 4096));
        assert_eq!(set_fragment(handle, (1 << 16) | 10).unwrap(), (2 << 16) | 10);
        assert_eq!(set_fragment(handle, (7 << 16) | 20).unwrap(), (1 << 16) | 16);
        assert_eq!(geometry(handle).unwrap(), (65_536, 1));
    }

    #[test]
    fn reset_discard_does_not_advance_played_position() {
        let (_guard, handle) = fresh();
        write(handle, &[1; 8], false).unwrap();
        assert_eq!(drain_into(&mut [0; 8]), 8);
        assert_eq!(output_pointer(handle).unwrap().played_bytes, 8);
        write(handle, &[2; 8], false).unwrap();
        reset_stream(handle).unwrap();
        assert_eq!(
            output_pointer(handle).unwrap(),
            PcmPosition { played_bytes: 0, completed_fragments: 0, ring_offset: 0 }
        );
    }

    #[test]
    fn getoptr_reconciles_and_reports_reset_relative_position() {
        let (_guard, handle) = fresh();
        set_fragment(handle, (4 << 16) | 4).unwrap();
        write(handle, &[1; 64], false).unwrap();
        // Model a shared-clock publication that has not reached reconcile().
        publish_consumer(48);
        assert_eq!(
            output_pointer(handle).unwrap(),
            PcmPosition { played_bytes: 48, completed_fragments: 3, ring_offset: 48 }
        );
        reset_stream(handle).unwrap();
        assert_eq!(
            output_pointer(handle).unwrap(),
            PcmPosition { played_bytes: 0, completed_fragments: 0, ring_offset: 0 }
        );
        write(handle, &[2; 32], false).unwrap();
        publish_consumer(producer());
        assert_eq!(
            output_pointer(handle).unwrap(),
            PcmPosition { played_bytes: 32, completed_fragments: 2, ring_offset: 32 }
        );
    }

    #[test]
    fn delay_space_position_and_sync_follow_the_audio_clock() {
        let (_guard, handle) = fresh();
        set_fragment(handle, (2 << 16) | 4).unwrap();
        write(handle, &[1; 32], false).unwrap();
        assert_eq!(output_delay(handle).unwrap(), 32);
        assert_eq!(
            output_space(handle).unwrap(),
            PcmOutputSpace { available_fragments: 0, total_fragments: 2, fragment_bytes: 16, available_bytes: 0 }
        );
        assert_eq!(set_rate(handle, 44_100), Err(Errno::EBUSY));
        assert_eq!(sync(handle), Err(Errno::EAGAIN));
        assert_eq!(drain_into(&mut [0; 16]), 16);
        assert_eq!(output_delay(handle).unwrap(), 16);
        assert_eq!(
            output_pointer(handle).unwrap(),
            PcmPosition { played_bytes: 16, completed_fragments: 1, ring_offset: 16 }
        );
        assert_eq!(output_pointer(handle).unwrap().completed_fragments, 0);
        assert_eq!(drain_into(&mut [0; 16]), 16);
        let before_stop = readiness_generation(handle).1;
        assert_eq!(sync(handle), Ok(()));
        assert_ne!(readiness_generation(handle).1, before_stop);
        assert_eq!(set_rate(handle, 44_100), Ok(44_100));
        assert_eq!(TRANSPORT.control.rate.load(Ordering::Acquire), DEVICE_RATE);
        assert_eq!(TRANSPORT.control.flags.load(Ordering::Acquire) & pcm::PCM_FLAG_CONFIGURING, 0);
    }

    #[test]
    fn shared_clock_underrun_consumes_available_frames_and_records_silence_gap() {
        let (_guard, handle) = fresh();
        write(handle, &[1; 4], false).unwrap();
        assert_eq!(clock_update(2), 1);
        assert_eq!(pending_bytes(), 0);
        assert_eq!(TRANSPORT.control.underruns.load(Ordering::Acquire), 1);
        assert_eq!(voice_underruns_for_test(handle), 1);
        assert_eq!(clock_update(2), 0);
        assert_eq!(TRANSPORT.control.underruns.load(Ordering::Acquire), 1);
        assert_eq!(voice_underruns_for_test(handle), 1);
        write(handle, &[2; 4], false).unwrap();
        assert_eq!(clock_update(2), 1);
        assert_eq!(TRANSPORT.control.underruns.load(Ordering::Acquire), 2);
        assert_eq!(voice_underruns_for_test(handle), 2);
    }

    #[test]
    fn draining_a_short_tail_is_not_an_underrun() {
        let (_guard, handle) = fresh();
        write(handle, &[1; 8], false).unwrap();
        assert_eq!(sync(handle), Err(Errno::EAGAIN));
        assert_eq!(TRANSPORT.control.state.load(Ordering::Acquire), pcm::PCM_STATE_DRAINING);
        assert_eq!(clock_update(128), 2);
        assert_eq!(TRANSPORT.control.underruns.load(Ordering::Acquire), 0);
        assert_eq!(voice_underruns_for_test(handle), 0);
        assert_eq!(TRANSPORT.control.flags.load(Ordering::Acquire) & pcm::PCM_FLAG_UNDERRUN_ACTIVE, 0);
        assert_eq!(sync(handle), Ok(()));
        assert_eq!(TRANSPORT.control.state.load(Ordering::Acquire), pcm::PCM_STATE_STOPPED);
    }

    #[test]
    fn fatal_sink_error_fails_io_and_implicit_close_does_not_stall() {
        let (_guard, handle) = fresh();
        write(handle, &[1; 8], false).unwrap();
        mark_fatal_error_for_test();
        assert_eq!(write(handle, &[2; 4], false), Err(Errno::EIO));
        assert_eq!(poll_writable(handle), Err(Errno::EIO));
        assert_eq!(output_space(handle), Err(Errno::EIO));
        assert_eq!(sync(handle), Err(Errno::EIO));
        assert_eq!(preflight_close(handle), Err(Errno::EIO));
        release(handle);
        assert!(with_mixer(|m| m.is_empty()));
        assert_eq!(pending_bytes(), 0);
    }

    #[test]
    fn drain_pads_partial_u8_stereo_frame_with_silence() {
        let (_guard, handle) = fresh();
        set_format(handle, pcm::PCM_FORMAT_U8).unwrap();
        set_channels(handle, 2).unwrap();
        write(handle, &[1, 2, 3], false).unwrap();
        assert_eq!(sync(handle), Err(Errno::EAGAIN));
        let mut out = [0; 8];
        assert_eq!(drain_into(&mut out), 8);
        assert_eq!(samples(&out), [(1 - 128) << 8, (2 - 128) << 8, (3 - 128) << 8, 0]);
    }

    #[test]
    fn only_one_clock_plays_the_device() {
        let (_guard, handle) = fresh();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        assert_eq!(claim_transport(pcm::PCM_TRANSPORT_SILENT), Err(Errno::EBUSY));
        // The host moves the clock, so the kernel has nothing to do in time.
        write(handle, &[0; 16], false).unwrap();
        assert_eq!(next_deadline(), None);
        play_silently(MonotonicNs::MAX);
        assert_eq!(pending_bytes(), 16);
    }

    const MS: MonotonicNs = 1_000_000;

    #[test]
    fn the_silent_sink_plays_at_the_devices_speed() {
        let (_guard, handle) = fresh();
        claim_transport(pcm::PCM_TRANSPORT_SILENT).unwrap();
        assert_eq!(next_deadline(), None);
        set_fragment(handle, (16 << 16) | 10).unwrap();
        // 48 frames are a millisecond.
        assert_eq!(write(handle, &[1; 3000 * 4], false), Ok(3000 * 4));
        let start = 5_000 * MS;
        play_silently(start);
        assert_eq!(played(), 0);
        assert_eq!(next_deadline(), Some(start + 256 * 1_000_000_000 / 48_000));
        // A call that comes early plays nothing.
        play_silently(start + 5 * MS);
        assert_eq!(played(), 0);
        // Late and uneven timers do not change the speed.
        for (at, frames) in [(6, 288), (13, 624), (40, 1920), (46, 2208)] {
            play_silently(start + at * MS);
            assert_eq!(played(), frames, "after {at} ms");
        }
    }

    #[test]
    fn the_silent_sink_counts_no_time_in_which_nothing_plays() {
        let (_guard, handle) = fresh();
        claim_transport(pcm::PCM_TRANSPORT_SILENT).unwrap();
        crate::device_notice::take(usize::MAX);
        let states = || crate::device_notice::take(usize::MAX).into_iter()
            .map(|notice| notice.status as u32).collect::<std::vec::Vec<_>>();
        write(handle, &[1; 480 * 4], false).unwrap();
        assert_eq!(states(), [pcm::PCM_STATE_RUNNING]);
        play_silently(100 * MS);
        assert_eq!(sync(handle), Err(Errno::EAGAIN));
        play_silently(150 * MS);
        assert_eq!((played(), sync(handle)), (480, Ok(())));
        assert_eq!(next_deadline(), None);
        assert_eq!(states(), [pcm::PCM_STATE_DRAINING, pcm::PCM_STATE_STOPPED]);
        // A long pause is not played when sound starts again.
        write(handle, &[1; 480 * 4], false).unwrap();
        assert_eq!(next_deadline(), Some(0));
        play_silently(9_000 * MS);
        assert_eq!(played(), 480);
        play_silently(9_006 * MS);
        assert_eq!(played(), 480 + 288);
    }

    /// The tail of a program that has ended belongs to no stream.
    #[test]
    fn the_device_rests_once_the_last_programs_tail_has_played() {
        let (_guard, handle) = fresh();
        claim_transport(pcm::PCM_TRANSPORT_SILENT).unwrap();
        write(handle, &[1; 480 * 4], false).unwrap();
        release(handle);
        play_silently(100 * MS);
        assert!(next_deadline().is_some());
        play_silently(150 * MS);
        assert_eq!((played(), pending_bytes()), (480, 0));
        assert_eq!(TRANSPORT.control.state.load(Ordering::Acquire), pcm::PCM_STATE_CLOSED);
        assert_eq!(next_deadline(), None);

        // A sink that fails has nothing left to play either.
        let handle = open_stream().unwrap();
        write(handle, &[1; 480 * 4], false).unwrap();
        release(handle);
        mark_fatal_error_for_test();
        reconcile();
        assert_eq!(TRANSPORT.control.state.load(Ordering::Acquire), pcm::PCM_STATE_CLOSED);
    }

    #[test]
    fn whoever_waits_for_the_end_of_all_sound_hears_of_it_or_that_time_is_up() {
        let (_guard, handle) = fresh();
        claim_transport(pcm::PCM_TRANSPORT_SILENT).unwrap();
        let told = || crate::device_notice::take(usize::MAX).into_iter()
            .filter(|notice| notice.kind == KIND_COMPUTER_REQUEST).map(|notice| notice.id).collect::<Vec<_>>();
        assert_eq!(await_end(7, 0, 50), Ok(()), "nothing was written");
        // The stream stays open, as those of a computer that is taken down do.
        write(handle, &[1; 480 * 4], false).unwrap();
        assert_eq!(await_end(7, 0, 50), Err(Errno::EAGAIN));
        assert_eq!(await_end(8, 0, 5), Err(Errno::EAGAIN));
        expire(MS);
        assert_eq!(next_deadline(), Some(5 * MS));
        expire(5 * MS);
        assert_eq!(told(), [8]);
        assert_eq!(await_end(8, 5 * MS, 5), Err(Errno::ETIMEDOUT));
        assert_eq!(await_end(7, 5 * MS, 50), Err(Errno::EAGAIN));
        forget_end(8);
        expire(12 * MS);
        assert_eq!(told(), [7]);
        assert_eq!(TRANSPORT.control.state.load(Ordering::Acquire), pcm::PCM_STATE_RUNNING);
        assert_eq!(await_end(7, 12 * MS, 50), Ok(()));
        forget_end(7);
    }

    /// Device frames the clock has consumed.
    fn played() -> u64 {
        clock()
    }

    #[test]
    fn reset_close_reopen_keeps_live_cursors_monotonic() {
        let (_guard, first) = fresh();
        write(first, &frames(&[(1, 1), (2, 2), (3, 3), (4, 4)]), false).unwrap();
        let mut played = [0; 8];
        assert_eq!(drain_into(&mut played), 8);
        assert_eq!(samples(&played), [1, 1, 2, 2]);
        reset_stream(first).unwrap();
        let base = producer();
        let old_consumer = consumer();
        assert_eq!((base, old_consumer, discard()), (16, 8, 16));
        release(first);

        let second = open_stream().unwrap();
        assert_eq!(producer(), base, "producer must not rewind across opens");
        assert_eq!(consumer(), old_consumer, "kernel must not race the host consumer writer");
        assert_eq!(output_pointer(second).unwrap().played_bytes, 0);
        // A late publication from the old worklet quantum cannot exceed the
        // old producer; the discard floor wins.
        publish_consumer(base - 4);
        assert_eq!(pending_bytes(), 0);
        assert_eq!(write(second, &frames(&[(9, 9)]), false).unwrap(), 4);
        let mut next = [0; 4];
        assert_eq!(drain_into(&mut next), 4);
        assert_eq!(samples(&next), [9, 9]);
        assert_eq!(output_pointer(second).unwrap().played_bytes, 4);
    }

    // ---- virtual channels ----

    /// One audio-clock period: return the device frames the clock takes.
    fn tick(frames: u32) -> Vec<i16> {
        let start = effective_consumer();
        let got = clock_update(frames) as usize;
        let ring = unsafe { &*TRANSPORT.ring.get() };
        let cap = ring.len();
        (0..got * 4)
            .map(|i| ring[(start as usize + i) % cap])
            .collect::<Vec<u8>>()
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect()
    }

    /// Write what fits, as a blocking OSS program does each period.
    fn top_up(handle: i64, byte: u8) {
        loop {
            match write(handle, &[byte; 1024], true) {
                Ok(_) => continue,
                Err(Errno::EAGAIN) => break,
                Err(e) => panic!("{e:?}"),
            }
        }
    }

    #[test]
    fn simultaneous_writers_are_summed_at_the_device() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let a = open_stream().unwrap();
        let b = open_stream().unwrap();
        let c = open_stream().unwrap();
        // b plays mono U8 at 24 kHz; the device converts it.
        set_format(b, pcm::PCM_FORMAT_U8).unwrap();
        set_channels(b, 1).unwrap();
        set_rate(b, 24_000).unwrap();
        let mut last = Vec::new();
        for _ in 0..40 {
            top_up(a, 0x01); // S16 0x0101 = 257
            top_up(b, 0x81); // U8 +1 -> 256
            top_up(c, 0x02); // S16 0x0202 = 514
            last = tick(256);
            assert_eq!(last.len(), 512, "the device never runs dry");
        }
        assert!(last.iter().all(|s| *s == 257 + 256 + 514), "{:?}", &last[..8]);
        assert_eq!(TRANSPORT.control.underruns.load(Ordering::Acquire), 0);
        for h in [a, b, c] {
            assert_eq!(voice_underruns_for_test(h), 0);
            // Each stream's delay stays within its own buffer, in its bytes.
            let delay = output_delay(h).unwrap();
            assert!(delay > 0 && delay <= 4096, "{delay}");
        }
    }

    #[test]
    fn resampled_writers_drain_to_completion() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let a = open_stream().unwrap();
        let b = open_stream().unwrap();
        let c = open_stream().unwrap();
        set_format(b, pcm::PCM_FORMAT_U8).unwrap();
        set_channels(b, 1).unwrap();
        set_rate(b, 22_050).unwrap();
        set_fragment(b, (2 << 16) | 9).unwrap();
        set_rate(c, 44_100).unwrap();
        set_fragment(c, (2 << 16) | 11).unwrap();
        set_fragment(a, (2 << 16) | 11).unwrap();
        let mut remaining = [48_000u64 * 4, 22_050, 44_100 * 4];
        let handles = [a, b, c];
        let mut synced = [false; 3];
        for _ in 0..2000 {
            for (i, h) in handles.iter().enumerate() {
                while remaining[i] > 0 {
                    let n = remaining[i].min(1024) as usize;
                    match write(*h, &vec![0x88u8; n], true) {
                        Ok(w) => remaining[i] -= w as u64,
                        Err(Errno::EAGAIN) => break,
                        Err(e) => panic!("{e:?}"),
                    }
                }
                if remaining[i] == 0 && !synced[i] {
                    synced[i] = sync(*h).is_ok();
                }
            }
            if synced.iter().all(|s| *s) {
                return;
            }
            tick(256);
        }
        panic!(
            "never drained: remaining {remaining:?} synced {synced:?} delays {:?}",
            handles.map(|h| output_delay(h).unwrap())
        );
    }

    #[test]
    fn blocking_full_buffer_writes_make_progress_after_resampling() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let h = open_stream().unwrap();
        set_format(h, pcm::PCM_FORMAT_U8).unwrap();
        set_channels(h, 1).unwrap();
        set_rate(h, 22_050).unwrap();
        assert_eq!(set_fragment(h, (2 << 16) | 9).unwrap(), (2 << 16) | 9);
        let mut written = 0;
        let mut ticks = 0;
        while written < 22_050 {
            match write(h, &[0x88; 1024], false) {
                Ok(n) => written += n,
                Err(Errno::EAGAIN) => {
                    tick(256);
                    ticks += 1;
                    assert!(ticks < 2_000, "stuck: written {written} delay {:?} space {:?} pending {}",
                        output_delay(h), output_space(h), pending_bytes());
                }
                Err(e) => panic!("{e:?}"),
            }
        }
        while sync(h) == Err(Errno::EAGAIN) {
            tick(256);
            ticks += 1;
            assert!(ticks < 4_000, "sync stuck: delay {:?} pending {}", output_delay(h), pending_bytes());
        }
    }

    #[test]
    fn sync_waits_for_the_frame_the_converter_holds() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let h = open_stream().unwrap();
        set_rate(h, 44_100).unwrap();
        write(h, &frames(&[(7, 7); 10]), false).unwrap();
        let mut heard = Vec::new();
        let mut ticks = 0;
        while sync(h) == Err(Errno::EAGAIN) {
            heard.extend(tick(4));
            ticks += 1;
            assert!(ticks < 100);
        }
        // Every converted frame reached the clock before SYNC returned.
        assert_eq!(pending_bytes(), 0);
        assert_eq!(heard.len() / 2, (10 * 48_000 + 44_099) / 44_100);
        assert!(heard.iter().all(|s| *s == 7));
        assert_eq!(output_delay(h).unwrap(), 0);
    }

    #[test]
    fn a_clock_tick_that_empties_the_queue_keeps_the_resampled_tail() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let h = open_stream().unwrap();
        set_format(h, pcm::PCM_FORMAT_U8).unwrap();
        set_channels(h, 1).unwrap();
        set_rate(h, 22_050).unwrap();
        assert_eq!(write(h, &[136; 600], false), Ok(600));

        // The next clock period takes exactly the frames already mixed.
        // Keep the interpolation tail queued so it follows them seamlessly.
        let lead = (pending_bytes() / DEVICE_FRAME_BYTES as usize) as u32;
        assert!(lead > 0);
        let mut heard = tick(lead);
        assert_eq!(heard.len(), lead as usize * 2);
        heard.extend(tick(32));

        assert_eq!(sync(h), Ok(()));
        assert_eq!(heard.len() / 2, (600usize * 48_000).div_ceil(22_050));
        assert!(heard.iter().all(|&sample| sample == 2048));
    }

    #[test]
    fn a_device_that_ran_dry_drops_the_held_frame_instead_of_playing_it_alone() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let h = open_stream().unwrap();
        set_rate(h, 44_100).unwrap();
        // Enough data that the mix stays above the lead floor and leaves the
        // converter's held frame for later.
        write(h, &frames(&[(9, 9); 600]), false).unwrap();
        reconcile();
        let mixed = producer();
        assert!(mixed > 0);
        // The kernel was busy while the clock played everything mixed: the
        // first reconcile afterwards finds the device dry.
        publish_consumer(mixed);
        reconcile();
        assert_eq!(producer(), mixed, "a held frame mixed alone after silence");
        assert_eq!(output_delay(h).unwrap(), 0);
        assert_eq!(voice_underruns_for_test(h), 1);
        // The next write starts a new run of audio from the device's clock.
        write(h, &frames(&[(7, 7); 600]), false).unwrap();
        reconcile();
        assert!(producer() > mixed);
    }

    #[test]
    fn a_stream_that_stops_writing_plays_its_last_frame_and_reaches_zero_delay() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let h = open_stream().unwrap();
        set_rate(h, 44_100).unwrap();
        // Two bursts with a gap between them, and no SYNC: the program just
        // stops writing, as SDL2 does before it polls GETODELAY to zero.
        let mut heard = Vec::new();
        write(h, &frames(&[(9, 9); 100]), false).unwrap();
        for _ in 0..20 {
            heard.extend(tick(64));
        }
        write(h, &frames(&[(9, 9); 100]), false).unwrap();
        for _ in 0..20 {
            heard.extend(tick(64));
        }
        assert_eq!(output_delay(h).unwrap(), 0);
        let played = heard.iter().filter(|s| **s == 9).count() / 2;
        // Each burst plays every input frame, its held last frame included:
        // ceil(100 * 48000 / 44100) frames, none dropped at the gap.
        assert!((216..=218).contains(&played), "{played}");
    }

    #[test]
    fn one_streams_underrun_does_not_silence_the_others() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let a = open_stream().unwrap();
        let b = open_stream().unwrap();
        for _ in 0..10 {
            top_up(a, 0x01);
            top_up(b, 0x02);
            tick(256);
        }
        // b stops writing; a keeps its buffer full.
        let mut last = Vec::new();
        for _ in 0..10 {
            top_up(a, 0x01);
            last = tick(256);
            assert_eq!(last.len(), 512);
        }
        assert!(last.iter().all(|s| *s == 257), "{:?}", &last[..8]);
        assert_eq!(TRANSPORT.control.underruns.load(Ordering::Acquire), 0);
        assert_eq!(voice_underruns_for_test(a), 0);
        assert_eq!(voice_underruns_for_test(b), 1);
        assert_eq!(output_delay(b).unwrap(), 0);
        // b resumes and is mixed again without another device underrun.
        for _ in 0..10 {
            top_up(a, 0x01);
            top_up(b, 0x02);
            last = tick(256);
        }
        assert!(last.iter().all(|s| *s == 257 + 514));
        assert_eq!(voice_underruns_for_test(b), 1);
        assert_eq!(TRANSPORT.control.underruns.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_stream_drains_and_closes_while_another_plays() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let a = open_stream().unwrap();
        let b = open_stream().unwrap();
        for _ in 0..4 {
            top_up(a, 0x01);
            top_up(b, 0x02);
            tick(256);
        }
        assert_eq!(sync(b), Err(Errno::EAGAIN));
        assert_eq!(preflight_close(b), Err(Errno::EAGAIN));
        let mut ticks = 0;
        while sync(b) == Err(Errno::EAGAIN) {
            top_up(a, 0x01);
            tick(256);
            ticks += 1;
            assert!(ticks < 10);
        }
        assert_eq!(preflight_close(b), Ok(()));
        release(b);
        assert_eq!(TRANSPORT.control.state.load(Ordering::Acquire), pcm::PCM_STATE_RUNNING);
        top_up(a, 0x01);
        assert!(tick(256).iter().all(|s| *s == 257));
        assert_eq!(voice_underruns_for_test(a), 0);
        assert_eq!(TRANSPORT.control.underruns.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_stream_opened_mid_playback_starts_after_the_mixed_lead() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        let a = open_stream().unwrap();
        top_up(a, 0x01);
        tick(256);
        let lead_frames = (producer() - effective_consumer()) / 4;
        let b = open_stream().unwrap();
        write(b, &[0x02; 64], false).unwrap();
        // b's first frame lands where a's already-mixed audio ends.
        let mut heard = Vec::new();
        for _ in 0..8 {
            top_up(a, 0x01);
            heard.extend(tick(256));
        }
        let first_b = heard.chunks_exact(2).position(|f| f[0] == 257 + 514).unwrap() as u64;
        assert_eq!(first_b, lead_frames);
    }

    #[test]
    fn opening_past_the_channel_cap_is_ebusy() {
        let _guard = lock();
        let handles: Vec<i64> = (0..mixer::MAX_VOICES).map(|_| open_stream().unwrap()).collect();
        assert_eq!(open_stream(), Err(Errno::EBUSY));
        release(handles[0]);
        let again = open_stream().unwrap();
        rollback_open(again);
    }

    #[test]
    fn orphaned_tails_never_hold_the_device_while_the_clock_is_stopped() {
        let _guard = lock();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        // Programs exit with queued tails while the page's audio never
        // started: no clock_update ever runs.
        for _ in 0..(mixer::MAX_VOICES * 3) {
            let handle = open_stream().unwrap();
            assert_eq!(write(handle, &[3; 64], false).unwrap(), 64);
            release(handle);
            reconcile();
        }
        assert!(with_mixer(|m| m.is_empty()), "fully mixed orphans release their channels");
        // Their tails are still queued, in order, for the clock to play later.
        assert_eq!(pending_bytes(), mixer::MAX_VOICES * 3 * 64);
        assert_eq!(TRANSPORT.control.state.load(Ordering::Acquire), pcm::PCM_STATE_DRAINING);
        assert_eq!(clock_update(64), 64);
    }

    #[test]
    fn orphan_with_unmixed_tail_is_reclaimed_before_ebusy() {
        let _guard = lock();
        let mut held = Vec::new();
        for _ in 0..mixer::MAX_VOICES - 1 {
            held.push(open_stream().unwrap());
        }
        let orphan = open_stream().unwrap();
        // The device ring is full, so this tail cannot be mixed yet.
        write(held[0], &[1; 4096], false).unwrap();
        set_fragment(orphan, 16).unwrap();
        assert_eq!(write(orphan, &[1; 65536], true).unwrap(), 65536);
        release(orphan);
        assert!(with_mixer(|m| !m.is_empty() && m.voices().count() == mixer::MAX_VOICES));
        // Every channel is taken, but the oldest orphan yields its slot.
        let fresh = open_stream().unwrap();
        assert!(with_mixer(|m| m.voices().all(|(_, v)| v.owner.is_some())));
        rollback_open(fresh);
    }

    #[test]
    fn whoever_waits_for_room_hears_of_a_moved_clock_and_of_a_reset() {
        use crate::wait_park::{self, Parks};
        use crate::wait_queue::{WaitKind, WakeSource};
        let (_guard, handle) = fresh();
        let token = WakeSource::Pipe(wake_token_for_handle(handle).unwrap());
        wait_park::with(|parks| {
            *parks = Parks::new();
            let sources = vec![token, WakeSource::Readiness];
            parks.park(2, 2, WaitKind::Poll, sources, None, wait_park::Resume::Suspend).unwrap();
        });
        // An epoll does not know the stream's token.
        let told = || {
            let dirty = wait_park::with(|parks| parks.take_dirty_sources());
            (dirty.contains(&token), dirty.contains(&WakeSource::Readiness))
        };
        write(handle, &[1; 4096], false).unwrap();
        told();
        clock_update(32);
        assert_eq!(told(), (true, true));
        assert_eq!(told(), (false, false));
        reset_stream(handle).unwrap();
        assert_eq!(told(), (true, true));

        // A reset frees room even if the clock does not move for it, because
        // another stream plays.
        let other = open_stream().unwrap();
        write(other, &[1; 4096], false).unwrap();
        write(handle, &[1; 4096], false).unwrap();
        told();
        reset_stream(handle).unwrap();
        assert_eq!(told(), (true, true));
        wait_park::with(|parks| *parks = Parks::new());
        release(other);
        release(handle);
    }

    #[test]
    fn readiness_is_per_stream() {
        let _guard = lock();
        let a = open_stream().unwrap();
        let b = open_stream().unwrap();
        claim_transport(pcm::PCM_TRANSPORT_SHARED_CLOCK).unwrap();
        write(a, &frames(&[(1, 1); 64]), false).unwrap();
        let b_before = readiness_generation(b);
        let a_before = readiness_generation(a);
        clock_update(32);
        assert_ne!(readiness_generation(a), a_before);
        assert_eq!(readiness_generation(b), b_before);
    }

    #[test]
    fn single_stream_reset_discards_device_tail_but_not_with_others_playing() {
        let _guard = lock();
        let a = open_stream().unwrap();
        let b = open_stream().unwrap();
        write(a, &frames(&[(1, 1); 16]), false).unwrap();
        write(b, &frames(&[(2, 2); 16]), false).unwrap();
        reset_stream(a).unwrap();
        // b's audio follows in the same device queue: it must keep playing.
        assert_eq!(pending_bytes(), 128);
        reset_stream(b).unwrap();
        assert_eq!(pending_bytes(), 0);
    }
}
