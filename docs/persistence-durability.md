# Persistent image durability contract

This describes the current source candidate, not a production release claim.
The [acceptance map](#release-acceptance-map) identifies the relevant test coverage
and its limits.
Existing frozen demos can contain earlier implementations. Do not keep
irreplaceable data only in these experimental computers.

## Ownership and formats

Rust owns the filesystem namespace, POSIX mutations, logical capacity,
journal transactions, image construction and read-time block verification. Host adapters supply positioned byte I/O,
flush, exclusive handles, worker lifecycle and publication of related files.
Rust also decides which files are a saved computer, in what order files are
written, flushed, named and removed, and what to undo after a failure
(`crates/runtime-core/src/saved_computer/`). That includes the activation
records and seals, compaction, and refusing a computer it cannot open. The host opens, lists and
removes files by name under its exclusive lease, and moves their bytes. It
does not know which file is which.

A saved computer's disk is a KIFS v3 volume with a redo journal. Saved
computers from before that format are not opened or converted. The kernel
refuses such a computer and changes none of its files.

Host proxies close ordinary request admission when shutdown starts. Their
own shutdown request remains admissible so the native worker can drain
storage. After worker-realm termination is attempted, remaining filesystem
and HTTP requests reject rather than being silently removed from the pending
map. A retired HTTP bridge refuses new requests before forwarding them to
its former kernel. These are host lifecycle rules, not portable filesystem
policy or a new guest ABI.

Request cancellation does not prove rollback: an operation can have executed
before its transport reply is lost. Callers must not automatically replay
writes merely because shutdown rejected their response promise. Native sync
acknowledgements, shutdown diagnostics and retained ownership still determine
the persistence outcome. Focused Node/browser-proxy regressions and a real
Node journal shutdown/reopen case pass. The real-OPFS shutdown/reopen regression
and native exec-refusal/retry case pass in Chromium, Firefox and WebKit (six
cases, no retries or skips). These scoped results do not establish acceptance
of the constrained WordPress application workloads.

The source candidate stages initial raw imports in a disposable I/O worker.
The host supplies bounded byte windows and OPFS writes; SHA-256 executes in
the existing Rust streaming digest implementation. Composition checks that
expected digest with the same native image module before parsing the staged
image. This removes JavaScript decoded-image hashing from this import path,
not the two passes themselves.

Authenticated asset-download hashes are a separate contract and remain checked
before source EOF can complete. The importer snapshots at most 64 KiB of a
captured producer span before hashing or callbacks; hashing and staging consume
the same owned bytes. A later mutation of an unconsumed producer span must
either leave the original imported bytes intact or fail the pinned identity.
Caller-owned response backings and the bounded decompressor window remain
separate from the transferred 64 KiB windows and fixed native digest state.
No image-sized decoded page buffer or checksum array is introduced.

Source staging success requires consumed input EOF and confirmed handle close.
The composer also retires its source-handle ledger before reporting completion
or a verified cleanup failure. Missing or uncertain close proof retains the
temporary source and its ownership lock; further source staging in that page
is quarantined until page close. A confirmed-closed source can still be removed
while a different source is quarantined. Source corruption/resource errors do
not authorize publication or deletion of an uncertain owner. These are initial
import ownership rules, not changes to live guest sync acknowledgements or a
measured performance claim. Its setup rechecks quarantine after
parent lookup, file creation and module loading, before creating another
directory or dispatching a writer. A refusal before dispatch removes that
healthy file without retiring another source's uncertain ownership.

## Acknowledgements and sync

| Operation | Meaning and boundary |
|---|---|
| Successful guest write | The returned prefix is visible through the live filesystem. Dirty data can remain in a bounded kernel buffer, usually for a second at most, until the kernel writes it back; write success alone is not a sync acknowledgement. |
| Short guest write | Only the returned prefix was accepted. The caller must handle partial progress; memory, logical capacity and host quota are distinct failure sources. |
| Rootfs `fsync` | Rust synchronizes the persistent rootfs mount, including pending inode/timestamp state and buffered data, and invokes the underlying flush operation. This can synchronize more than the selected file. |
| Rootfs `fdatasync` | Currently uses the same implementation as `fsync`, including its error propagation. |
| Rootfs directory `fsync` | Uses the mount sync path, not an independent OPFS directory-flush primitive. |
| Cache eviction | Accepted dirty state is not discarded to make room. Required journal commit/flush or resource failure must be resolved before replacement. |
| Graceful destruction | Attempts persistent sync and closes storage after closing creator admission and draining owners. A resolved destruction request alone is not proof that every shutdown obligation succeeded. |
| Browser flush | Uses `FileSystemSyncAccessHandle.flush()`. This is the browser's acknowledgement, not a proven OS/device power-loss guarantee. |
| Node flush | Uses the file backend's `fsyncSync`. Kandelo's tests do not establish the guarantees of every host filesystem, storage device or power-loss scenario. |

Applications still need their own transaction protocol and write ordering.
A filesystem sync does not make an arbitrary multi-file application update
atomic. An unsynced write might survive an interruption, but survival is not
promised. Closing a browser tab is not a substitute for successful sync.

Callers must inspect `getPersistenceShutdownFailure()` before treating a
shutdown as successful. Browser coordinators must also require
`hasUnconfirmedKernelQuiescence()` to be false before reusing or retiring
storage. An uncertain close retains ownership; a timeout is not permission
to retry a possibly consumed handle or delete its files. Realm termination
can release handles but cannot retroactively acknowledge unsynced data.

HTTP transport shares the kernel's ordinary I/O allowance with filesystem
owners. Admission bounds active host pumps, but a request's deadline alone
does not release its native socket ownership. The source candidate captures
the injected connection identity before yielding. Error retirement resets
only that identity, removes an unaccepted backlog entry and releases its
server references, then closes the host endpoints in one serialized native
entry. If guest `accept` already won, the guest retains its endpoints until
ordinary close. Deferred retirement retains the request until native cleanup
actually executes; kernel-fatal revocation rejects outstanding requests rather
than reporting successful cleanup. This is not a reserved acceptance budget
for arbitrary guest sockets or a promise that I/O admission never returns
`ENOMEM`.

Browser replacement boots serialize behind their predecessor's cleanup. An
uncertain persistent HTTP route barrier quarantines the computer and retains
its actual runtime lease, even if that boot has already been superseded. A
later reboot must not bypass that sticky failure. Closing or
reloading the owning page releases native realm ownership; it does not turn
the failed operation into an acknowledged durable write.

## Compaction and recovery

Normal operation uses the mounted disk and its redo journal. There is no manual
checkpoint action.
The browser acceptance workflow saves a WordPress/MariaDB post and upload,
then restarts and verifies them through ordinary journal recovery. This
does not change the distinction between a successful write and a successful
sync above. Named filesystem checkpoints and restore remain
[future work](future-improvements.md#filesystem-checkpoints-and-restore).

Image exports are separate artifacts, not automatically active saved
computers. Installing a replacement must retain ownership, verify its
bytes and preserve the last bootable generation through publication.

Compaction writes the live contents of the disk to a new volume with its own
seal and journal.
A write or a change of names that finds the redo journal full first moves the
journal's changes into the volume, and then proceeds. That is not
reported as `ENOSPC`; logical filesystem capacity and actual host quota still
produce `ENOSPC`. When the underlying storage refuses a write, flush or truncate for lack of space, the host emits a `storage-capacity` diagnostic once per boot. Logical capacity refusals occur in the kernel.
Activation controls identify the acknowledged writable generation. A valid
older archive is not necessarily a fresh recovery copy. Damage to the latest
activated generation must not silently select stale acknowledged state;
missing proof produces an explicit recovery failure. Abandoned files are
reclaimed only under their ownership locks, after uncertain closes have been
resolved. A failure acknowledgement does not prove no bytes reached storage;
recovery must handle operations whose completion reply was lost.

Recomputing a damaged volume's checksums and seal does not establish fresh
recovery authority. The separate activation controls still identify the
acknowledged generation. A mismatch must fail closed without rewriting that
authority or treating an older generation as the latest durable state.

Opening a saved computer verifies metadata and data blocks when they are used.
It does not read or hash the whole disk. Corruption of an untouched block
can therefore remain undiscovered until that block is read. Demand checking
is not a complete-image scrub, repair replica or backup.

## Capacity and availability

Image metadata remains opaque bytes in Rust. The image-module length probe
and copy borrow the retained bytes without cloning them. Replacing image
capacity, export timestamp and metadata reserves the replacement metadata
before publishing any option, so an admission failure leaves all three intact.
The JavaScript bridge admits metadata decode/encode before allocating its
native transfer buffer, decoded text or JSON result. It has a per-realm
64 MiB modeled-credit pool: each value
has an 8 MiB raw ceiling and a factor-of-12 charge plus traversal/entry credits.
Consequently not every value below the raw ceiling fits. This is a supported
bridge limit, not a native container-format limit or a measured heap ceiling.
Encoding accepts bounded acyclic plain JSON, not accessors, custom prototypes
or conversion hooks. Parsed results and the bridge's retained metadata belong
to their caller or filesystem instance after transient credits are released.
Once a native image load succeeds, the native module owns the input allocation
even if subsequent host metadata decoding refuses admission; the host must
not free the adopted image on that later error. Retrying option changes must
use that image's capacity and metadata, not the previous image's host cache.
Archive-ID bookkeeping refreshes independently of JSON decoding and retries
an unfinished refresh before allocating another archive identity.

Logical filesystem capacity, per-file representability, runtime memory and
origin quota are separate limits. Logical exhaustion is `ENOSPC`;
unrepresentable file growth is `EFBIG`; memory admission can fail with
`ENOMEM`; malformed or damaged storage is not a quota or memory error.
Host quota errors must remain distinguishable from integrity failure and
must not trigger automatic rollback, format conversion or reset.

The kernel reads the namespace and file-block references from the disk as it
needs them; see the
[KIFS v3 design](plans/2026-11-25-disk-backed-rootfs-metadata.md).
Metadata and file data draw from one capacity. The volume grows as records are
written. A volume has no limit on the number of files, so `statvfs` derives it
from the free space: `f_ffree` is how many empty files still fit. `f_files` adds
the inode numbers given out so far. None is used twice, so a deleted file gives
back its space and not its number, and `df -i` shows the numbers used up.
This path covers guest lookup, directory listing, file and symlink reads,
regular-file creation, writes, truncation, sync, hard links, regular-file
rename and unlink, directory and symlink creation, permissions, ownership,
and timestamps. Descriptor-based file metadata changes address the pinned
inode after rename or unlink. Shrinking a sparse file releases the removed
blocks and clears any discarded bytes in its last retained block. Growing it
again exposes zeroes in that range. Open directory descriptions pin their
v3 inodes. Renaming an ancestor updates the paths used for descriptor-relative
lookup. Replacing or removing an open directory detaches its last name.
The descriptor can still stat the original inode until close. Removing the last name, including replacement by rename, keeps
the old inode readable through its open descriptor. Its data remains
charged until the last descriptor or mapping releases it. KIFS records
that inode in an indexed orphan set in the same commit that removes its
last name. Final release removes the marker and reclaims the inode in one
commit. A fresh exclusive writable mount checks this set and finishes
interrupted releases. A read-only open leaves the volume untouched.
A failed reclaim preserves the storage error for sync and stops writes
until the next mount. Logical reclamation makes space reusable inside the
filesystem. Compaction recovers physical space in the backing file.
On a saved computer's disk, opening a deferred file reads its declaration from
the tree. The shared Rust reader verifies declared file or archive
digests and serves ordinary reads and private file mappings. Archive
descriptors in the mounted volume select ZIP members or standalone Zstandard
files. A mismatch returns `EIO`. A program can replace the contents of such a
file by emptying it first (`O_TRUNC`). Changing part of one is not implemented
on a saved disk, and fails with `EROFS`. Host adapter version 9 carries the
resource length with the positioned read, so the first fetch can use bounded
disk staging without enumerating the volume's deferred files at boot.

A quiescent saved computer can export a compact KIFS image
to an empty positioned file on Node or in OPFS. The Rust writer copies
reachable records and checks the CRC32C of each file block it copies. It
writes both superblocks last, after a flush, and reads them back. It does not
read the rest of the copy again. The host returns the physical length
and SHA-256 digest. A failed export leaves the mounted computer authoritative.
A writer with an uncertain published root must reopen before exporting.
The byte-returning API stages the same image on temporary storage
and allocates its result at the compact file length. The copy has no identity
of its own, so another computer can start from it. On Node the temporary file is unlinked after
opening. OPFS uses the existing scratch-file owner lock and orphan cleanup.
Both export APIs leave the original generation active.

The bootable Kandelo disk export uses the live namespace, including
visible journaled writes, to produce a portable `.kandelo-disk` file.
The exported computer boots from its own disk. The original volume and redo
journal continue to back the saved Library computer. The host returns the
length and computes no digest.

### Starting a computer from an image

An image and a disk have the same format, so the disk of a new computer is its
image. A computer that is not saved uses the image in place and keeps its
changes in memory. For a disk, the kernel first checks the image's tree, without
keeping a list of its files in memory. It then commits, in one transaction, the computer's identity
and a capacity of at least 1 GiB, and creates an empty redo journal.

File contents are not read at this point. The kernel compares the CRC32C of a
block each time it reads one from storage, and a program that reads a damaged
block gets `EIO`. An image can also have bytes after the end of a file, in its
last block. Reads stop at the end of the file, and the kernel clears those
bytes before the file grows over them.

Where the bytes come from depends on who owns them:

| Image | Disk |
|---|---|
| In the browser's own storage | The downloaded file itself, renamed |
| From memory or a file that the user owns | A copy |

The activation controls record the image's SHA-256 as the predecessor before
any of this, and name the new pair of files only after both are flushed. An
interrupted start therefore begins again. An existing
computer keeps its own disk, whichever image it is started with. Only a caller
that states the digest of the image gets an error when the disk was made of
another one.

### Which files a computer changed

The kernel tells without the image. A disk notes the latest change time in its
image and the first inode number that is free in it. A change never gets an
earlier change time, even if the host's clock is wrong, so a file with a later
one is not as the image had it. New contents, a new
owner or mode, another name and another link all count. A name that is gone is
not listed.

A directory that moves takes along files that do not change. It gets a mark on
the disk, and everything in it counts as changed. Directories that the kernel
makes for mounts get the change time of the directory they are in, and are no
changes. An image that is made of the computer has neither the note nor the
marks (`crates/runtime-core/src/kifs_v3/image_note.rs`).

A disk from before the note is compared with a fixed instant, which no image of
that time is later than. For a computer from an image that a person exported,
the caller says when the computer was made. On such a disk a directory with a
new owner or mode looks like one that moved, so everything in it is listed. A
change is missed if the host's clock was before March 2026 when it was made.

### A Library computer's files

A new Library computer keeps its disk, `<name>.g<N>.volume` with its redo
journal, and the two activation controls that name them. Nothing else says
whether the disk exists or is complete.

The page makes no changes to the disk. The image is built complete, and a value
that depends on the browser is passed to init at
[each boot](browser-support.md#values-that-the-host-passes-at-each-boot).
Setting up a disk is therefore only the kernel's install. The kernel decides
from the controls whether one ever finished
(`crates/runtime-core/src/saved_computer/`):

| The storage has | Start |
|---|---|
| No disk, or an image and no controls | Install |
| Controls that name the image | An install stopped. Remove the files and install again |
| Controls that name a disk | Open it, whatever else is missing |
| An install's files, but no readable control | Error. Nothing is removed |

A repeated install downloads the image again, because the stopped one may have
changed the bytes in place. A computer that starts from an image it keeps
elsewhere, and whose first record was torn, begins again by itself: nothing was
on its disk yet.

After it mounts the disk, the page reads the machine that the image describes
from the disk's own `/etc/kandelo/demo.json`. The computer's Library record,
`computer.json`, holds one more thing that the disk cannot say: the addresses
of files that load on demand, when the page served them from somewhere else
than the image names. Without it those files use the addresses in the image.

The Library also marks a computer once it has started. The mark only says that
there should be a disk, so a missing one is an error and never a new, empty
computer.

Kandelo wrote a `<name>.disk.json` beside the disk for a short time, and a
`<name>.base.json` before that. A computer that has one opens like any other if
its disk is a KIFS v3 volume; the file is only read for its addresses.

### Computers from an earlier version

Before KIFS v3, a saved computer was an unchanged copy of its image and a
journal of changes to it. Kandelo no longer reads those files. A computer that
has only them does not start, and the error says that an earlier version of
Kandelo saved it. Its files stay as they are: nothing is erased, and no new
disk is made beside them. A user who wants the space back deletes the computer
in the Library.

A computer that an earlier version already converted has a KIFS v3 disk and
opens as before.

### Live writes, synchronization and power failure

On a journaled volume, a successful `write` admits logical quota and
makes the accepted bytes visible in the live mount. Accepted writes
remain buffered until the log drains. Backing-store quota and I/O
errors can surface at that point, including during `fsync`. Failed syncs
leave accepted dirty bytes available for retry while the mount is alive.

The journal holds 4 MiB, and the kernel up to 8 MiB of new blocks and index
pages that only the journal makes durable. When either is full, or memory for
them runs out, the write that needs the room makes a checkpoint:

1. It flushes the journal.
2. It writes the new blocks and pages into the volume file, after everything
   the committed root uses, and flushes the file.
3. It writes a descriptor for an empty journal, bound to the new root, over the
   older of the journal's two descriptors, and flushes it.
4. It writes and flushes the two copies of the new root, one after the other.

A restart that finds the previous root ignores the new descriptor and replays
the journal. One that finds the new root ignores the old descriptor and has
nothing to replay. A failure before step 4 leaves the live files complete and
the journal in force, and the write reports the error. A failure in step 4
leaves it open which root a restart finds, so the mount accepts no more changes.
A checkpoint copies only what changed since the last one. Shared file mappings
are written back by the same rules.

Successful `fsync` means Node's `fsyncSync` or Chromium, Firefox, and
WebKit's OPFS access-handle `flush()` acknowledged the log and its commit
descriptor. Clean shutdown synchronizes pending changes and confirms
both handles closed. These are host acknowledgements. Survival of an
actual physical power loss remains pending qualification.

### Disks without a redo journal

Disks that an earlier version converted can lack a redo journal. They still
open, and publish differently. A mounted KIFS v3 transaction combines adjacent appends in an optional
16 KiB buffer charged to the kernel I/O budget. The first buffered
append attempts admission and falls back to direct writes when memory
is unavailable. The transaction still writes every file block to
positioned storage before returning success.

Within a publication group, the kernel can retain up to 2,048 changed
index keys in an admitted edit map. Ordinary reads see those edits.
Publication builds the corresponding index pages before publishing
either root replica. An operation that outgrows the edit map can
materialize the group during its own transaction. Until publication,
recovery uses the previous durable root. A failed write or partial append
can leave storage beyond that root available for reuse.

KIFS v3 groups publication to amortize the three host flushes required
for a durable root. A successful ordinary `write` makes its returned bytes
visible through the live root. Namespace operations and allocation counters
advance with that root. A worker crash or power failure can lose several
successful, unsynced operations together. Eager v3 published each mutation
before returning success and exposed a smaller window of unsynced work.

A successful guest `fsync` on this volume covers the root containing
that change. To publish pending work, the kernel waits for the host to
acknowledge the appended pages, then each root replica in turn. A clean
sync can return without further I/O. After writing A, syncing successfully, and then
writing B, a crash can recover A or a subsequently published B. This
guarantee depends on the host and device preserving acknowledged flushes.
Tests cover interrupted publication and abrupt worker termination. Physical
power cuts and hosts that reorder or lose acknowledged writes belong to
the [durability follow-up](plans/2026-11-25-disk-backed-rootfs-metadata.md#durability-follow-up).

The next mutation publishes the current group once it has accumulated
64 operations or 1 MiB of appended pages. A metadata operation may
succeed in the live edit map and a later `fsync` can report host
`ENOSPC` during index construction. The previous durable root and
live edits remain available if index construction fails before either
root replica is written. The kernel also publishes by
itself, a second after the first change that is only in memory. A page
that is suspended can delay that timer indefinitely. Explicit synchronization, clean shutdown and
compaction publish pending changes. If flushing appended data fails, the
live root remains available for retry. A failure writing or flushing a
root replica leaves publication uncertain and stops the writer until reopen.

### Physical power-loss qualification

Use a disposable computer and a disposable storage device. Record the
computer model, storage model and firmware, connection, OS build, host
runtime version, and hashes of the candidate kernel, host bundle and image.
The witness needs a separate power source. Record the witness computer and
the independently controlled switched outlet or DC relay used to cut power
to both the test machine and any separately powered storage. Remove battery
backup from the test path, or use a test machine with no battery. Use a
supported electrical switching device sized for the equipment.

Start from a fresh saved computer. Run a guest workload that records
monotonic transaction IDs and hashes, maintains a hard link, and reports the
guest fsync result to the witness. The witness appends the ID, expected
contents and namespace, and received result to its own log and flushes
that log before requesting a post-acknowledgement cut. Also run separate
cuts before the acknowledgement. Record the requested and observed cut
times and the last acknowledgement on the witness. Never send a clean
shutdown during a cut trial.

Repeat across first creation, ordinary journal commits, and forced
checkpoint rotation under disposable storage pressure. After each cut,
boot the same Kandelo build and compare its recovered state with the
witness log. Require every acknowledged transaction to be present, allow
a later unacknowledged transaction only when its complete state is
consistent, and check inode identities, hard-link counts, contents and
space accounting. Reopen again to check that recovery converges. Keep
the full attempt log, including failures and ambiguous results. Repeat
per host and device under qualification.

Process termination and simulated cuts exercise persistence ordering
under the model that successful flushes survive. The physical procedure
tests that assumption on an identified host and device. Qualification
remains pending until an actual cut and verified recovery are recorded.

### Activation and compaction

Each generation of a disk is a volume, a redo journal and a 136-byte KIFG seal
(`<name>.g<N>.volume`, `.volume-redo` and `.volume-seal`). Two activation
controls name the generation in force. The seal binds the predecessor's
sequence, generation, slot, base digest and seal digest, the new slot and a
fresh nonce. Its CRC32C and 28 bytes of that nonce form the expected identity
of the volume, and the redo journal's descriptors bind it to that identity and
the volume's committed root.

Seal versions 4 and 5 say that the generation needs its redo journal; a missing
or unreadable one prevents the mount. Version 4 follows an image, whose record
has a SHA-256 digest, and version 5 follows another generation. Versions 2 and
3 are the same without a journal. Version 1 named SHA-256 volumes from
development builds and is refused.

Compaction flushes the active journal and builds the next generation in
inactive files. Both activation controls must name it before it accepts guest
writes, and only then are the old files removed. Until then the controls
name the old generation, so an interrupted compaction leaves it in force, and
the next one reuses the inactive files. Once either control durably names the
new generation, a restart checks that generation and repairs the other control.
Conflicting controls or an absent active volume fail recovery, and so do
leftover files of a generation without any controls.

Checkpoints never overwrite what an earlier root used, so the volume file
grows. During use, the runtime requests compaction when the file exceeds
both 32 MiB and twice the live allocation. It checks each time it writes
changes back by itself, a second after the first change that is only in
memory (`SavedComputer::tend`), and rests 30 seconds after a failure. An idle
computer writes nothing and has no timer. Compaction copies reachable records
under a new seal. Mutations are held through publication. The running kernel
keeps open descriptions and mapping pins while switching backing files. Once
both controls and the mount select the new volume, the worker closes the
previous handles and removes their files. Compaction requires space
for the candidate alongside the source.

So a disk that fills the last space can never be compacted again. To avoid
that, the kernel asks its host for room when the computer runs and after every
16 MiB that the disk grew. It wants room for two copies of the live data with
64 MiB to spare for each. With less, it compacts if that gives back at least
16 MiB and an eighth of the live data. When there is no room for even one copy,
or storage refused a write, the host hears so (`host_disk_storage`), and hears
again when there is room; the kernel asks every 30 seconds until then. The
Kandelo page shows this with a link to the Library, where computers can be
deleted. It deletes nothing itself.

A browser has no single answer to that question. Chromium refuses to make a file
longer at its real limit, while `navigator.storage.estimate()` still shows free
space there. WebKit makes the file longer, raises the quota if it can, and shows
in the estimate when it cannot. So the host makes the file longer and shorter
again, and looks at both. On Node it asks the directory's file system.

OPFS is local to a browser origin/profile. Browser eviction, explicit site
data removal, private-browsing lifecycle or profile/device loss can remove
it. The source candidate does not promise eviction immunity or a successful
`navigator.storage.persist()` grant. Complete deletion of every record of a
computer cannot be distinguished from a new computer by that same storage
alone. A checkpoint retained only in the same origin is not protection
against complete origin eviction. External export/backups remain necessary.

## Evidence boundaries

### Release acceptance map

The following maps durability obligations to their automated coverage. A test
file is an inventory of coverage, not a claim that its current source has
passed the final release run. Final release validation must identify the exact source revision and
report open workload failures separately from historical evidence.

| Obligation | Coverage and boundary |
| --- | --- |
| Dirty-data visibility and failed writeback | `host/test/saved-computer.test.ts` and `apps/browser-demos/test/saved-computer.spec.ts` cover write, partial-write and flush failures, retained dirty reads, sync errors and reopening. Guest write success and sync success remain distinct. |
| Interrupted disks and journals | `crates/runtime-core/tests/saved_computer.rs` installs, opens and compacts a computer once for every call to the host: the call fails, or power is lost there and unflushed bytes and names survive, are lost or are torn. A checkpoint of a full journal is interrupted the same way, and all files are compared with a model. |
| Computers from an earlier version | The same Rust tests, `host/test/saved-computer.test.ts` and `apps/browser-demos/test/partial-image.spec.ts` check that an older computer is refused and that its files stay. |
| Cancellation and uncertain owners | `host/test/storage-close-ledger.test.ts`, the composer and image-stager client tests and `apps/browser-demos/test/persistent-boot-quarantine.spec.ts` cover draining admitted work, failed close, superseded boots and retained ownership. A timeout never grants reuse authority. |
| Block checking and large images | `crates/runtime-core/src/kifs_v3/tests.rs`, `apps/browser-demos/test/kifs-v3-image.spec.ts`, the boot-I/O tests and `host/test/saved-computer-pressure.test.ts` cover damaged input, demand reads, bounded caches and larger-than-kernel images. Opening a disk is not a complete scrub of untouched blocks. |
| Host quota | Storage fault tests cover injected `ENOSPC` on Node and OPFS. `apps/browser-demos/test/persistent-browser-quota.spec.ts` additionally exercises Chromium's native quota manager. `apps/browser-demos/test/opfs-overlay-storage.spec.ts` asks all three browsers whether there is room, and `apps/browser-demos/test/saved-computer-page.spec.ts` checks the notice on the page. None fills the device's physical disk. |
| Application recovery | `apps/browser-demos/test/resizable-persistence-wordpress.spec.ts` exercises posts, uploaded bytes and stable media URLs with the source route unavailable. Chromium browser-process crashes and Firefox/WebKit page reloads are reported separately. The mixed workload adds namespace changes and a 32 MiB distinct-block working set. Historical workload cohorts do not replace a run of the current source; the manual checkpoint workflow is no longer part of these checks. |
| Persistent POSIX parity | The saved-computer guest fixtures and persistent conformance runners cover namespace, inode, size, mapping and sync behavior. Full current-source release acceptance must identify the exact conformance selection, expected failures and skips rather than treating a demo as POSIX proof. |

### Interpretation

Automated coverage includes Rust transaction/resource fault injection,
Node storage and kernel integration, real OPFS on desktop Chromium,
Firefox and WebKit, journal restart, streamed snapshot recovery, and
publication/ownership cuts. Real-page shell and WordPress SQLite/MariaDB
acceptance must be refreshed against the final ABI-matched products.
Chromium browser-process crashes and Firefox/WebKit page/worker interruption
are different evidence; neither establishes OS power-loss correctness.
Desktop WebKit is not physical iPhone validation.

The Chromium quota-manager cases lower the origin's browser-managed quota
without filling the host disk. An observer records the native OPFS
`QuotaExceededError` on the active KIFS volume. The host reports the
storage-capacity diagnostic and its VFS write call returns `ENOSPC`.
The disk preserves previously durable data through the failed
write and reopening the stored computer after quota is lifted. Shutdown
while quota is still limited can report `ENOSPC`. With the imported source
route blocked, the fixture retries the same write, shuts down cleanly,
and reopens to verify both files. Other engines use injected-quota cases.
The browser-managed override is a Chromium protocol feature.
[Packaged results](measurements/2026-11-27-kifs-stat-cache-associativity.md#compatibility-and-release-scope)

Per-cache limits and kernel page counts are not an aggregate host-memory
bound. A large-image fixture may use more memory while being constructed
than its mounted kernel is allowed. Final workload measurements must state
which producer, kernel, process, image worker and browser owners they include.
Likewise, one boot timing under a concurrent build is an observation, not a
matched performance improvement or a mobile-device acceptance result.

Login-cookie continuity remains deferred by user decision; this document
does not promise browser login persistence. Persistent computers use a stable
HTTP bridge route independent of the fresh boot session, so saved media URLs
can remain usable after reboot without preserving that session's cookies.
