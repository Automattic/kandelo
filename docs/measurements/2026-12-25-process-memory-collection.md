# Running V8's collector for ended processes — 2026-12-25

## Purpose and conclusion

Building Homebrew formulae inside Kandelo on Linux ran the host out of
memory: the guest daemon reached 11 GB with a handful of processes running.
Each step of such a build starts Ruby, which uses 150–350 MB and exits. This
record measures what the host keeps of ended processes, and what running
V8's collector on request changes.

- **V8 kept about 16 ended processes, whatever their size.** Its next
  collection depends on what JavaScript has allocated, and Kandelo's 4 MiB
  pressure buffer (see the
  [2026-07-28 record](2026-07-28-process-memory-retirement-rss.md)) is one
  size for every process. That was calibrated with 8 MiB children.
- **Running the collector every 256 MiB of ended memory bounds it.** Peaks
  fell by half or more with large children and by a third with 8 MiB ones.
- **It costs 1–2% of the time.** A run takes about 5 ms in the test kernel
  and 9 ms (16 ms at most) in a full machine's.
- **A larger pressure buffer is not a substitute.** Scaled to the ended
  memory, it left peaks two to three times as high, with much more variation.
- **V8's minor collection does not free these memories.**

Browsers are unchanged, since a page can't ask for a collection. So is Bun,
whose own collector call was not measured. Growing the pressure buffer on
either needs measuring in each engine first.

## Environment

Apple Silicon Mac, 18 cores, 48 GB RAM, macOS 27.3, shared with other builds
(load average 13–28). Node 24.22.1. The full machine is Kandelo's CI image
with Homebrew, in Docker's Linux arm64 VM (15.6 GB), limited to 8 CPUs and
4.5 GB.

## Children run in turn, on macOS

`host/test/fixtures/process-memory-reclamation-rss.ts`, sampled after each
wave of 8 children; resident memory in MB.

| Children | Without | With |
|---|---|---|
| 48 of 64 MiB, peak (3 runs) | 2,360 / 2,285 / 1,507 | 629 / 582 / 642 |
| 256 of 8 MiB, peak | 800 | 549 |
| 256 of 8 MiB, growth per child | 0.81 | 0.06 |

A program that starts one child at a time, sampled every 100 ms, compares
the ways to collect. Peak resident memory in MB:

| Way | 20 of 200 MB | 100 of 8 MB | 40 of 60 MB |
|---|---:|---:|---:|
| 4 MiB pressure buffer (before) | 3,778 | 1,300 | 2,559 |
| Buffer as large as the ended memory, up to 64 MiB | 1,653 | 966 | 1,459 |
| The same, up to 256 MiB | 3,154 | 966 | 1,521 |
| Collector every 512 MiB | 1,397 | 977 | 1,256 |
| Collector every 256 MiB | 1,268 | 811 | 1,082 |
| Minor collection every 256 MiB | 3,360 | 1,491 | 3,132 |

Each took 1.6 to 3.0 s, with no trend between them. The collector rows ran
without the pressure buffer; Kandelo uses both.

## Homebrew's guest, on Linux

The daemon's resident memory after each batch, in one machine. The collector
ran without the pressure buffer here too.

| Batch | Without | With |
|---|---|---|
| Started | 1,680 MB | 1,682 MB |
| 8 × `ruby -e 1` | 4,304 MB, 5.6 s | 1,983 MB, 4.5 s |
| 400 subshells | 2,000 MB, 7.1 s | 2,163 MB, 7.4 s |
| 200 `sed` and `cat` pipelines | 2,082 MB, 13.1 s | 2,189 MB, 14.9 s |
| 20 compile-and-links | 2,132 MB, 5.3 s | 2,251 MB, 5.8 s |

The collector ran 54 times over the batches, for 0.47 s in all. With 20 runs
of `ruby` in turn the machine reached 6.6 GB without the change and was
killed; with it, it stayed at 1,952 MB.
