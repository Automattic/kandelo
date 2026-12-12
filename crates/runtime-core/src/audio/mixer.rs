//! Software mixer for OSS virtual playback channels.
//!
//! Each open of `/dev/dsp` owns one [`Voice`]: a bounded byte ring in the
//! program's negotiated format plus the state that makes it look like an
//! exclusive device (its own geometry, position and underruns). The
//! [`Mixer`] converts every voice to the one fixed device stream
//! ([`DEVICE_RATE`], stereo, signed 16-bit) and sums it, as FreeBSD's vchan
//! feeder does.
//!
//! This module is pure: no globals, no transport, no wakeups. `audio.rs`
//! drives it from guest writes and from audio-clock progress, and owns the
//! shared device ring the hosts consume.
//!
//! Mixing policy (why it is eager but floored):
//!
//! * The device is filled up to the shortest horizon among the voices that are
//!   playing: every byte committed to the device ring then carries real data
//!   from every running voice. A lone voice is mixed as soon as it is written,
//!   which keeps its buffering, latency and stall tolerance what they were with
//!   an exclusive device.
//! * The audio clock still advances the mix on its own. Whenever the device
//!   would hold less than [`LEAD_FLOOR_FRAMES`] of mixed audio, the mixer
//!   commits up to that floor even if a running voice has nothing queued. That
//!   voice plays silence for its gap and records an underrun; the others keep
//!   playing. A slow writer can therefore never hold the device back.
//! * Nothing is committed past the last frame any voice has: an idle device
//!   underruns truthfully instead of being fed fabricated silence.

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use wasm_posix_shared::pcm;

/// Device sample rate. Every voice is resampled to this rate.
pub const DEVICE_RATE: u32 = 48_000;
/// Device channel count (interleaved stereo).
pub const DEVICE_CHANNELS: u32 = 2;
/// Bytes per device frame: stereo signed 16-bit little-endian.
pub const DEVICE_FRAME_BYTES: u32 = 4;
/// Minimum mixed lead the clock keeps in the device ring while any voice is
/// running: 256 frames, 5.33 ms at 48 kHz, two browser render quanta.
pub const LEAD_FLOOR_FRAMES: u64 = 256;
/// Upper bound on simultaneously open playback streams, as FreeBSD's default
/// `hw.snd.maxautovchans`. Opening past it fails with `EBUSY`.
pub const MAX_VOICES: usize = 16;

const ONE: u64 = 1 << 32;
const CHUNK_FRAMES: usize = 256;
const MAX_SEGMENTS: usize = 16;

/// Negotiated format of one voice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceFormat {
    pub format: u32,
    pub rate: u32,
    pub channels: u32,
}

impl VoiceFormat {
    pub fn sample_bytes(&self) -> u32 {
        match self.format {
            pcm::PCM_FORMAT_U8 => 1,
            pcm::PCM_FORMAT_S16_LE | pcm::PCM_FORMAT_S16_BE => 2,
            _ => 0,
        }
    }

    pub fn frame_bytes(&self) -> u32 {
        self.sample_bytes() * self.channels
    }

    /// Format silence, used to pad a terminal partial frame.
    pub fn silence_byte(&self) -> u8 {
        if self.format == pcm::PCM_FORMAT_U8 { 0x80 } else { 0 }
    }
}

/// Bounded byte ring holding one voice's not-yet-mixed PCM in its own format.
/// Cursors are monotonic byte positions; the consumer only advances by whole
/// frames, so a partial frame stays queued across writes.
#[derive(Debug)]
pub struct VoiceRing {
    buf: Vec<u8>,
    producer: u64,
    consumer: u64,
}

impl VoiceRing {
    pub fn new(capacity: usize) -> Self {
        Self { buf: vec![0; capacity.max(1)], producer: 0, consumer: 0 }
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    pub fn producer(&self) -> u64 {
        self.producer
    }

    pub fn consumer(&self) -> u64 {
        self.consumer
    }

    pub fn queued(&self) -> u64 {
        self.producer - self.consumer
    }

    /// Append as much of `data` as fits. Returns the bytes accepted.
    pub fn push(&mut self, data: &[u8]) -> usize {
        let cap = self.buf.len();
        let free = cap - self.queued() as usize;
        let n = data.len().min(free);
        let start = (self.producer % cap as u64) as usize;
        let first = n.min(cap - start);
        self.buf[start..start + first].copy_from_slice(&data[..first]);
        self.buf[..n - first].copy_from_slice(&data[first..n]);
        self.producer += n as u64;
        n
    }

    /// Drop every queued byte without rewinding either cursor.
    pub fn discard(&mut self) {
        self.consumer = self.producer;
    }

    /// Replace the storage with an empty ring of another capacity. Positions
    /// stay monotonic so reported byte counters never run backwards.
    pub fn resize(&mut self, capacity: usize) {
        self.buf = vec![0; capacity.max(1)];
        self.consumer = self.producer;
    }

    fn byte(&self, at: u64) -> u8 {
        self.buf[(at % self.buf.len() as u64) as usize]
    }

    fn decode(&self, at: u64, fmt: VoiceFormat) -> [i32; 2] {
        let sample = |offset: u64| -> i32 {
            match fmt.format {
                pcm::PCM_FORMAT_U8 => (i32::from(self.byte(at + offset)) - 128) << 8,
                pcm::PCM_FORMAT_S16_LE => i32::from(i16::from_le_bytes([
                    self.byte(at + offset),
                    self.byte(at + offset + 1),
                ])),
                pcm::PCM_FORMAT_S16_BE => i32::from(i16::from_be_bytes([
                    self.byte(at + offset),
                    self.byte(at + offset + 1),
                ])),
                _ => 0,
            }
        };
        let left = sample(0);
        if fmt.channels == 1 {
            [left, left]
        } else {
            [left, sample(u64::from(fmt.sample_bytes()))]
        }
    }
}

/// Linear-interpolating sample-rate converter in 32.32 fixed point.
///
/// `a` is the input frame at the integer part of the read position and
/// `phase` the fractional part; `b`, when loaded, is the following frame.
/// Both are taken out of the ring when first needed, so a program's whole
/// buffer always drains, even one that waits for all of it to be free before
/// writing again. A phase of zero reproduces input frames exactly, so a
/// 48 kHz stereo S16 voice passes through bit for bit.
#[derive(Clone, Copy, Debug)]
pub struct Converter {
    step: u64,
    phase: u64,
    a: [i32; 2],
    b: [i32; 2],
    primed: bool,
    has_b: bool,
}

impl Converter {
    pub fn new(rate: u32) -> Self {
        Self {
            step: (u64::from(rate) << 32) / u64::from(DEVICE_RATE),
            phase: 0,
            a: [0; 2],
            b: [0; 2],
            primed: false,
            has_b: false,
        }
    }

    pub fn reset(&mut self) {
        self.phase = 0;
        self.primed = false;
        self.has_b = false;
    }

    /// Whether every input frame taken from the ring has been fully emitted.
    fn idle(&self) -> bool {
        !self.primed || (self.phase >= ONE && !self.has_b)
    }

    /// Input frames taken from the ring but not yet emitted at all: the
    /// following interpolation frame, when loaded.
    fn held_frames(&self) -> u64 {
        u64::from(self.has_b)
    }

    /// Device frames renderable from the converter's frames and the queued
    /// input without waiting for more data. Exact for the non-flushing case,
    /// which the mixer relies on so that its target never runs a playing
    /// voice short.
    pub fn available(&self, ring: &VoiceRing, fmt: VoiceFormat, flush: bool) -> u64 {
        let fb = u64::from(fmt.frame_bytes().max(1));
        let queued = ring.queued() / fb;
        // Frames at positions 1..=`following` after `a` are available.
        let (phase, following) = if self.primed {
            (self.phase, queued + u64::from(self.has_b))
        } else if queued == 0 {
            return 0;
        } else {
            (0, queued - 1)
        };
        // Output j sits at phase + j*step. It needs the frame after it unless
        // it lands exactly on an input frame, or unless the tail is flushed.
        let last = following * ONE;
        let usable = if flush { last + ONE - 1 } else { last };
        if phase > usable {
            0
        } else {
            (usable - phase) / self.step + 1
        }
    }

    /// Render up to `out.len() / 2` device frames, adding them into `out`.
    /// Returns the frames written.
    pub fn render(&mut self, ring: &mut VoiceRing, fmt: VoiceFormat, out: &mut [i32], flush: bool) -> usize {
        let fb = u64::from(fmt.frame_bytes().max(1));
        let max = out.len() / 2;
        let take = |ring: &mut VoiceRing| {
            let frame = ring.decode(ring.consumer, fmt);
            ring.consumer += fb;
            frame
        };
        let avail = |ring: &VoiceRing| ring.queued() / fb;
        if !self.primed {
            if avail(ring) == 0 {
                return 0;
            }
            self.a = take(ring);
            self.primed = true;
        }
        let mut n = 0;
        while n < max {
            while self.phase >= ONE {
                if !self.has_b {
                    if avail(ring) == 0 {
                        return n;
                    }
                    self.b = take(ring);
                }
                self.a = self.b;
                self.has_b = false;
                self.phase -= ONE;
            }
            if self.phase != 0 && !self.has_b && avail(ring) > 0 {
                self.b = take(ring);
                self.has_b = true;
            }
            let frame = if self.phase == 0 {
                self.a
            } else if self.has_b {
                let f = self.phase as i64;
                let lerp = |x: i32, y: i32| (i64::from(x) + ((i64::from(y - x) * f) >> 32)) as i32;
                [lerp(self.a[0], self.b[0]), lerp(self.a[1], self.b[1])]
            } else if flush {
                self.a
            } else {
                return n;
            };
            out[2 * n] += frame[0];
            out[2 * n + 1] += frame[1];
            n += 1;
            self.phase += self.step;
        }
        n
    }
}

/// Lifecycle of one voice as its program sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceState {
    /// Configured but not started, or stopped by `SYNC`/`RESET`.
    Stopped,
    /// Started by a write or `POST`; an empty ring is an underrun.
    Running,
    /// Waiting for `SYNC`/close, or orphaned: the tail plays out, and running
    /// out of data is the end of the stream rather than an underrun.
    Draining,
}

/// Device frames `[dev_start, dev_end)` carry voice bytes
/// `[bytes_start, bytes_end)`. Retained until the audio clock plays them so
/// position and delay answers follow the actual audio clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Segment {
    dev_start: u64,
    dev_end: u64,
    bytes_start: u64,
    bytes_end: u64,
}

/// One virtual playback channel.
#[derive(Debug)]
pub struct Voice {
    pub fmt: VoiceFormat,
    pub fragment_bytes: u32,
    pub fragment_count: u32,
    pub state: VoiceState,
    /// Backing-table index of the open file description that owns this voice,
    /// or `None` once the last descriptor is gone (an orphaned tail).
    pub owner: Option<usize>,
    /// Allocation order, so the oldest orphan is reclaimed first.
    pub serial: u64,
    pub underruns: u32,
    /// Advances on every reset, drain completion and configuration change.
    pub generation: u32,
    ring: VoiceRing,
    conv: Converter,
    underrun_active: bool,
    /// Device position just past this voice's last mixed frame.
    mixed_until: Option<u64>,
    segments: VecDeque<Segment>,
    /// Played position last reported by [`Mixer::observe_clock`].
    reported_played: u64,
}

impl Voice {
    pub fn new(fmt: VoiceFormat, fragment_bytes: u32, fragment_count: u32, serial: u64) -> Self {
        Self {
            fmt,
            fragment_bytes,
            fragment_count,
            state: VoiceState::Stopped,
            owner: None,
            serial,
            underruns: 0,
            generation: 0,
            ring: VoiceRing::new((fragment_bytes * fragment_count) as usize),
            conv: Converter::new(fmt.rate),
            underrun_active: false,
            mixed_until: None,
            segments: VecDeque::new(),
            reported_played: 0,
        }
    }

    pub fn capacity(&self) -> u32 {
        self.fragment_bytes * self.fragment_count
    }

    pub fn ring(&self) -> &VoiceRing {
        &self.ring
    }

    pub fn underrun_active(&self) -> bool {
        self.underrun_active
    }

    /// Apply a new format/rate/channel configuration. Only valid while the
    /// voice is idle; queued bytes in the old format are discarded.
    pub fn configure(&mut self, fmt: VoiceFormat) {
        self.fmt = fmt;
        self.conv = Converter::new(fmt.rate);
        self.ring.discard();
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn set_geometry(&mut self, fragment_bytes: u32, fragment_count: u32) {
        self.fragment_bytes = fragment_bytes;
        self.fragment_count = fragment_count;
        self.ring.resize((fragment_bytes * fragment_count) as usize);
        self.conv.reset();
        self.generation = self.generation.wrapping_add(1);
    }

    /// Voice bytes whose frames the audio clock has played by device position
    /// `consumer`. Bytes not yet mixed have not played.
    pub fn played_bytes(&self, consumer: u64) -> u64 {
        match self.segments.front() {
            None => self.ring.consumer,
            Some(s) if consumer <= s.dev_start => s.bytes_start,
            Some(s) => {
                let done = consumer.min(s.dev_end) - s.dev_start;
                let span = s.dev_end - s.dev_start;
                s.bytes_start + (s.bytes_end - s.bytes_start) * done / span
            }
        }
    }

    /// Bytes written but not yet played (OSS `GETODELAY`), including a frame
    /// the converter holds for interpolation.
    pub fn delay_bytes(&self, consumer: u64) -> u64 {
        let held = self.conv.held_frames() * u64::from(self.fmt.frame_bytes());
        (self.ring.producer - self.played_bytes(consumer)).saturating_add(held).min(self.ring.producer)
    }

    /// Bytes that may be written now without exceeding the configured buffer.
    /// Mixed-but-unplayed bytes still count against it, so mixing ahead never
    /// deepens the program's buffer. A frame the converter has taken counts as
    /// consumed, as a sound card's feeder would: otherwise a program that waits
    /// for its whole buffer to be free would wait for data it has not written.
    pub fn free_bytes(&self, consumer: u64) -> u64 {
        let pending = self.ring.producer - self.played_bytes(consumer);
        let by_delay = u64::from(self.capacity()).saturating_sub(pending);
        let by_ring = self.ring.capacity() as u64 - self.ring.queued();
        by_delay.min(by_ring)
    }

    /// Whether every written byte has been mixed and played by the audio clock.
    pub fn drained(&self, consumer: u64) -> bool {
        self.fully_mixed()
            && self.mixed_until.is_none_or(|end| end <= consumer)
            && self.played_bytes(consumer) == self.ring.producer - self.ring.queued()
    }

    /// Whether no queued byte remains to be mixed (it may still be playing).
    pub fn fully_mixed(&self) -> bool {
        self.ring.queued() < u64::from(self.fmt.frame_bytes().max(1)) && self.conv.idle()
    }

    /// Queue PCM. Starts the voice and ends an underrun episode.
    pub fn write(&mut self, data: &[u8]) -> usize {
        let n = self.ring.push(data);
        if n != 0 {
            self.state = VoiceState::Running;
            self.underrun_active = false;
        }
        n
    }

    /// Complete a terminal partial frame with format silence. OSS is a byte
    /// stream; only drain and close turn it into whole frames.
    pub fn pad_terminal_frame(&mut self) {
        let fb = u64::from(self.fmt.frame_bytes().max(1));
        let remainder = self.ring.queued() % fb;
        if remainder == 0 {
            return;
        }
        let padding = (fb - remainder) as usize;
        let fill = [self.fmt.silence_byte(); 8];
        self.ring.push(&fill[..padding]);
    }

    /// `SNDCTL_DSP_RESET`: forget the queue and every unplayed mixed segment.
    pub fn reset(&mut self) {
        self.ring.discard();
        self.conv.reset();
        self.segments.clear();
        self.mixed_until = None;
        self.state = VoiceState::Stopped;
        self.underrun_active = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// End of a completed drain: the next write starts a new stream.
    pub fn stop_after_drain(&mut self) {
        self.conv.reset();
        self.segments.clear();
        self.mixed_until = None;
        self.state = VoiceState::Stopped;
        self.underrun_active = false;
        self.generation = self.generation.wrapping_add(1);
    }

    fn flushing(&self) -> bool {
        self.state == VoiceState::Draining
    }

    fn available(&self) -> u64 {
        if self.state == VoiceState::Stopped {
            return 0;
        }
        self.conv.available(&self.ring, self.fmt, self.flushing())
    }

    /// Whether this voice plays out the frame its converter holds when mixed
    /// from `position`: when draining, or when the clock's floor reaches
    /// the end of the frames it can render without more data. Flush at that
    /// boundary while the tail can still follow the queued audio. A program
    /// that stops writing then hears its last sample and its delay reaches
    /// zero.
    ///
    /// Only while the device still has audio ahead of the clock
    /// (`position > consumer`), so the held tail follows the audio before it.
    /// Once the device has run dry, [`Voice::discard_tail`] drops it instead.
    fn flushes_at(&self, position: u64, consumer: u64, floor: u64) -> bool {
        position > consumer
            && (self.flushing()
                || (self.state == VoiceState::Running && position + self.available() <= floor))
    }

    /// Device frames the converter's tail adds once flushed: what it holds
    /// beyond the frames it can render without more data.
    fn tail_frames(&self) -> u64 {
        if self.state == VoiceState::Stopped {
            return 0;
        }
        self.conv.available(&self.ring, self.fmt, true) - self.renderable()
    }

    /// Device frames renderable without flushing the converter's tail.
    fn renderable(&self) -> u64 {
        if self.state == VoiceState::Stopped {
            return 0;
        }
        self.conv.available(&self.ring, self.fmt, false)
    }

    /// Drop a starved voice's held tail as played, without mixing it. Called
    /// only when the device has run dry. Mixed on its own after silence, the
    /// tail would be a single-sample click, and the device would count the
    /// silence after it as a second underrun. Dropped bytes have no segment,
    /// so they count as played and the voice's delay still reaches zero.
    fn discard_tail(&mut self) {
        let mut scratch = [0i32; 2 * CHUNK_FRAMES];
        while self.conv.render(&mut self.ring, self.fmt, &mut scratch, true) != 0 {}
    }

    /// Device position this voice can reach from `position` before it needs
    /// more data, including a held tail that the floor makes it play out.
    fn horizon(&self, position: u64, consumer: u64, floor: u64) -> u64 {
        if self.flushes_at(position, consumer, floor) {
            position + self.conv.available(&self.ring, self.fmt, true)
        } else {
            position + self.renderable()
        }
    }

    fn note_underrun(&mut self) {
        if !self.underrun_active {
            self.underrun_active = true;
            self.underruns = self.underruns.wrapping_add(1);
        }
    }

    fn record(&mut self, consumer: u64, dev_start: u64, frames: u64, bytes_start: u64) {
        self.retire(consumer);
        let seg = Segment {
            dev_start,
            dev_end: dev_start + frames,
            bytes_start,
            bytes_end: self.ring.consumer,
        };
        self.mixed_until = Some(seg.dev_end);
        if let Some(last) = self.segments.back_mut() {
            // Extending a partly played segment changes its slope and can
            // move the already reported byte position backward.
            if last.dev_start >= consumer && last.dev_end == seg.dev_start && last.bytes_end == seg.bytes_start {
                last.dev_end = seg.dev_end;
                last.bytes_end = seg.bytes_end;
                return;
            }
        }
        if self.segments.len() == MAX_SEGMENTS {
            // Compact the oldest two unplayed segments. Leave a partly
            // played head intact so compaction cannot change its position.
            let start = usize::from(self.segments[0].dev_start < consumer);
            let first = self.segments.remove(start).unwrap();
            let second = &mut self.segments[start];
            second.dev_start = first.dev_start;
            second.bytes_start = first.bytes_start;
        }
        self.segments.push_back(seg);
    }

    /// Drop segments the clock has fully played.
    fn retire(&mut self, consumer: u64) {
        while self.segments.front().is_some_and(|s| s.dev_end <= consumer) {
            self.segments.pop_front();
        }
    }
}

/// The software mixer: a fixed table of voices summed into one device stream.
#[derive(Debug)]
pub struct Mixer {
    voices: Vec<Option<Voice>>,
    next_serial: u64,
    /// Device position past the last frame of any retired orphan's tail.
    retired_until: u64,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

/// Outcome of one mixing pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MixReport {
    /// Device frames committed by this pass.
    pub frames: u64,
}

impl Mixer {
    pub fn new() -> Self {
        let mut voices = Vec::with_capacity(MAX_VOICES);
        voices.resize_with(MAX_VOICES, || None);
        Self { voices, next_serial: 0, retired_until: 0 }
    }

    pub fn voice(&self, idx: usize) -> Option<&Voice> {
        self.voices.get(idx)?.as_ref()
    }

    pub fn voice_mut(&mut self, idx: usize) -> Option<&mut Voice> {
        self.voices.get_mut(idx)?.as_mut()
    }

    pub fn voices(&self) -> impl Iterator<Item = (usize, &Voice)> {
        self.voices.iter().enumerate().filter_map(|(i, v)| v.as_ref().map(|v| (i, v)))
    }

    pub fn voices_mut(&mut self) -> impl Iterator<Item = (usize, &mut Voice)> {
        self.voices.iter_mut().enumerate().filter_map(|(i, v)| v.as_mut().map(|v| (i, v)))
    }

    pub fn is_empty(&self) -> bool {
        self.voices.iter().all(Option::is_none)
    }

    /// Allocate a voice. When every slot is taken, the oldest orphaned tail
    /// gives up its unmixed bytes rather than making the device busy: no
    /// descriptor remains to observe it, and an audio clock that never starts
    /// must not leave `/dev/dsp` unopenable.
    pub fn allocate(&mut self, fmt: VoiceFormat, fragment_bytes: u32, fragment_count: u32) -> Option<usize> {
        let slot = match self.voices.iter().position(Option::is_none) {
            Some(slot) => slot,
            None => self
                .voices
                .iter()
                .enumerate()
                .filter(|(_, v)| v.as_ref().is_some_and(|v| v.owner.is_none()))
                .min_by_key(|(_, v)| v.as_ref().map(|v| v.serial))
                .map(|(i, _)| i)?,
        };
        let serial = self.next_serial;
        self.next_serial += 1;
        self.voices[slot] = Some(Voice::new(fmt, fragment_bytes, fragment_count, serial));
        Some(slot)
    }

    pub fn free(&mut self, idx: usize) {
        if let Some(slot) = self.voices.get_mut(idx) {
            *slot = None;
        }
    }

    /// Release an orphan whose tail is entirely in the device ring, keeping
    /// a record that the device queue still holds its audio.
    pub fn retire_orphan(&mut self, idx: usize) {
        if let Some(end) = self.voice(idx).and_then(|v| v.mixed_until) {
            self.retired_until = self.retired_until.max(end);
        }
        self.free(idx);
    }

    pub fn find_owner(&self, owner: usize) -> Option<usize> {
        self.voices.iter().position(|v| v.as_ref().is_some_and(|v| v.owner == Some(owner)))
    }

    /// Whether a voice other than `except` still has audio in the device ring
    /// past `consumer`. A reset may discard the device queue only when the
    /// queue holds nobody else's audio.
    pub fn others_audible(&self, except: usize, consumer: u64) -> bool {
        self.retired_until > consumer
            || self.voices().any(|(i, v)| i != except && v.mixed_until.is_some_and(|end| end > consumer))
    }

    /// Account audio-clock progress: retire played segments and mark running
    /// voices whose audio has run out as underrunning. Returns a bitmask of
    /// voices whose played position or state changed.
    pub fn observe_clock(&mut self, consumer: u64) -> u32 {
        let mut changed = 0u32;
        for (i, v) in self.voices_mut() {
            v.retire(consumer);
            let starved = v.state == VoiceState::Running
                && v.available() == 0
                && v.mixed_until.is_none_or(|end| end <= consumer);
            if starved && !v.underrun_active {
                v.note_underrun();
                changed |= 1 << i;
            }
            let played = v.played_bytes(consumer);
            if played != v.reported_played {
                v.reported_played = played;
                changed |= 1 << i;
            }
        }
        changed
    }

    /// Mix device frames from `producer` up to the policy target, calling
    /// `commit(position, interleaved_stereo_i16)` for each chunk. `consumer`
    /// is the audio clock's device position; `capacity` bounds the device
    /// ring in frames; `floor` is the lead the clock needs now (at least
    /// [`LEAD_FLOOR_FRAMES`]).
    pub fn mix(
        &mut self,
        consumer: u64,
        producer: u64,
        capacity: u64,
        floor: u64,
        commit: &mut dyn FnMut(u64, &[i16]),
    ) -> MixReport {
        let mut position = producer;
        let mut report = MixReport::default();
        let limit = consumer + capacity;
        if position <= consumer {
            for (_, v) in self.voices_mut() {
                if v.renderable() == 0 && v.tail_frames() != 0 {
                    v.discard_tail();
                }
            }
        }
        loop {
            let floor = consumer + floor.max(LEAD_FLOOR_FRAMES);
            let target = self.target(consumer, floor, position).min(limit);
            if target <= position {
                break;
            }
            let frames = (target - position).min(CHUNK_FRAMES as u64) as usize;
            let mut acc = [0i32; 2 * CHUNK_FRAMES];
            for (_, v) in self.voices_mut() {
                if v.state == VoiceState::Stopped {
                    continue;
                }
                // A write after a gap resumes from any frame the converter
                // still holds; only a tail stranded on a dry device is dropped.
                let flush = v.flushes_at(position, consumer, floor);
                let bytes_start = v.ring.consumer;
                let rendered = v.conv.render(&mut v.ring, v.fmt, &mut acc[..2 * frames], flush);
                if rendered != 0 {
                    v.record(consumer, position, rendered as u64, bytes_start);
                } else if v.ring.consumer != bytes_start {
                    // Priming consumed a frame without emitting one yet.
                    if let Some(seg) = v.segments.back_mut() {
                        seg.bytes_end = v.ring.consumer;
                    }
                }
                if rendered < frames && v.state == VoiceState::Running {
                    v.note_underrun();
                }
            }
            let mut out = [0i16; 2 * CHUNK_FRAMES];
            for (o, a) in out[..2 * frames].iter_mut().zip(acc[..2 * frames].iter()) {
                *o = (*a).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            }
            commit(position, &out[..2 * frames]);
            position += frames as u64;
            report.frames += frames as u64;
        }
        report
    }

    fn target(&self, consumer: u64, floor: u64, producer: u64) -> u64 {
        let mut shortest = u64::MAX;
        let mut longest = producer;
        for (_, v) in self.voices() {
            let horizon = v.horizon(producer, consumer, floor);
            longest = longest.max(horizon);
            if v.state == VoiceState::Running && !v.underrun_active {
                shortest = shortest.min(horizon);
            }
        }
        let wanted = if shortest == u64::MAX {
            longest
        } else {
            shortest.max(floor)
        };
        wanted.min(longest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S16: VoiceFormat = VoiceFormat { format: pcm::PCM_FORMAT_S16_LE, rate: 48_000, channels: 2 };

    fn s16(frames: &[(i16, i16)]) -> Vec<u8> {
        frames.iter().flat_map(|(l, r)| [l.to_le_bytes(), r.to_le_bytes()].concat()).collect()
    }

    fn mix_all(m: &mut Mixer, consumer: u64, producer: u64) -> (u64, Vec<i16>) {
        let mut out = Vec::new();
        let mut at = producer;
        let report = m.mix(consumer, producer, 1 << 20, LEAD_FLOOR_FRAMES, &mut |pos, data| {
            assert_eq!(pos, at);
            at += (data.len() / 2) as u64;
            out.extend_from_slice(data);
        });
        (producer + report.frames, out)
    }

    fn running(m: &mut Mixer, fmt: VoiceFormat, data: &[u8]) -> usize {
        let idx = m.allocate(fmt, 4096, 16).unwrap();
        let v = m.voice_mut(idx).unwrap();
        v.owner = Some(idx);
        assert_eq!(v.write(data), data.len());
        idx
    }

    #[test]
    fn device_format_voice_passes_through_bit_exactly() {
        let mut m = Mixer::new();
        let frames: Vec<(i16, i16)> = (0..1000).map(|i| (i as i16 * 7 - 3000, -(i as i16) * 5)).collect();
        running(&mut m, S16, &s16(&frames));
        let (_, out) = mix_all(&mut m, 0, 0);
        let expected: Vec<i16> = frames.iter().flat_map(|(l, r)| [*l, *r]).collect();
        assert_eq!(out, expected);
    }

    #[test]
    fn formats_and_channel_counts_convert_to_stereo_s16() {
        let mut m = Mixer::new();
        let u8_mono = VoiceFormat { format: pcm::PCM_FORMAT_U8, rate: 48_000, channels: 1 };
        running(&mut m, u8_mono, &[0x80, 0xff, 0x00, 0x90]);
        let (_, out) = mix_all(&mut m, 0, 0);
        assert_eq!(out, [0, 0, 127 << 8, 127 << 8, -128 << 8, -128 << 8, 16 << 8, 16 << 8]);

        let mut m = Mixer::new();
        let be = VoiceFormat { format: pcm::PCM_FORMAT_S16_BE, rate: 48_000, channels: 2 };
        running(&mut m, be, &[0x12, 0x34, 0xff, 0xfe]);
        let (_, out) = mix_all(&mut m, 0, 0);
        assert_eq!(out, [0x1234, -2]);
    }

    #[test]
    fn rates_resample_by_linear_interpolation() {
        // 24 kHz doubles: every second output frame is the midpoint.
        let mut m = Mixer::new();
        let fmt = VoiceFormat { rate: 24_000, ..S16 };
        let idx = running(&mut m, fmt, &s16(&[(0, 0), (100, -100), (200, -200)]));
        m.voice_mut(idx).unwrap().state = VoiceState::Draining;
        let (_, out) = mix_all(&mut m, 0, 0);
        assert_eq!(out, [0, 0, 50, -50, 100, -100, 150, -150, 200, -200, 200, -200]);

        // 96 kHz halves: every second input frame.
        let mut m = Mixer::new();
        let fmt = VoiceFormat { rate: 96_000, ..S16 };
        running(&mut m, fmt, &s16(&[(1, 1), (2, 2), (3, 3), (4, 4), (5, 5)]));
        let (_, out) = mix_all(&mut m, 0, 0);
        assert_eq!(out, [1, 1, 3, 3, 5, 5]);
    }

    #[test]
    fn resampled_length_follows_the_rate_ratio() {
        let mut m = Mixer::new();
        let fmt = VoiceFormat { rate: 44_100, ..S16 };
        let frames: Vec<(i16, i16)> = (0..4410).map(|i| (i as i16, i as i16)).collect();
        let idx = running(&mut m, fmt, &s16(&frames));
        m.voice_mut(idx).unwrap().state = VoiceState::Draining;
        let (end, _) = mix_all(&mut m, 0, 0);
        // 100 ms at 44.1 kHz is 4800 frames at 48 kHz (plus the held tail).
        assert!((4800..=4802).contains(&end), "{end}");
    }

    #[test]
    fn voices_sum_and_clip() {
        let mut m = Mixer::new();
        running(&mut m, S16, &s16(&[(1000, -1000), (30_000, -30_000)]));
        running(&mut m, S16, &s16(&[(234, 1), (10_000, -10_000)]));
        let (_, out) = mix_all(&mut m, 0, 0);
        assert_eq!(out, [1234, -999, i16::MAX, i16::MIN]);
    }

    #[test]
    fn shortest_running_voice_bounds_the_mix_and_floor_overrides_a_laggard() {
        let mut m = Mixer::new();
        let a = running(&mut m, S16, &s16(&[(1, 1); 1000]));
        let b = running(&mut m, S16, &s16(&[(2, 2); 400]));
        // Eager mixing stops at the shorter voice: nothing is committed past
        // a byte either running voice has not supplied.
        let (p, out) = mix_all(&mut m, 0, 0);
        assert_eq!(p, 400);
        assert!(out.iter().all(|s| *s == 3));
        assert_eq!(m.voice(b).unwrap().underruns, 0);

        // The clock reaches 300: the floor (consumer + 256) now exceeds the
        // laggard's horizon, so A keeps playing and B plays silence. Once B
        // is underrunning it no longer bounds the mix, so A's queue is
        // committed eagerly, as for a lone stream.
        m.observe_clock(300);
        let (p2, out) = mix_all(&mut m, 300, p);
        assert_eq!(p2, 1000);
        assert!(out.iter().all(|s| *s == 1));
        assert_eq!(m.voice(b).unwrap().underruns, 1);
        assert_eq!(m.voice(a).unwrap().underruns, 0);

        // B recovers: its next data starts at the current device position,
        // and the underrun episode ends without another count.
        // While A still has 700 frames of lead, B's data waits for A: the
        // shortest running voice bounds the mix.
        m.voice_mut(b).unwrap().write(&s16(&[(2, 2); 100]));
        let (p3, _) = mix_all(&mut m, 300, p2);
        assert_eq!(p3, p2);
        // When the clock nears A's end, the floor commits B alone and A, now
        // empty, records its own underrun.
        m.observe_clock(900);
        let (_, out) = mix_all(&mut m, 900, p2);
        assert_eq!(&out[..2], &[2, 2]);
        assert_eq!(m.voice(b).unwrap().underruns, 1);
        assert_eq!(m.voice(a).unwrap().underruns, 1);
    }

    #[test]
    fn idle_device_is_not_fed_fabricated_silence() {
        let mut m = Mixer::new();
        let idx = running(&mut m, S16, &[]);
        assert_eq!(m.voice(idx).unwrap().state, VoiceState::Stopped);
        m.voice_mut(idx).unwrap().state = VoiceState::Running;
        let (p, out) = mix_all(&mut m, 0, 0);
        assert_eq!(p, 0);
        assert!(out.is_empty());
    }

    #[test]
    fn delay_and_space_follow_the_audio_clock_not_the_mix() {
        let mut m = Mixer::new();
        let idx = m.allocate(S16, 16, 4).unwrap();
        let v = m.voice_mut(idx).unwrap();
        assert_eq!(v.write(&[0; 64]), 64);
        let (p, _) = mix_all(&mut m, 0, 0);
        assert_eq!(p, 16);
        let v = m.voice(idx).unwrap();
        // Mixed but unplayed bytes still count against the program's buffer.
        assert_eq!(v.delay_bytes(0), 64);
        assert_eq!(v.free_bytes(0), 0);
        assert_eq!(v.delay_bytes(4), 48);
        assert_eq!(v.played_bytes(4), 16);
        m.observe_clock(16);
        let v = m.voice(idx).unwrap();
        assert!(v.drained(16));
        assert_eq!(v.free_bytes(16), 64);
    }

    #[test]
    fn appending_resampled_audio_preserves_the_played_position() {
        let mut m = Mixer::new();
        let fmt = VoiceFormat { rate: 44_100, ..S16 };
        let idx = m.allocate(fmt, 1024, 1).unwrap();
        let v = m.voice_mut(idx).unwrap();
        assert_eq!(v.write(&[0; 244 * 4]), 244 * 4);
        let (producer, _) = mix_all(&mut m, 0, 0);

        let consumer = 227;
        m.observe_clock(consumer);
        let v = m.voice_mut(idx).unwrap();
        let played = v.played_bytes(consumer);
        let free = v.free_bytes(consumer) as usize;
        assert_eq!(free, 884);
        assert_eq!(v.write(&vec![0; free]), free);
        let (next_producer, _) = mix_all(&mut m, consumer, producer);
        assert!(next_producer > producer);

        let v = m.voice(idx).unwrap();
        assert_eq!(v.played_bytes(consumer), played);
        assert!(v.delay_bytes(consumer) <= u64::from(v.capacity() + fmt.frame_bytes()));
    }

    #[test]
    fn partial_frames_wait_for_completion_or_terminal_padding() {
        let mut m = Mixer::new();
        let idx = running(&mut m, S16, &[1, 0, 2]);
        let (p, _) = mix_all(&mut m, 0, 0);
        assert_eq!(p, 0, "a partial frame is not mixable");
        let v = m.voice_mut(idx).unwrap();
        v.pad_terminal_frame();
        v.state = VoiceState::Draining;
        let (p, out) = mix_all(&mut m, 0, 0);
        assert_eq!(p, 1);
        assert_eq!(out, [1, 2]);
    }

    #[test]
    fn reset_drops_queue_and_unplayed_segments() {
        let mut m = Mixer::new();
        let idx = running(&mut m, S16, &s16(&[(5, 5); 32]));
        mix_all(&mut m, 0, 0);
        let v = m.voice_mut(idx).unwrap();
        v.write(&s16(&[(6, 6); 8]));
        v.reset();
        assert_eq!(v.delay_bytes(0), 0);
        assert_eq!(v.state, VoiceState::Stopped);
        assert!(!m.others_audible(idx, 0));
    }

    #[test]
    fn allocation_is_bounded_and_reclaims_the_oldest_orphan() {
        let mut m = Mixer::new();
        let mut ids = Vec::new();
        for _ in 0..MAX_VOICES {
            let idx = m.allocate(S16, 1024, 4).unwrap();
            m.voice_mut(idx).unwrap().owner = Some(idx);
            ids.push(idx);
        }
        assert_eq!(m.allocate(S16, 1024, 4), None);
        m.voice_mut(ids[3]).unwrap().owner = None;
        m.voice_mut(ids[7]).unwrap().owner = None;
        assert_eq!(m.allocate(S16, 1024, 4), Some(ids[3]));
    }
}
