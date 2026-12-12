# cpython

CPython 3.13.3, cross-built with upstream's WebAssembly System Interface
configure target (`--host=wasm32-unknown-wasi`) against Kandelo's musl
sysroot, and statically linked. The shell carries it through
`python-browser-bundle` (`/usr/bin/python3`, the standard library in
`/usr/lib/python3.13`).

## Modules upstream's WASI target leaves out

Upstream's configure declares a list of modules unavailable on WASI,
because wasi-libc lacks processes, file locking and the user databases.
Kandelo's libc has them, so two patches let configure's usual checks
decide instead, for this target only:

- `posix-subprocess.patch`: `_posixsubprocess`, and `subprocess` on
  `sys.platform == "wasi"`, when `fork` and `execv` exist.
- `posix-libc-modules.patch`: `fcntl` when `flock` exists; `mmap` and
  `termios` from their header checks; and `pwd`, `grp`, `resource`,
  `syslog`, `_multiprocessing`, `_posixshmem`, `_curses` and
  `_curses_panel` from their usual checks (Emscripten keeps those off: its
  versions are stubs or absent). Meson needs `fcntl` for its
  build-directory lock and `pwd` for `meson install` as root.

`sys.platform` stays `wasi`. `test/posix-modules.test.ts` runs each module
from the `python-browser-bundle` archive on the Node host:

| Module | What the test does |
|---|---|
| `termios` | `tcgetattr`/`tcsetattr` on an `os.openpty()` slave; turns off `ECHO` and `ICANON` and reads one unechoed byte; `ENOTTY` on `/dev/null` |
| `mmap` | Maps a file, writes through the mapping and reads the file back; an anonymous `MAP_SHARED` page written by a forked child |
| `resource` | `RLIMIT_NOFILE` defaults, lowering it and hitting `EMFILE`, a soft limit above the hard one refused, a finite `RLIMIT_AS`, increasing user CPU time for `RUSAGE_SELF`, and zero CPU time for unreaped children |
| `syslog` | `openlog`/`syslog` reach a datagram socket bound at `/dev/log` with the right priority, tag and pid |
| `_multiprocessing` | `multiprocessing` with the fork start method: three children synchronize with Lock and Semaphore, exchange results through Queue, and run tasks in a three-worker Pool |
| `_posixshmem` | `multiprocessing.shared_memory`: a block under `/dev/shm` written by the parent, read and rewritten by a forked child, then unlinked |
| `_curses`, `_curses_panel` | `curses.wrapper` on a 24x80 PTY with `TERM=xterm-256color`: draws text and a panel and leaves the alternate screen |

Curses links `libncursesw`, `libpanelw` and `libtinfow` from the declared
`ncurses` dependency (`CURSES_LIBS`/`PANEL_LIBS` in `build-cpython.sh`).
Terminal types other than the ones compiled into `libtinfow`
(`xterm-256color`, `xterm`, `vt100`, `dumb`) need ncurses' terminfo
database in the image.

Limits that remain, each a platform boundary rather than a package
choice:

- **Shared-memory coherence.** `mmap` `MAP_SHARED` mappings and
  `shared_memory` blocks converge between processes at syscall
  boundaries, not on each store (the same `docs/posix-status.md` entry).
- **`mmap.madvise()`** passes advice to the kernel's `madvise()`:
  `MADV_DONTNEED` zero-fills private anonymous pages, and advice Kandelo
  cannot carry out raises `OSError` (`docs/posix-status.md`,
  `posix_madvise()` / `madvise()`). `resize()` uses `mremap()`.
- **`resource.getrusage()`** reports Kandelo's user and system CPU-time
  estimates for the caller, current thread, and reaped children. The other
  usage fields are zero. See `getrusage()` in [POSIX status](../../../docs/posix-status.md).

`SemLock` uses named POSIX semaphores and requires a host that supports
`kandelo.psync.v1`. The multiprocessing coverage uses the fork start method.

## Object allocator

Upstream's configure turns pymalloc off by default on WASI and Emscripten.
The recipe passes `--with-pymalloc`, so objects of 512 bytes or less come
from CPython's own allocator, as on every other POSIX target. Larger
requests still go to libc `malloc`. On this 32-bit target an arena is
256 KiB of 4 KiB pools. `HAVE_MMAP` and `MAP_ANONYMOUS` are defined, so
each arena is one anonymous `mmap` and is returned with `munmap` when its
last pool empties. The arena lookup table adds 128 KiB of static data.
`sys._debugmallocstats()` reports arenas and pools, and
`PYTHONMALLOC=malloc` selects libc `malloc` for one run.

Measured on 2026-12-09 against the same recipe without the flag (same
kernel, same standard library), on Node 24, Chromium 159, Firefox 159 and
WebKit 27.2. Two workloads: importing 77 standard-library modules without
a bytecode cache, and a JSON, string and dict churn script.

| | Imports | Churn |
|---|---|---|
| Process wall time, ordinary guests, four engines | 1% to 5% shorter | 5% to 10% shorter |
| Mapped address space at exit | 16.4 MiB to 13.2 MiB | 21.1 MiB to 15.3 MiB |
| Highest mapped address | 31.3 MiB to 28.3 MiB | 39.8 MiB to 32.4 MiB |
| `mmap` calls | 3,330 to 4,102 | 1,241 to 984 |
| `munmap` calls | 3,273 to 4,063 | 1,217 to 971 |

The package ships no memory-group variant. One translated by hand for
this measurement ran churn in 9% to 23% less time on Node and Chromium
with pymalloc, and imports within 3% either way, which six rounds could
not tell from no change. Firefox and WebKit were not measured in that mode.

pymalloc does not remove the allocator's kernel traffic. Arenas account
for 40 of the import run's `mmap` calls and 119 of the churn run's. The
rest are libc `malloc` groups for requests above 512 bytes, which musl
maps and unmaps as they fill and empty. Imports make more of those calls
with pymalloc than without it. The extra ones are 128 KiB maps that are
unmapped by the next system call. Without pymalloc, 46 one- and two-page
libc groups were still mapped when the import process exited and could
serve such requests; with it, 2 were. Reducing that traffic is libc work,
not a CPython setting.

## Installed layout

The runtime archive carries an empty `lib/python3.13/lib-dynload`, as
`make install` creates it even when every extension module is built in.
CPython's `Modules/getpath.py` takes that directory as the `exec_prefix`
landmark; without it every launch that did not set `PYTHONHOME` printed
`Could not find platform dependent libraries <exec_prefix>`. With it,
`/usr/bin/python3` finds `/usr` for both prefixes on its own, in a login
shell or not, and the shell sets no `PYTHONHOME`.
