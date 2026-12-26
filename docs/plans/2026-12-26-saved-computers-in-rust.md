# Saved Computers in Rust: Design

Status: **proposed; built in the stack that carries it, and to be reviewed
there.** It is item 5 of moving files and saved computers out of host
TypeScript.

## Goal

A saved computer is a directory of files that hold its disk. Rust already
reads and writes what is inside those files. TypeScript still decides which
file is the disk, in what order files are written, flushed, named and removed,
and what to undo after a failure: about 2,800 lines that ask Rust some thirty
questions through packed byte records.

After this, Rust decides all of it, for every host. The host opens, reads,
writes, flushes, lists and removes files by name.

What does not change:

- **The format.** Every file keeps its name and its bytes. A computer saved by
  an older version opens, and an older version of the same format generation
  opens what this one wrote.
- **The order of writes and flushes**, which is what survives a crash.
- **Which computers are refused.** Doubt about which generation is the latest
  still ends in a refusal, never in an older disk or an empty one.

## The host's part

The kernel names files relative to the computer: `journal`, `activation0`,
`g0.volume`. The host adds its own prefix.

| Import | Answer |
|---|---|
| `host_disk_open(request, name, create)` | later: a handle, or that there is no such file |
| `host_disk_remove(request, name)` | later |
| `host_disk_list(request)` | later: the names |
| `host_disk_len`, `_read`, `_write`, `_flush`, `_truncate`, `_close(handle, ...)` | at once |
| `host_disk_flush_names()` | at once; does nothing where the platform has no such call |
| `host_disk_note(kind, text)` | none; a message for the operator |

The first three answer through `kernel_disk_reply(request, value)`, because
opening a file in browser storage is asynchronous. Node and Wasmtime may
answer as soon as the import has returned. A handle is a number the host
issues. It replaces the three fixed storage slots (15 imports), and the code
that moves files between them.

One thing more is asked of the host, at one point of the boot: to load the
image, which it has configured. Its answer is the same kind of reply.

## The machine

Each operation (open the computer, compact it) is a Rust `async fn` that the
kernel keeps and continues when a reply arrives:

```rust
async fn open(files: &Files, options: Options) -> Result<Disk, Refusal> {
    let mut controls = Controls::open(files).await?;
    ...
}
```

Waiting happens only at the first three imports and at loading the image.
Everything between two waits runs in one kernel entry, so no guest and no
other host event can come between publishing a generation and using it. In
TypeScript this rests on nobody adding an `await`.

Why not a table of facts and effects, as program control uses: many programs
start and end at once, in any order, so there each state must name what may
arrive next. Here one operation runs at a time and waits for one answer at a
time. A table would cut a straight sequence into about forty states and hide
the undo steps, which are what must be reviewed. An `async fn` compiles to
that table.

The executor is one function: poll the only task, then return to the host.
There is no waker and no queue. A second operation is refused while one runs.

### Modules

`crates/runtime-core/src/saved_computer/`:

| Module | Holds |
|---|---|
| `files.rs` | names, handles that close when dropped, the replies |
| `controls.rs` | the two activation records: read, choose, repair, publish |
| `volumes.rs` | KIFS disks: install, open, compact, upgrade from a journal, retire the old files |
| `journals.rs` | the older journals: seals, choosing a generation, conversion, compaction |
| `check.rs` | what the page asks before it opens a computer: does it belong to this image |

The policies in `overlay_generation_policy.rs`, `overlay_seal.rs` and
`overlay_recovery.rs` keep their decisions and lose their packed records and
operation numbers.

### Failure

- Before a generation is named, a failure empties what was written and leaves
  the computer as it was.
- After the first activation record may have changed, a failure stops the
  writer: the kernel refuses further writes and the host is told
  (`host_disk_done`). The next start decides from what the disk holds.
- A file that cannot be closed or removed is reported and left. The next start
  or compaction tries again.

### Compaction

The host has the kernel write its changes back every 2 seconds
(`kernel_disk_maintain`). The journal grows then, so that is when the kernel
compares it with the disk and starts a compaction. It rests 30 seconds after a
failure. A program whose write finds the journal full waits for the same
operation.

## Tests

The fault-injection tests move with the code. In Rust the files are a small
in-memory store with a durable and a volatile side, which can stop at any
call. So instead of the cut points somebody chose, each operation is run once
for every host call it makes: fail that call, or lose power there (keep or
drop each unflushed write), start again, and require the old contents or the
new ones, whole. The existing scenarios stay as named tests.

Beyond that:

- one saved computer per format generation, written by the current release, is
  opened, compacted and upgraded, and compared byte by byte with what the
  TypeScript made of it (once, during development);
- the existing host tests that go through a real kernel stay, on Node and in
  all three browsers;
- the Wasmtime smoke test installs a computer in a directory, writes to it,
  opens it again and compacts it.

## Steps

Each is one pull request that deletes what it replaces.

1. **KIFS disks**: install, open, compact.
2. **Older journals**: open, convert, compact, upgrade. Files have handles, and
   the storage slots go.
3. **The page's check** of a saved computer, in the image module, and the packed
   records.

## To decide in review

- An `async fn` in the kernel, which has none so far.
- Compaction is decided after each writeback, in the kernel.
- When the older journals may go. Every generation of the format is kept here.
  They are about a third of this work.
