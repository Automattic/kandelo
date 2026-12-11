# File block metadata

Kandelo reports preferred transfer sizes and filesystem allocations from
the inode or backing object. [Backend allocation policies](../architecture.md#file-block-metadata)

## Choosing transfer sizes

The probe wrote 8 MiB to a tmpfs file and timed batches of 512 full sequential
`read` calls over each request size. It rewound between passes over the file,
outside the timed regions. Five sweeps per invocation alternated small-to-large
and large-to-small order, and each host ran two invocations in fresh Kandelo
workers. The reported median is over the ten batch means at each size.
Timing used the guest's monotonic clock and includes worker round trips.
The probe used the normal SDK and `xtask perf-program`, with Node and Chromium
booting the same image and kernel.

The baseline kernel came from revision `35eb7e974`, whose kernel, runtime,
host adapter, libc overlay, and ABI snapshot match the starting revision
`24943e041`. It ran on an Apple Mac15,11 with 14 cores, macOS 27.2.1,
Node 24.22.1, and Chromium 159.0.8154.6. Other builds were active during
the runs. Treat the absolute times and the irregularities at individual
sizes as load-sensitive.

| Read size | Node µs/read | Chromium µs/read |
|---:|---:|---:|
| 1 KiB | 178.08 | 19.33 |
| 4 KiB | 327.83 | 21.39 |
| 16 KiB | 314.47 | 26.74 |
| 32 KiB | 392.88 | 35.86 |
| 64 KiB | 453.49 | 49.89 |
| 128 KiB | 512.24 | 37.72 |
| 256 KiB | 700.25 | 52.30 |

At 32 KiB, the measured cost per KiB was about one seventh of the 4 KiB
cost on Node and about one fifth on Chromium. Larger requests continued
to amortize the round trip. A 32 KiB regular-file preference limits the
cost for callers that allocate a buffer immediately. For 256 concurrent
files, one such buffer per file totals 8 MiB. At 64 KiB it would total
16 MiB. Native Node mounts supply their own preference. Virtual streams,
devices, directories, and generated files use 4 KiB. Their data is
typically consumed in short requests, and 4 KiB also fits the pipe
atomic-write threshold and the PTY queue.

## Package consumers

The source census searched the 285 registry recipes with locally cached
source archives for the field names and portability macros, then inspected
the callers and Kandelo configuration. Recipes sharing a source archive
were scanned once. Repository wrappers and port patches were searched
separately. Findings below describe what the source does with zero.

| Port | Use and effect of zero |
|---|---|
| gawk | `posix/gawkmisc.c` uses the positive preferred size for its input buffer. Zero selects `BUFSIZ`, which is 1 KiB here. The `filefuncs` extension exposes both fields when built. |
| GNU coreutils | `cat`, `cp` and other I/O utilities use the gnulib block-size helper, which substitutes a minimum for zero. `wc -c` uses that helper when deciding how far back from EOF to seek. `du`, `ls -s`, and `stat %b` consume allocated blocks, so zero produces zero reported allocation. `cp --sparse=auto` considers a nonempty file with zero allocations a sparse candidate. Some builds use statx internally. `df` queries filesystem-level capacity via statvfs or statfs. |
| GNU tar | `src/sparse.c` treats a zero block count for a sparse candidate as an entirely empty block map before either seek-based or raw hole detection. |
| GNU findutils | `find -ls`, `%b`, and `%k` display zero allocations. `%S` can produce a zero sparsity ratio for a nonempty file. |
| GNU diffutils | `cmp` and `diff` feed preferred sizes into a common buffer-size calculation. Zero leaves the default size or the other operand's size as the usable input. |
| CPython | `_io.FileIO` selects a preference only when the reported size is greater than one. Pure Python `_pyio` also uses its default at zero. `os.stat_result` exposes both zeros when the fields are configured. |
| GLib | GIO's local file backend reports Unix block size, Unix blocks, and allocated bytes when configured with these fields. `g_file_measure_disk_usage()` adds zero for such an entry when measuring allocated space. |
| Toybox | `du`, `ls -s`, and `stat` use the allocation field directly. `stat %o` prints the preferred size. Some traversal or display checks also use zero in combination with missing mode or identity fields. |
| Git | `on_disk_bytes` multiplies `st_blocks` by 512 where supported. It reports zero for object files and packs with a zero count. |
| Nginx | The file-cache helper uses allocated bytes when they exceed logical length by less than eight preferred I/O blocks. The directory helper uses the greater of allocated bytes and logical length. Both use logical length at zero. |
| MariaDB | InnoDB's file utilities expose the reported block preference and multiply allocation by 512. They see zero in both fields. RocksDB also uses the fields in its allocation logic, and the Kandelo build disables that plugin. |
| PHP, Perl, Tcl, and QuickJS | PHP's stat arrays, Perl's stat lists, Tcl's stat results, and QuickJS's `blocks` expose the values where configured. Tcl's Unix copy falls back to its fixed buffer size when the preference is zero. |
| Node and libuv | The Unix libuv stat conversion copies both fields. Node's `fs.Stats` exposes them directly and reports both zeros to JavaScript when the platform supplies zeros. |
| Rust standard library | Kandelo reuses the Linux `MetadataExt` implementation to expose the raw stat fields through `blksize()` and `blocks()`. The methods return zeros when the kernel supplies zeros. |
| Vim | `memfile.c` uses `st_blksize` as the swap page size when `HAVE_ST_BLKSIZE` is configured and the value is within Vim's 1,048 to 50,000 byte range. Zero retains the 4 KiB default. A larger accepted value increases the granularity of a swap page allocation. |
| CMake's bundled libarchive and libzip | The archive disk writer skips sparse output when the preference is zero. Libzip uses it to align a clone range when that platform feature is enabled. |
| Bash | The optional `stat` loadable reports both values. Maildir's synthesized stat uses the field for its own message count. |

The archived sources also contain structure declarations, configure probes,
other-platform code, tests, and vendored copies of these consumers. Examples
include the LLVM and Rust toolchain sources, util-linux utilities bundled with
the libuuid source, and Zip's platform-specific stat implementations. The
census did not find a registry recipe for rsync. It did not cover Tex Live,
the Composer phar internals, or transitive source fetched outside the scanned
archives.

### Estimated effects beyond gawk

- CPython's pinned build defaults to an 8 KiB buffer for ordinary `open()`
  when the preference is zero. A virtual regular file now selects 32 KiB.
  For a sequential 8 MiB read that fills each buffer, this is about 1,024
  versus 256 data reads and 24 KiB more buffer space per open file. Explicit
  buffering and read patterns that bypass the buffer can change the result.
- Vim can select 32 KiB swap pages in place of 4 KiB pages, an additional
  28 KiB per allocated single page. The effect depends on the configure
  check and when a session uses an on-disk swap file. GNU diffutils can also
  change its buffer size, which depends on both operands and the comparison
  mode. GNU coreutils 9.6's `io_blksize()` has a 256 KiB floor and rounds to
  a multiple of the preference. Its `cat` read size stays at 256 KiB for
  both the old zero and the new 32 KiB.
- The `du`, `ls -s`, `find`, GIO and Git accounting paths can report a
  different allocation for every file with known nonzero blocks. Logical
  sizes in `ls -l` and `du --apparent-size`, and volume totals in `df`, use
  separate fields. Nginx cache accounting can charge more per dense file
  when block allocation exceeds logical length. Its file-cache helper
  still uses logical length for sparse files whose allocation is smaller.
- Sparse archives carry the highest correctness risk where allocation is
  unknown. GNU tar's `--sparse` path can treat a nonempty file with zero
  reported blocks as entirely holes. Truthful counts remove that ambiguity
  for known allocations. Classic stat still returns zero for deferred image
  files and other host-held objects with unknown allocation, so the source
  path predicts that the risk remains there. This audit did not reproduce
  tar's behavior on those objects.

These estimates follow the pinned sources and the backend policy. The gawk
syscall count and the sparse `stat` and `cp` results below were measured.

## Package and ABI checks

The same ABI 56 gawk 5.3.0 binary read the same 8 MiB, 104,858-line file in
both runs. The Node profiling counter recorded 8,193 `read` calls before
and 257 after, including the final EOF read. The guest output was identical.

GNU `stat -c '%s %b'` reported `1048577 2049` before and `1048577 8` after
for a KIFS v3 file containing a single byte written at offset 1 MiB. Its
8 sectors represent one 4 KiB data block. GNU `cp --sparse=auto` preserved
the bytes on both builds, and the candidate copy occupied 8 sectors.
The candidate also reported 8 sectors with `cp --sparse=always`.

Wasm32 and wasm64 probes linked before the change ran on Node and Chromium
through all five stat variants. On the candidate, each call returned
`32768` bytes of preferred I/O and `16408` allocated sectors for the 8 MiB
KIFS boot-image file. That is 2,048 data blocks plus three indirect blocks.
The same probes on a Node host-mounted file returned the native filesystem's
preferred I/O size and allocation. The new host reported an explicit version
mismatch when given the old kernel.

### Workloads after rebasing to develop

Compared develop `cef48e740` and the rebased change `f4849de04` on the same
Mac with Node 24.22.1 and Chromium 159.0.8154.6. Each checkout built its kernel and used
its own host code. Both sides ran the same frozen ABI 56 guest programs and
fixtures to isolate the runtime change. Five pairs alternated which revision
went first. Another worktree had a single compiler job active during the
measurements. The timings apply to these workloads on this machine.

| Workload | Develop median | Rebased median | Range of changes across pairs |
|---|---:|---:|---:|
| gawk, 8 MiB on Node | 631 ms | 310 ms | −51% to −50% |
| gawk, 8 MiB on Chromium | 426 ms | 147 ms | −66% to −65% |
| Nginx and PHP-FPM, one warm `/info.php` request on Node | 9.03 ms | 8.90 ms | −7.0% to +4.8% |
| MariaDB InnoDB, one compressed-table write and read-back on Node | 193 ms | 189 ms | −8.4% to +3.4% |
| Nginx and PHP-FPM, startup and cache check on Chromium | 1,217 ms | 1,214 ms | −4.1% to +1.5% |
| MariaDB InnoDB, startup and compressed-table check on Chromium | 2,999 ms | 2,999 ms | −0.5% to +2.4% |

The gawk timer includes a fresh guest process and excludes image staging and
machine initialization. Gawk counted 104,858 lines on both revisions. A
separate Node profile recorded 8,193 versus 257 reads, including EOF. The
PHP-FPM figure is the median of five run medians, each over 20 warm requests
through Nginx. The MariaDB figure includes launching `mysqltest`, inserting
128 rows, flushing the table, and reading it back. Database initialization is
outside that timed interval. The Chromium app timers include guest service
startup, the requests or SQL checks, and teardown. The app ranges cross zero
on both hosts.

The PHP probe reported a 32 KiB I/O preference and one allocated sector for
a 210-byte file written into the running Node image. The FastCGI cache probe
returned a miss followed by a hit with the same response body on both hosts.
Chromium reported eight sectors for the PHP probe embedded in its image.
The MariaDB probe read back all 128 rows and 262,144 payload bytes on both
revisions and both hosts.
The tablespace reported 393,216 logical bytes on both. Its allocated bytes
went from zero to 393,216 and its preferred I/O size went from zero to 32 KiB.

The full syscall-I/O, stdin-throughput, process-lifecycle, spawn-scratch,
WordPress, and wasm32 and wasm64 MariaDB Aria and InnoDB benchmark suites
were not compared on either host. The app probes used the frozen guest
images after the canonical browser gallery build pulled in a Rust toolchain
rebuild.
The Erlang ring suite is disabled in the benchmark runner.

### Firefox and WebKit correctness checks

Firefox 159 ran gawk, the Nginx/PHP-FPM cache probe, and the MariaDB
compressed-table probe successfully. Firefox and Playwright WebKit 27.2
returned the same block metadata across all five stat calls on both guest
architectures. WebKit also ran gawk successfully. The original combined wasm32
and wasm64 stat run failed to initialize the worker for the wasm64 sample,
which passed by itself on develop and the candidate. With the corrected
preview policy, both architectures passed in two successive rounds on one
WebKit page.

On WebKit, the first app probes stopped at Bash's `fork: Out of memory`
before starting either service, on both revisions. Browser diagnostics
showed worker script requests blocked by cross-origin embedder policy. In
a control run, Vite returned `304` responses without the isolation headers
for revalidated worker scripts, and WebKit reproduced the launch failure.
The benchmark preview now shares the app server's isolation policy and sends
a full response for worker requests. Both app probes passed on Node,
Chromium, Firefox, and WebKit with the same guest memory settings. A child worker
startup error before fork replay now rolls back the launch with `EAGAIN`.

### Paired timings on Firefox and WebKit

Compared `cef48e740`, the same develop revision used for the Node and
Chromium timings, with PR revision `03a1f9750` on the Mac described above.
Each revision used its own kernel and host, with the same frozen guest
binaries and images. Both checkouts used the corrected benchmark preview
policy so they could start forked workers under WebKit. Each observation
used a fresh browser process. Five pairs per workload and engine alternated
revision order. The gawk timer covers the guest command on the 8 MiB input.
The service timings include startup, the application checks and guest
teardown, as in the Chromium probes.

| Browser | Workload | Develop median | Candidate median | Range of changes across pairs |
|---|---|---:|---:|---:|
| WebKit 27.2 | gawk | 530 ms | 151 ms | −76.8% to −66.7% |
| WebKit 27.2 | Nginx/PHP-FPM startup and cache check | 1,460 ms | 1,399 ms | −14.1% to +7.2% |
| WebKit 27.2 | MariaDB InnoDB startup and compressed-table check | 3,554 ms | 3,559 ms | −3.5% to +1.1% |
| Firefox 159 | gawk | 535 ms | 188 ms | −69.7% to −62.7% |
| Firefox 159 | Nginx/PHP-FPM startup and cache check | 1,646 ms | 1,673 ms | −0.8% to +35.8% |
| Firefox 159 | MariaDB InnoDB startup and compressed-table check | 4,356 ms | 4,419 ms | −8.2% to +1.5% |

All 60 observations passed their output checks. Gawk counted 104,858 lines
on both revisions and ran faster in each pair. Every service timing range
crossed zero. Other builds were active during the run, with a one-minute
load average of 7.27 to 26.75 at sample start.

Five more alternating Firefox Nginx/PHP-FPM pairs ran at a one-minute load
average of 5.53 to 6.84. The medians were 1,622 ms on develop and 1,621 ms
on the candidate. Paired changes ranged from −2.9% to +1.8%. All ten runs
passed their cache and metadata checks.

The timings cover these three probes. The full benchmark suites were not
compared on Firefox or WebKit.
