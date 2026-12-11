# OSS virtual channels: several programs play through `/dev/dsp` at once

Status: implemented on this branch
Date: 2026-12-04

## Why

`/dev/dsp` was exclusive. `open_stream()` in
`crates/runtime-core/src/audio.rs` returned `EBUSY` while another stream was
open, or while an exited program's queued tail was still draining. SDL's OSS
backend enumerates devices by opening `/dev/dsp` with
`O_WRONLY|O_NONBLOCK`; a busy device is skipped. A user who started Freeciv and
then `love bytepath/` in the same computer saw LÖVE fail with
`dsp: No such audio device`.

Every OSS program in the image (Freeciv, LÖVE, ffplay, ScummVM, SDL2 demos,
Doom, Quake) should be able to play at the same time without changes to those
programs. FreeBSD solves this in its kernel with virtual channels ("vchans"):
each open gets a channel that looks like an exclusive device, and a feeder
mixes the channels into the hardware stream. Kandelo now does the same.

## Measurements first: where does stutter come from?

Users hear stutter under load. In the browser, PCM goes from a guest
`write()` into the kernel's ring in kernel Memory, then a 2 ms relay timer in
the kernel Worker (`BrowserPcmMirror`) copies it into a bounded buffer the
AudioWorklet reads. Before designing, each worklet underrun was classified
with measurement-only instrumentation: a **late relay** if the kernel ring
held bytes the mirror had not copied yet at the underrun, a **late producer**
if it held none. Every kernel entry was timed, so the kernel Worker's longest
stall around each underrun is known too.

The producer was ffplay playing a 20 s tone through SDL2's OSS backend
(44.1 kHz mono S16, 93 ms buffer), in a partial `shell` image, on Chromium,
Firefox and WebKit, idle and under four loads in the same computer:

| load | Chromium | Firefox | WebKit | longest kernel entry before an underrun |
|---|---|---|---|---|
| idle | 1 (end of tone) | 2 | 1 | 2 ms |
| fork loop | 1 | 1 | 1 | <1 ms |
| CPU (`sha256sum` pipeline) | 1 | 1 | 1 | <1 ms |
| file-heavy (`find /usr \| xargs cat`) | 8, 33 | 25, 23 | 33 | 190 ms – 1.6 s |
| Freeciv started alongside | 4, 2 | 5, 4 | 3 | 195 – 290 ms |

Under load, 106 of 117 underruns (91 %) were late producers; 11 were late
relays. Each one sat behind a single kernel entry of 190 ms to 1.6 s: `read`
over many `/usr` files, `getdents64` walking large directories, and process
launch. During such an entry the kernel Worker can neither run the guest's
`write()` nor relay, and the stall is longer than the producer's whole lead
(46–93 ms), so the ring is simply empty. Fork-heavy and CPU-heavy loads kept
relay gaps at about 5 ms and caused no underruns.

**Placement decision.** Late producers dominate, so a dedicated audio Worker
holding kernel Memory would relay a ring that the stalled kernel Worker
cannot fill: it would not remove these underruns. The mixer therefore lives in
runtime-core and runs in the kernel, like the rest of the PCM core. The
follow-ups the data points to are recorded in
[future improvements](../../future-improvements.md#bound-long-kernel-entries-that-starve-audio):
bound or split those long kernel entries, and consider an OSS mmap fast path.
A larger default lead cannot cover 0.2–1.6 s stalls at acceptable latency.

## Design

### One device stream, many voices

The kernel transport the hosts consume is unchanged in layout. It now carries
one continuous **device stream** with a fixed format: 48 kHz, stereo, signed
16-bit little-endian, in the existing 64 KiB ring. The device configuration is
published when the device goes from closed to open; it never changes while a
program plays, so a host never sees a configuration fence mid-playback.

Each `open()` of `/dev/dsp` allocates a **voice** in
`crates/runtime-core/src/audio/mixer.rs`. A voice owns:

- the program's negotiated format, rate and channel count (U8, S16_LE,
  S16_BE; 8–192 kHz; mono or stereo);
- its fragment geometry and a bounded byte ring of exactly that capacity, in
  the program's own format;
- its played position, delay and free space;
- its running/stopped/draining state, nonblocking flag (on the OFD) and
  underrun count.

`dup()`, `fork()` and surviving `exec()` share the voice, because they share
the open file description. A distinct `open()` gets a distinct voice.

### Conversion and mixing in Rust

`Converter` resamples with linear interpolation in 32.32 fixed point and
expands mono to stereo; a 48 kHz stereo S16 voice passes through bit for bit.
`Mixer::mix` sums the converted voices in 32-bit and saturates to 16 bits. The hosts remain transports: the AudioWorklet and
Node's paced sink consume one device stream and know nothing about programs.
The same Rust runs on Node, in the browser and under Wasmtime.

### When the mix advances

The mix target is

```
max(clock + floor, shortest horizon among running voices)
```

capped at the longest horizon any voice has, and at the ring capacity.
A voice's horizon is the device position its queued data would reach.

- **Eager to the shortest horizon.** Every committed device frame then holds
  real data from every running voice. A lone voice is mixed as soon as it is
  written, so its buffering, latency and stall tolerance are what they were
  with an exclusive device.
- **Floored by the audio clock.** The clock never waits for a slow writer. On
  every reconcile (audio-clock progress) the mixer commits at least
  `LEAD_FLOOR_FRAMES` (256 frames, 5.33 ms) ahead of the clock. A host clock
  that asks for more frames than are queued (Node's paced sink, the legacy
  pull) first mixes what it is about to take, as a sound card interrupt
  would.
- **No fabricated silence.** Nothing is committed past the last frame any
  voice has. An idle device underruns truthfully.

### Latency

The same `dsp_mix_test` tones (2 s, SDL2's two-fragment, 512-frame request)
ran on the production Node worker with the exclusive kernel built at the
same `develop` base and with this kernel, three runs each. Each stream
sampled `GETODELAY` after every write:

| case | kernel | max GETODELAY | min GETODELAY after a write |
|---|---|---:|---:|
| one 48 kHz stream | exclusive | 21.3 ms | 8.8–9.5 ms |
| one 48 kHz stream | mixer | 21.3 ms | 14.4–14.6 ms |
| one 44.1 kHz stream | exclusive | 23.2 ms | 9.5–9.9 ms |
| one 44.1 kHz stream | mixer | 23.2 ms | 16.4–16.6 ms |
| two 48 kHz streams | exclusive | second `open()` fails | — |
| two 48 kHz streams | mixer | 21.3 ms each | 14.1–14.7 ms |
| three streams (2 × 48, 1 × 44.1 kHz) | mixer | 21.3 / 23.2 ms | 14.4–16.7 ms |

The ceiling is unchanged: a stream's latency is still bounded by its own
buffer, because delay and free space count mixed-but-unplayed bytes. Streams
sit fuller between writes with the mixer, so a written sample waits a few
milliseconds longer on average but is further from an underrun. In the
browser, a lone stream's relayed device lead was the same before and after
(99 % of relay ticks at 50–100 ms for ffplay's 93 ms buffer); with Freeciv's
stream mixed in, the lead followed the shorter stream (63–69 % of ticks at
20–50 ms). This is not materially worse than the single-stream path, so the
per-stream-ring alternative was not pursued.

### Per-stream answers

`GETODELAY` is the stream's written-but-unplayed bytes: its unmixed ring plus
its mixed frames the clock has not played, mapped back to the stream's own
bytes through recorded segments. `GETOSPACE` is the configured capacity minus
that delay, so a program's buffer depth is the same as before: mixing ahead
does not let it queue more. `GETOPTR` follows the same played position.
`SYNC`, explicit final close and poll readiness use the stream's own delay
and wake only that stream's waiters. Edge-triggered epoll readiness tracks
the stream's played position, not the device's.

### Settled behaviors

- **Late or underrunning stream.** When the clock floor reaches past a running
  stream's data, that stream plays silence for its gap and records one
  underrun episode; the others keep playing. While underrunning, it no longer
  bounds the eager mix. Its next data starts at the current mix position.
- **Stream opened mid-playback.** Its first sample is placed at the current
  mix position: after the audio already mixed for other streams. That is at
  most the longest other stream's queue (21.3 ms for SDL's default request).
- **Drain and close of one stream.** `SYNC` and explicit final close wait for
  that stream's own data only. Other streams keep playing; the device stays
  running.
- **Reset.** `SNDCTL_DSP_RESET` drops the stream's queue. When no other stream
  (or orphaned tail) has audio in the device queue, the device queue is
  discarded too, exactly as before. With others playing, the stream's
  already-mixed frames (bounded by the shortest running queue) still play.
- **Orphan drain.** A tail left by exit, `CLOEXEC` or forced teardown keeps
  playing, but it is its own voice and never holds the device. Once the whole
  tail is in the device ring, the voice is released. If every voice is taken,
  the oldest orphan gives up its unmixed bytes before an open would fail.
- **Cap.** 16 simultaneous streams (FreeBSD's default `hw.snd.maxautovchans`).
  The 17th open fails with `EBUSY`.
- **Device rate.** 48 kHz. Browsers whose context runs at another rate are
  resampled once more by the worklet, as before.
- **Display.** Audio streams no longer contend, but the KMS console still has
  one display owner. With Freeciv on screen, a second full-screen game (for
  example `love bytepath/`) now gets past audio and stops at
  `SDL2 video initialization failed: kmsdrm not available`. That is the
  display's boundary, not audio's; the browser test pairs Freeciv with a
  headless LÖVE program instead.
- **Fatal sink.** Device-wide, as before: writes and drains fail with `EIO`,
  poll reports `POLLERR`, orphaned tails are discarded.

### The suspected defect

Checked before the change, with a unit test against the old code: a program
that exits with a queued tail kept `/dev/dsp` busy until the audio clock
consumed the tail. With the clock stopped (a page whose audio never started),
1000 reconciles later the device was still `EBUSY`. Confirmed. Under the new
design orphans are mixed into the device ring and release their voice
immediately (`orphaned_tails_never_hold_the_device_while_the_clock_is_stopped`).

### ABI

The program surface, the transport layout and every kernel export are
unchanged, so no version bump and no snapshot change are needed. A second
`open()` now succeeding where it returned `EBUSY` is a behavior change that
existing binaries only benefit from; their ioctl answers keep the same shape
and meaning, now per stream.

### Not done: per-stream volume

`SNDCTL_DSP_SETPLAYVOL`/`GETPLAYVOL` (`0xc0045018`/`0x80045018`) would need
two new ioctl-contract entries. The ioctl contract is part of the base
program surface, and the supported-baseline gate refuses additive changes to
it (`docs/abi-versioning.md`, "Program ABI 56 is the supported baseline").
They belong in the next program baseline or a program extension. Until then
the ioctls fail with `ENOTTY` as before and every stream mixes at full scale.
No SDL backend in the image uses them.

## Rejected

- **A dedicated audio worker.** The measurements above show it would not
  remove the underruns users hear; it would add a Worker per machine.
- **Mix only on clock progress (no eager commit).** It would cut every
  stream's stall tolerance to the floor, even a lone stream's.
- **Each stream in its own device-format ring, summed in the AudioWorklet.**
  The audio thread would learn about programs, and Node would need its own
  summing. Kept as the fallback if the latency numbers had been materially
  worse.
- **Switching the device format to follow a lone stream.** Every second
  open would fence the device generation and click.
