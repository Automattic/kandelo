# stdio read buffer

Kandelo's musl overlay gives read-only stdio streams on seekable files a
larger read buffer, and keeps that buffer across an `fseek` that lands
inside it. This record holds the census that chose the sizes and the
before/after results. The policy itself is documented in
`libc/musl-overlay/src/internal/kandelo_stdio_impl.h`.

## Why

Upstream musl reads a `FILE` through a 1 KiB (`BUFSIZ`) buffer and
discards it on every `fseek`. On Kandelo each guest syscall is a round
trip from the process worker to the kernel worker. A program that reads
through stdio a few bytes at a time pays one round trip per KiB, and a
parser that seeks often re-reads the same bytes after every seek. Starting
one LÖVE game (SNKRX) issued over 50,000 1 KiB reads and about 6,500
seeks; PR #1839 worked around that case inside LÖVE's audio code only.

## Setup

- Mac17,6, 18 cores, 48 GiB, macOS 27.2.1 (26B131), Node 24.22.1,
  Playwright Chromium 159.0.8154.6, Firefox 159.0 and WebKit 27.2
  (Playwright 1.65.2).
- The machine was shared with other agents' builds and browser tests.
  Load averages were 45–55 during the first count runs, about 2 during
  the read-cost curve, and 5–8 during every timing run reported below.
  Each timing run records its own load average next to the samples.
- Base revision `6cb69d76fc` (develop). The "before" libc is that
  revision's sysroot (musl input hash `2ccbad2de66c…`).
- Workload programs: `.context/stdio-census/` in the working checkout
  (`stdio-census.c`, `vorbis-census.c` with stb_vorbis 1.22,
  `lua-census.c` linking the lua 5.2.4 package). Third-party tools come
  from the canonical package recipes. sed 4.9 and m4 1.4.19 were rebuilt
  against the new libc through `cargo xtask build-deps resolve`. gawk,
  coreutils `sort`/`wc` and bash used the same binary in both columns,
  so they measure noise, not the change.
- Counts are lossless per-syscall counts from the Node test kernel
  (main-thread mode, `WASM_POSIX_PROFILE=1`). `lseek` includes
  `_llseek`, which wasm32 musl uses. No workload issued `pread`.
- Timings come from `xtask perf-program` on a census image, with the
  variants interleaved within each round. The value is the guest
  command's wall time, median of 5 rounds (9 for the seek-size
  comparison).

Fixtures: an 8 MiB text file of 80-column lines, a 1 MiB file, 500 files
under 1 KiB, 300 files of 0.5–8 KiB, the 37 Ogg files from SNKRX
(3 MB), and a 1.39 MB Lua file plus 200 small modules.

## Cost of one read

A `read` of N bytes from a regular file, one call per sample:

| Size | Node | Chromium |
|---|---|---|
| 1 KiB | 45–65 µs | 37 µs |
| 4 KiB | 42–46 µs | 39 µs |
| 16 KiB | 52–63 µs | 46 µs |
| 32 KiB | 63–70 µs | 62 µs |
| 64 KiB | 83 µs | 77 µs |
| 128 KiB | 110 µs | 112 µs |
| 256 KiB | 166 µs | 201 µs |

The fixed round trip dominates up to 4 KiB. 64 KiB costs about
1.2 µs per KiB against 37–50 µs per KiB at 1 KiB; 128 KiB saves little
more per KiB and doubles the memory each open stream holds. A refill
after a far seek is mostly wasted, so its size should stay near the
point where the round trip still dominates: 4 KiB.

## Design

This describes the current design, revised on 2026-12-07 to bound memory
(see [Bounding memory](#bounding-memory-2026-12-07)). The syscall-count
and wall-time sections before that one measured the first version, which
grew every stream on a seekable descriptor to a 64 KiB buffer.

- A stream starts with musl's embedded 1 KiB buffer. A refill that fills
  it marks the stream to grow, and the next refill first calls `fstat`.
  Files under 1 KiB never get that far.
- Growth needs a regular file. Pipes, FIFOs, terminals and devices keep
  1 KiB refills, so a process that exits partway through shared input
  consumes no more of it than upstream musl does, and a read from
  `/dev/urandom` asks for no more bytes than musl would. The `fstat`
  preserves `errno`.
- The new buffer is sized to the file. The stream has already read at
  least 1 KiB, so at most `st_size` − 1 KiB remain; it takes the smallest
  of the 3, 7, 15, 31 and 63 KiB buffers that holds them, and a file with
  at most 1 KiB left keeps the 1 KiB buffer. Each size is a whole multiple
  of 1 KiB, so refills stay aligned in the file as musl's are, and each
  allocation fits one mallocng size class. A 64 KiB buffer plus musl's
  8 pushback bytes falls into the next class, 14% larger.
- All allocated read buffers in a process, including released ones kept
  for reuse, stay within 1 MiB. A stream that would exceed it keeps 1 KiB
  refills exactly as upstream musl does and tries again after its next
  full refill, which costs no syscall. WebAssembly memory never shrinks,
  so the budget bounds what stdio buffering can add to a process however
  many streams it holds open.
- On a regular file the stream caches its descriptor's offset in
  `FILE.off`, a field musl 1.2.5 declares and never uses, once an `ftell`
  or `fseek` has queried it. `ftell` answers from it, and an `fseek`
  inside the buffered window only moves the read position, as glibc does
  for read-only streams. Unbuffered streams and streams at end of file
  keep no cache (see the POSIX basis below). A stream that has not grown
  learns the file type with one `fstat` at its first `ftell`, `fseek` or
  in-window `fseek`, so
  a device whose `lseek` succeeds without moving, such as `/dev/urandom`,
  reads fresh bytes after an `fseek` back, as with upstream musl.
- After a seek outside the window, the next refill asks for 4 KiB, and
  each refill that fills its request doubles up to the buffer's size.
- One released buffer of each size is kept for the next stream that
  grows to that size. Without it, mallocng returned each freed buffer to
  the system, and a program that read files one after another paid an
  `mmap` and a `munmap` per file.
- `r+`, `w+`, `a+`, memory and cookie streams keep musl's behavior.
  `setvbuf` with a caller buffer or `_IONBF` is honored and stops growth.
  The resolver's caller-buffered `/etc/hosts` and `/etc/services` streams
  never grow. `freopen` keeps an allocated buffer but returns to 1 KiB
  refills and grows again only on a regular file.

No program-visible ABI changes. `BUFSIZ` stays 1024, `FILE` is an
incomplete type to programs, and side modules carry no libc, so the one
copy linked into the executable manages every stream.
`scripts/check-abi-version.sh` reports the program digest unchanged.

### POSIX basis for the offset cache

XBD 2.5.1 governs moving between handles to one open file description.
Before another handle becomes active, the application must `fflush` or
`fclose` a buffered seekable read stream, and `fflush` drops the cached
offset and the buffered window. The rules need no action for an
unbuffered stream or a stream at end of file, and a `read` or `write`
through the other handle moves the offset without requiring an `fseek`
afterwards. So an unbuffered stream never caches its offset, and a read
that reaches end of file drops both the cache and the window. The first
version cached in both cases; a review found that `ftell` then missed a
`read` or `write` made through the descriptor, and
`examples/stdio_read_buffer_test.c` now checks both. A program that moves
the shared offset through another handle outside these rules leaves the
cache stale. One example is
a fork child that reads the shared descriptor directly while the parent
keeps reading through stdio. glibc has the same property. The rejected
alternative re-queried the offset with `lseek` before every in-window
seek: correct in that misuse case too, but it costs one round trip per
seek. On vorbis that is about 1,100 of the remaining 2,454 syscalls.

## Syscall counts

| Workload | Before: total (read / readv / lseek) | After: total (read / readv / lseek) |
|---|---|---|
| `getc` over 8 MiB | 8,209 (8,194 / 0 / 0) | 147 (130 / 0 / 1) |
| `fgets` over 8 MiB | 8,209 (8,194 / 0 / 0) | 147 (130 / 0 / 1) |
| `fread` 16 B at a time, 8 MiB | 8,209 (8,192 / 2 / 0) | 147 (128 / 2 / 1) |
| `fread` 256 KiB at a time, 8 MiB | 50 (0 / 33 / 0) | 52 (0 / 33 / 1) |
| `prog < file`, `fgets` on stdin | 8,204 (8,194 / 0 / 0) | 146 (130 / 0 / 1) |
| read a 27 B header, `ftell`, skip 64–255 B forward, 8 MiB | 138,199 (0 / 46,062 / 92,122) | 257 (0 / 130 / 111) |
| peek 8 B, seek back, read 32 B, 1 MiB | 98,318 (0 / 32,769 / 65,534) | 36 (15 / 3 / 2) |
| 2,000 random seeks, 32 B each | 4,018 (0 / 2,000 / 2,003) | 4,018 (0 / 2,000 / 2,002) |
| 500 files under 1 KiB | 2,025 (1,000 / 0 / 0) | 2,025 (1,000 / 0 / 0) |
| 300 files of 0.5–8 KiB | 2,292 (1,670 / 0 / 0) | 1,761 (869 / 0 / 269) |
| stb_vorbis: open, decode, 3 seeks, 37 files | 18,178 (6,530 / 428 / 10,749) | 2,454 (539 / 340 / 1,103) |
| Lua: load 1.39 MB + 200 modules | 3,177 (2,068 / 201 / 0) | 1,724 (402 / 201 / 180) |
| `sed -n /x/p`, 8 MiB | 8,205 (8,194 / 0 / 0) | 143 (130 / 0 / 1) |
| `m4`, 2 MiB input | 2,085 (2,056 / 0 / 0) | 66 (35 / 0 / 1) |
| `gawk '{n+=NF}'`, 8 MiB (same binary) | 8,231 (8,194 / 0 / 0) | unchanged |
| `sort -S 32M`, 8 MiB (same binary) | 7,970 (0 / 9 / 0) | unchanged |
| `wc -l`, 8 MiB (same binary) | 51 (34 / 0 / 0) | unchanged |
| bash `while read`, 1 MiB (same binary) | 82,666 (16,520 / 0 / 33,037) | unchanged |

Every workload printed the same checksum or output before and after.
For sed and m4 the full standard output was compared by SHA-256: 316,668
bytes for a substituting `sed`, 2,240,365 bytes for a noisy `m4` input.

## Wall time

Command wall time, median of 5 interleaved rounds:

| Workload | Node | Chromium |
|---|---|---|
| `getc` over 8 MiB | 414 → 184 ms (−55%) | 298 → 60 ms (−80%) |
| `fgets` over 8 MiB | 410 → 170 ms (−58%) | 285 → 47 ms (−83%) |
| `fread` 16 B, 8 MiB | 401 → 167 ms (−58%) | 283 → 48 ms (−83%) |
| `fread` 256 KiB, 8 MiB | 156 → 154 ms | 38 → 40 ms |
| `prog < file` | 416 → 171 ms (−59%) | 293 → 48 ms (−84%) |
| header + short forward skips, 8 MiB | 3,518 → 155 ms (−96%) | 3,207 → 48 ms (−99%) |
| peek, seek back, read, 1 MiB | 2,790 → 168 ms (−94%) | 2,213 → 32 ms (−99%) |
| 2,000 random seeks | 330 → 342 ms (+4%) | 144 → 161 ms (+12%) |
| 500 files under 1 KiB | 243 → 242 ms | 98 → 98 ms |
| 300 files of 0.5–8 KiB | 284 → 271 ms (−5%) | 109 → 101 ms (−8%) |
| stb_vorbis, 37 files | 1,032 → 509 ms (−51%) | 684 → 288 ms (−58%) |
| Lua load | 388 → 336 ms (−13%) | 234 → 182 ms (−22%) |
| `sed`, 8 MiB | 490 → 202 ms (−59%) | 323 → 74 ms (−77%) |
| `m4`, 2 MiB | 350 → 259 ms (−26%) | 186 → 116 ms (−37%) |
| `gawk` (same binary) | 723 → 694 ms | 420 → 427 ms |
| `sort` (same binary) | 462 → 503 ms | 308 → 307 ms |
| `wc -l` (same binary) | 186 → 189 ms | 47 → 47 ms |
| bash `while read` (same binary) | 2,512 → 2,646 ms | 2,112 → 2,072 ms |

The same-binary rows show the run-to-run noise: up to 9% on Node, 2% on
Chromium.

### The seek-heavy cost

Random far seeks with small reads are where a larger refill can lose.
They issue the same syscalls before and after, but each refill moves
4 KiB instead of 1 KiB. A 9-round comparison included a variant whose
post-seek refill was 1 KiB:

| Workload | Before | 4 KiB after seek (chosen) | 1 KiB after seek |
|---|---|---|---|
| 2,000 random seeks, Node | 263 ms | 265 ms | 266 ms |
| 2,000 random seeks, Chromium | 139 ms | 150 ms | 139 ms |
| stb_vorbis, Node | 792 ms | 389 ms | 433 ms |
| stb_vorbis, Chromium | 601 ms | 267 ms | 309 ms |
| header + short forward skips, Chromium | 3,108 ms | 46 ms | 46 ms |

A 1 KiB post-seek refill removes the 8% far-seek cost in Chromium but
nearly doubles vorbis's syscalls (2,454 → 4,372). Its seeks then land
outside a smaller window. Kandelo keeps 4 KiB: the parsers that motivated
this change seek near where they read, and pure random access stays
within 8% of before. The ramp exists so that a seek never triggers a
64 KiB refill, the pattern that slowed one LÖVE game's start when its
stream buffer was 64 KiB. This change was not measured on LÖVE itself.

## Files of 1–3 KiB and streams held open

A follow-up census measured two costs the main census did not isolate.
Each row reads 300 files of one size to the end with `fgets`. The
musl-source row reads all 1,530 `libc/musl/src/**/*.c` files: 81% are
under 1 KiB, 118 are 1–2 KiB, 98 are 2–4 KiB. Times are medians of 7
interleaved rounds at load average 4–6 on Node and 8–11 in Chromium.

| File size | Syscalls before → after | Node | Chromium |
|---|---|---|---|
| 512 B | 1,222 → 1,222 | 184 → 185 ms | 101 → 100 ms |
| 1,023 B | 1,222 → 1,222 | 191 → 184 ms | 85 → 88 ms |
| 1,024 B | 1,222 → 1,523 | 186 → 199 ms (+8%) | 78 → 95 ms (+21%) |
| 1,536 B | 1,522 → 1,823 | 199 → 214 ms (+7%) | 110 → 121 ms (+10%) |
| 2,047 B | 1,522 → 1,823 | 201 → 220 ms (+10%) | 87 → 108 ms (+24%) |
| 2,048 B | 1,522 → 1,823 | 199 → 218 ms (+10%) | 79 → 104 ms (+32%) |
| 3,072 B | 1,822 → 1,823 | 218 → 223 ms (+3%) | 92 → 101 ms (+10%) |
| 4,096 B | 2,122 → 1,823 | 251 → 249 ms | 105 → 105 ms |
| 16 KiB | 5,722 → 1,823 | 432 → 254 ms (−41%) | 210 → 109 ms (−48%) |
| musl sources | 7,187 → 6,743 | 410 → 414 ms | 246 → 245 ms |

A file of 1,024 bytes up to just under 3 KiB costs one more syscall than
before: the seekability `lseek` the stream makes when its first 1 KiB
refill fills. The following refill also transfers up to 64 KiB instead
of 1 KiB. Together that is about 60 µs per file on Node and 80 µs in
Chromium. At 3 KiB the syscall count breaks even; above 4 KiB the
change wins. On the real small-file corpus the gains and losses cancel.

Memory held by streams open at once: open N files of 8 KiB, read 2 KiB
from each with `getc`, keep them all open, then close them and read each
file again one at a time. Memory is the guest's WebAssembly memory,
which never shrinks.

| Streams open | Memory growth before → after | Syscalls before → after | Node | Chromium |
|---|---|---|---|---|
| 1 | 0 → 384 KiB | 28 → 33 | | |
| 16 | 0 → 1.5 MiB | 148 → 219 | 177 → 192 ms (+8%) | 36 → 41 ms (+14%) |
| 64 | 64 KiB → 5.3 MiB | 536 → 813 | | |
| 256 | 320 KiB → 19.6 MiB | 2,086 → 3,159 | 292 → 360 ms (+23%) | 112 → 161 ms (+43%) |

Each open stream that has grown costs about 78–85 KiB of guest memory: the
64 KiB buffer plus allocator rounding. The first one can cost more, since
growth depends on where the kernel's `mmap` region happens to extend; a
fresh small program allocated eight such buffers without growing memory
at all. Closing the streams does not give the memory back to the host,
though later allocations reuse it.

This workload is also the worst case for partial reads. Each pass costs
two `lseek` calls per file after the change: the seekability check, and
the `fclose` that moves the offset back over the unread buffered bytes,
which POSIX requires. Before the change, reading exactly 2,048 bytes left
the 1 KiB buffer empty, so `fclose` had nothing to give back. A program
that reads a different amount before closing would pay that `lseek`
before the change too.

## Bounding memory (2026-12-07)

The first version left each grown stream holding a 64 KiB buffer (about
80 KiB of memory) until `fclose`, with no limit on how many. The
revision described under [Design](#design) adds the 1 MiB budget, sizes
each buffer to its file, uses `fstat` instead of the `lseek` probe, and
rounds buffer sizes to fit the allocator. Same workloads as the previous
section. Times are medians of 7 interleaved rounds: Node at load average
about 5, Chromium at about 10. "64 KiB" is the first version; "now" is
the revision.

| File size | Syscalls: upstream / 64 KiB / now | Node ms: upstream / 64 KiB / now | Chromium ms: upstream / 64 KiB / now |
|---|---|---|---|
| 1,023 B | 1,222 / 1,222 / 1,222 | 202 / 205 / 203 | 73 / 73 / 74 |
| 1,024 B | 1,222 / 1,523 / 1,522 | 207 / 220 / 211 | 73 / 89 / 82 |
| 1,536 B | 1,522 / 1,823 / 1,822 | 209 / 234 / 219 | 85 / 104 / 91 |
| 2,048 B | 1,522 / 1,823 / 1,822 | 223 / 245 / 229 | 82 / 102 / 90 |
| 3,072 B | 1,822 / 1,823 / 1,821 | 229 / 239 / 227 | 92 / 101 / 91 |
| 4,096 B | 2,122 / 1,823 / 1,821 | 219 / 224 / 230 | 102 / 103 / 92 |
| 16 KiB | 5,722 / 1,823 / 1,821 | 348 / 238 / 232 | 214 / 108 / 101 |
| musl sources | 7,187 / 6,743 / 6,743 | 387 / 379 / 374 | 254 / 242 / 240 |

A file of 1–2 KiB still costs one more syscall than upstream, now the
`fstat` rather than the `lseek`. It no longer allocates a buffer or asks
the kernel for 64 KiB, which roughly halves the time it adds.

| Streams open | Memory growth: upstream / 64 KiB / now | Syscalls: upstream / 64 KiB / now | Node ms: upstream / 64 KiB / now | Chromium ms: upstream / 64 KiB / now |
|---|---|---|---|---|
| 16 | 0 / 1.5 MiB / 128 KiB | 148 / 219 / 216 | 154 / 172 / 168 | 36 / 41 / 40 |
| 64 | 64 KiB / 5.3 MiB / 640 KiB | 536 / 813 / 808 | | |
| 256 | 320 KiB / 19.6 MiB / 1.6 MiB | 2,086 / 3,159 / 2,914 | 241 / 296 / 272 | 104 / 153 / 126 |

With 256 streams of 8 KiB files open, 146 grew to 7 KiB buffers before
the budget was spent and the rest kept 1 KiB refills without calling
`fstat`. The 1.6 MiB includes the 320 KiB that upstream musl's `FILE`
structures take. What remains of the slowdown is the `fstat` and the
`fclose` seek-back that POSIX requires for the unread bytes of each grown
stream.

The main census changed little. Sequential 8 MiB reads take 150
syscalls instead of 147, because the largest buffer is 63 KiB rather than
64. The 8-byte peek and 32-byte read workload takes 38 instead of 36.
stb_vorbis takes 2,422 instead of 2,454, and the 300 mixed files 1,759
instead of 1,761. Wall time was within run-to-run noise of the first
version for every census workload on both hosts. A first cut of the
revision used buffer sizes that were not multiples of 1 KiB; the peek
workload's 32-byte records then straddled refills and it took 78
syscalls, which is why the sizes are rounded to 1 KiB.

## Firefox and WebKit (2026-12-07)

The same three builds measured on Playwright Firefox 159.0 and WebKit
27.2, medians of 7 rounds. Firefox ran the three builds interleaved in
one page per round, at load average 2–7. WebKit cannot boot a second
kernel in the harness page ("Kernel worker error during init"), so
every WebKit sample is its own browser launch running one build, with the
build order rotated each round, at load average 5–9. WebKit times
therefore include a fresh engine per sample and compare only with each
other, not with the other browsers. Driver:
`.context/stdio-census/browser-ab.py`.

| Workload | Firefox ms: upstream / 64 KiB / now | WebKit ms: upstream / 64 KiB / now |
|---|---|---|
| `getc` over 8 MiB | 319 / 66 / 65 (−80%) | 367 / 81 / 81 (−78%) |
| `fread` 16 B, 8 MiB | 295 / 54 / 52 (−82%) | 354 / 70 / 71 (−80%) |
| header + short forward skips, 8 MiB | 3,742 / 54 / 54 (−99%) | 4,135 / 76 / 77 (−98%) |
| peek, seek back, read, 1 MiB | 2,649 / 37 / 37 (−99%) | 2,696 / 68 / 65 (−98%) |
| 2,000 random seeks | 169 / 181 / 176 (+4%) | 230 / 262 / 260 (+13%) |
| 300 files of 0.5–8 KiB | 117 / 101 / 102 (−13%) | 153 / 136 / 128 (−16%) |
| stb_vorbis, 37 files | 729 / 307 / 305 (−58%) | 868 / 309 / 340 (−61%) |
| Lua load | 277 / 203 / 195 (−30%) | 328 / 260 / 253 (−23%) |
| 300 files of 1,024 B | 82 / 92 / 91 (+11%) | 111 / 129 / 122 (+10%) |
| 300 files of 1,536 B | 97 / 104 / 102 (+5%) | 121 / 137 / 140 (+15%) |
| 300 files of 2,048 B | 108 / 112 / 127 (+18%) | 123 / 132 / 132 (+7%) |
| 300 files of 3,072 B | 105 / 107 / 106 | 134 / 134 / 137 |
| 300 files of 4,096 B | 124 / 117 / 108 (−13%) | 143 / 134 / 134 (−7%) |
| 300 files of 16 KiB | 228 / 115 / 118 (−48%) | 275 / 142 / 140 (−49%) |
| musl sources | 258 / 253 / 273 | 326 / 290 / 294 (−10%) |
| 16 streams held open | 55 / 53 / 58 | 64 / 69 / 68 (+6%) |
| 256 streams held open | 118 / 145 / 137 (+16%) | 150 / 195 / 180 (+20%) |

Percentages compare now with upstream. Both engines show the shape
Chromium showed: large wins for sequential and seek-near reads, a cost
for files of 1–2 KiB and for hundreds of open streams, and a small cost
for random far seeks. Firefox's 2,048 B and musl-sources rows for the
current build had wide ranges (94–183 ms and 222–376 ms) with the 64 KiB
build's rows inside them, so those two medians are noise rather than a
difference between the builds; the syscall counts for both are the same.
WebKit's random-seek cost (+13%) matches Chromium's (+12%) and is larger
than Firefox's (+4%); its samples for the current build ranged from 168
to 349 ms.

## Review fixes (2026-12-07)

A review of the revision found four defects, each now covered by a check
in `examples/stdio_read_buffer_test.c`:

- `ftell` answered from the cached offset on an unbuffered stream and on
  a stream at end of file. XBD 2.5.1 lets the application use the
  descriptor without `fflush` in both states, so a `read` or `write`
  through it went unseen. Neither state keeps a cache now.
- `fclose(stdin)` returned before releasing a grown buffer, so its
  memory and its share of the budget stayed held for the rest of the
  process.
- The window applied to any descriptor whose `lseek` succeeded. Kandelo's
  virtual devices accept `lseek` without moving, so an `fseek` back on
  `/dev/urandom` replayed the bytes already read. The window and the
  offset cache now need `fstat` to report a regular file: the stream
  makes that call when it grows, or at its first offset query or
  in-window `fseek` if it has not grown.
- `setvbuf` called after reading, which POSIX leaves undefined, freed a
  grown buffer that the read pointers still addressed. It now flushes
  the stream first.

Syscall counts, Node test kernel, before and after the fixes (data
checksums unchanged):

| Workload | Before | After |
|---|---|---|
| header + short forward skips, 8 MiB | 262 | 263 |
| peek, seek back, read, 1 MiB | 38 | 39 |
| 2,000 random seeks | 4,019 | 4,020 |
| stb_vorbis, 37 files | 2,422 | 2,459 |

Each added call is the one `fstat` per stream that learns the file type
before the stream has grown. Sequential reads, the small-file sweep, the
mixed and small file sets and the held-open streams make the same calls
as before. A first version of the fix cached the offset only after the
stream grew; stb_vorbis's early `ftell` calls then each took an `lseek`,
222 more in all, so the first offset query now learns the type instead.

## Follow-ups outside stdio

- At the time of this measurement, gawk sized its own read buffer from
  `st_blksize`. Kandelo's zero triggered 1 KiB `read` calls.
  See the [follow-up measurements](file-block-metadata.md).
- GNU `sort` with default sizing spilled an 8 MiB input into about
  48,000 temporary files (955,101 syscalls); the census used `-S 32M`.
- bash's `read` builtin buffers with `read` and `lseek` itself, not
  stdio: per line one `read`, two `_llseek`, one `sigprocmask` and one
  `ioctl`.
- A `read` costs more the more it asks for, even when the file has less
  left. Reading the last 512 bytes of a file took 92 µs asking for
  64 KiB against 73 µs asking for 1 KiB on Node, and 77 against 61 µs in
  Chromium (lseek plus read, medians of 5 runs of 2,000). The host
  zero-fills an output buffer of the full requested size before every
  `read` (`host/src/kernel-worker.ts`, the `lease.fill(0, …)` for planned
  output writes) and copies back only the returned bytes. A two-entry
  `readv` showed no such difference (Chromium 58 against 60 µs), although
  the kernel zero-fills its own staging buffer of the requested size for
  it. Native kernels copy only the transferred bytes into the caller's
  buffer and never touch the rest.

## Validation

Rerun on develop `398b290e0b`, which moved GL into a GPU worker and adds
the Rust GL driver to the wasm32 sysroot but changes no stdio, `read`,
`lseek` or `fstat` code. The final tree was built through
`./run.sh partial shell` at nice 19:

| Check | Result |
|---|---|
| `host/test/stdio-read-buffer.test.ts` (wasm32 and wasm64) | Passed. |
| libc-test (`scripts/run-libc-tests.sh`) | 306 passed, 0 failed, 17 expected failures, 324 total; `regression/pthread_cond-smasher` passed on retry. |
| Open POSIX (`scripts/run-posix-tests.sh`) | 252 passed, 0 failed, 5 expected failures, 3 skipped, 260 total. |
| Sortix `io`, `stdio`, `malloc` suites and the 68 `basic/stdio/*` tests | 65 and 68 passed, 0 failed. |
| `scripts/check-abi-version.sh` | Program digest unchanged. |
| `scripts/check-vitest-evidence-classes.sh` | Registry and inventory agree. |

The syscall counts and timings in this record were not repeated on
`398b290e0b`.

The same revision on develop `ecc3ad0a15`,
validated through `./run.sh partial shell` (SDK sysroots, kernel and a
narrowed shell image built from this tree) at nice 19, load average
3–11:

| Check | Result |
|---|---|
| `host/test/stdio-read-buffer.test.ts` (wasm32 and wasm64) | Passed, including the four review-fix checks. |
| libc-test (`scripts/run-libc-tests.sh`) | 306 passed, 0 failed, 17 expected failures, 324 total; `regression/pthread_cond-smasher` passed on retry, as before. Run before the last change (type learned at the first offset query); after it, the 9 stdio functional tests and 11 stdio regression tests were rerun and passed. |
| Open POSIX (`scripts/run-posix-tests.sh`) | 252 passed, 0 failed, 5 expected failures, 3 skipped, 260 total. Run before the last change. |
| Sortix `io`, `stdio`, `malloc` suites and the 68 `basic/stdio/*` tests | 65 and 68 passed, 0 failed. After the last change, `io`, `stdio` (62) and `basic/stdio` (68) were rerun and passed. |
| Syscall counts (Node test kernel) | Same data checksums for every workload; counts as in [Review fixes](#review-fixes-2026-12-07). |
| Chromium smoke (`xtask perf-program`, census image rebuilt on this tree, 3 rounds) | `getc` 8 MiB, 256 held-open streams, stb_vorbis and Lua load ran with the expected checksums: 62, 124, 279 and 182 ms. |
| `scripts/check-abi-version.sh` | Program digest unchanged. |
| `scripts/check-vitest-evidence-classes.sh` | Registry and inventory agree. |

The earlier versions were validated against their own sysroots before
the move to develop. Where results differ, the table gives the
revision's.

| Check | Result |
|---|---|
| `host/test/stdio-read-buffer.test.ts` (wasm32 and wasm64) | Passed. The revision adds a check that 40 streams open at once stay within the budget, that each reads the right bytes, and that a stream opened after they close grows again. The original checks also pass against the unchanged libc. A version of the overlay without the `freopen` fix failed its FIFO check, which is how that defect was found. |
| libc-test (`scripts/run-libc-tests.sh`) | First version: 306 passed, 0 failed, 17 expected failures, 1 flaky pass (`regression/pthread_cond-smasher`). Revision, at load average about 21: 301 passed, 0 failed, 17 expected failures, the same flaky pass and 5 timeouts. Rerun, `fflush-exit`, `rewind-clear-error`, `regex-ere-backref` and `regexec-nosub` passed; `execle-env`, which execs `/bin/sh`, timed out again at load 22 and passed with `TEST_TIMEOUT=180`. The stdio tests (`fdopen`, `fscanf`, `ungetc`, `fflush-exit`, `fgets-eof`, `ftello-unflushed-append`, `rewind-clear-error`, `scanf-*`) passed. |
| Open POSIX (`scripts/run-posix-tests.sh`) | First version: 251 passed, 5 expected failures, 3 unsupported. Revision: 252 passed, 0 failed, 5 expected failures, 260 total. In the first version's run, `killpg/1-1` hit a setup race in program-index generation ("package registry changed") and passed on rerun. |
| Sortix (`scripts/run-sortix-tests.sh --all`) | 5,047 passed, 17 expected failures, 50 skipped, for both versions. Both times the same nine tests timed out at load average about 20 (`popen`, `pclose`, `system`, `select` ×2, `poll`, `catopen`, `catgets`, `catclose`) and passed on rerun. `signal/sigaltstack-raise` fails with exit 139 (SIGSEGV) every time. Built against the unchanged libc and run the same way, it also exits 139, so the failure predates this change. |
| `scripts/check-abi-version.sh` | Program digest unchanged. |
| `scripts/check-vitest-evidence-classes.sh` | Registry and inventory agree. |

Not run:

- A full rebuild of every package against the new libc, and the package
  benchmark suites (WordPress/PHP, MariaDB, Erlang) before and after.
  These are planned on develop after this change merges. All ten static
  benchmark programs (`benchmarks/programs/*.c`) link to byte-identical
  binaries with and without this change, and the kernel and host
  adapters are unchanged, so those suites cannot move.
- Sortix suites other than `io`, `stdio`, `malloc` and `basic/stdio` on
  the final tree; all of them passed on the revision before the review
  fixes, as recorded below.
- The browser-hosted conformance wrappers. Firefox and WebKit were
  timed (see [Firefox and WebKit](#firefox-and-webkit-2026-12-07)) but
  ran no correctness suites.
- LÖVE against the new libc. `./run.sh partial shell` relinked a narrowed
  shell image against it, but no test booted that image.
