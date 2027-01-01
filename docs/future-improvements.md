# Future Improvements

Technical debt, deferred enhancements, and explicitly documented conformance
gaps. Listing an item here does not imply that the current behavior is fully
supported.

## Browser workspace presentation

The More menu, community links, structured image-progress rows, arbitrary
guest website picker and terminal preview command are documented in
[Browser support](browser-support.md#arbitrary-guest-websites).

### Discover guest listeners without image declarations

An optional listener inventory for Open website should come from authoritative
kernel socket state, not preset names or host port scanning. Respect bind
addresses and connected network membership; do not expose every listener
automatically or imply a public URL or browser-origin isolation.

### Extend structured progress to Rust-internal filesystem checks

The current presentation coalesces explicit host image-progress records while
retaining raw diagnostics. Kernel-internal checks without structured counters
remain ordinary messages. Add stable operation identities and true counters
at those producers instead of guessing percentages or hiding text patterns.
Keep warnings/errors and the bounded raw log available.

### Acknowledged preview requests without a UI terminal

`kandelo-preview` emits a request through the terminal extension; its exit
status cannot acknowledge asynchronous server readiness. A future guest UI
portal could serve detached processes and return an explicit bounded response.
It should not parse ordinary stdout or turn an unimplemented host capability
into apparent success. Keep Node/browser capability boundaries explicit.

### Exchange late peer-connection candidates

`web-libs/kandelo-session/src/peer-connection.ts` currently publishes a single
session description after a maximum three-second ICE gathering wait. Candidates
found later are not exchanged. Preserve bounded startup, but add bounded,
generation-owned incremental candidate signalling or explicit complete-gathering
admission with a timeout. Cover late candidates, cancellation, stale sessions,
and both peer roles. This is not an established cause of the reported
Firefox-to-Chrome failure: a plain WebRTC probe also failed, and the user's
local-network permissions were disabled. Do not request microphone access or
disable browser privacy protections as a substitute for data-only networking.

Activity data also needs progress-aware, bounded transfer scheduling. The
current 16 KiB stop-and-wait protocol needs 556 exchanges for the 9,094,045-byte
Quake shareware archive, against one 120-second preparation deadline. Consider
bounded pipelining and separate setup, inactivity and total-work budgets.
Correlate requests and responses across cancellation/retry: a late old binary
reply must not satisfy a new handshake. Keep exact size and digest checks.
These are concrete protocol follow-ups, not a diagnosed cause of the reported
Quake join failure, which the current exact-link probe reaches before transfer.

## Filesystem checkpoints and restore

Consider named, user-managed checkpoints of a computer's filesystem that can
be browsed and restored later. This is possible future work, deferred from
the current persistence release. Continuous persistence must not require a
manual checkpoint, and filesystem checkpoints would not capture running
processes or their memory.

Design the user workflow and consistency guarantees before implementation.
Explore restoring into a new computer so the current state remains available.
Define how writers are quiesced and flushed, what database consistency is
promised, and how a failed restore preserves the original computer. Keep the
storage policy shared by browser and Node hosts, with appropriate controls
for each host. Bound retained checkpoints and prevent journal compaction
from reclaiming data still referenced by one. Browser-local checkpoints
alone would not protect against origin eviction or device loss.

## ABI modeling and package provenance

### Stable userspace ABI and durable computer upgrades

The product direction is to prioritize a supported stable userspace ABI so
saved computers, including user-compiled programs, can survive application
releases without an archive of every previous kernel and host build. The
baseline of the current program ABI and the tests with frozen programs are
implemented; the complete supported upgrade path is not.
The user approved shipping persistence and its UX first with a prominent
release-bound storage warning. Transactional upgrades and long-lived executable
compatibility are follow-up work, not implemented first-release guarantees.
Agree on the supported baseline and upgrade design before changing admission
policy. Current admission binds programs to both the
program ABI version and its program-surface snapshot digest; kernel-host-only
changes no longer invalidate that digest. Even compatible additions to the
program surface can still require rebuilt programs under exact-digest admission.
Choose an explicit supported baseline and compatibility scope rather than
promising to revive every historical prototype ABI.

The [persistent-program compatibility contract](persistent-program-compatibility.md)
records the implemented format checks and opt-in original-Wasm retention and
re-preparation prototype, along with the remaining transactional-upgrade gates.
The current iteration replaces packaged binaries rather than preparing them at
runtime. User-built forking programs may require rebuilding; their unfinished
instrumentation contract is not promised stable. Automatic preparation and
mandatory original retention are not current release requirements.

The future stage accepts uninstrumented user programs, prepares on demand and
retains protected originals associated with their executable identity and
permissions. An incompatible fork-contract upgrade restores the original and
invalidates derived instrumentation, then prepares again on next use. Eager
preparation is optional. Do not expose execute-only originals through a public
directory, discard user edits, or confuse this prototype with an implemented
automatic upgrade path.

Define independently versioned compatibility boundaries for persistent disk
formats, the userspace ABI, fork instrumentation and loader requirements, and
the kernel-host adapter. Build provenance should remain verifiable without
being confused with a proven incompatible interface. Do not simply remove
the current digest check or relabel incompatible binaries. Establish a
compatibility test corpus of released programs and supported transitions
before admitting them under a new policy.

For packaged software, investigate explicit crash-safe upgrade transactions:
stage verified replacements, reconcile configuration and package ownership,
atomically commit the new system state, and retain rollback until verification.
Preserve user data and make application-specific database migrations explicit.
Quiesce affected processes before activation. If a migration changes data,
rollback needs the matching data state, not merely the old executable files;
do not advertise a safe rollback after an irreversible schema change.
An immutable foundation plus writable state is worth comparing with
package-owned updates, but a transparent whole-root overlay does not repair
an executable ABI mismatch. Whiteouts, modified system files, hard links,
configuration merges, and database schema changes need a defined policy.
The existing persistent journal is bound to its base image and inode/block
identities; it is not a package-level overlay that can safely be replayed on
an arbitrary replacement foundation. Keep those checks. Prefer evaluating
filesystem-level package operations against the current disk before adding a
new root-layer/rebase mechanism with its own identity and merge semantics.

Upgrade acceptance also needs a same-origin reopen test across two real app
builds, not just a page refresh of one build. Saved descriptors and lazy
package references must not become unusable when the app's hashed asset
names or product map change. A stable ABI alone cannot recover an unfetched
archive that its publisher has removed. Define retention for immutable
package artifacts, local materialization, or an explicit managed-package
upgrade before claiming long-lived availability or offline support. Test
previously fetched and never-fetched programs independently, and preserve
user-modified files rather than silently treating them as replaceable packages.

Separating guest web previews onto another origin protects a browser trust
boundary; it does not make old image-supplied privileged host scripts safe
to run on the storage-owning application origin. Loading archived runtimes
would add maintenance and trust obligations and is not the preferred design.
Incompatibility must never silently reset or delete a saved computer.

### Copy files from an old computer into a new one

A computer that was made with another version of Kandelo opens, but none of its
programs run. Its files can be exported and added to a new computer by hand.
Kandelo could do this for the person: "Copy your files into a new computer".

What it takes:

- **Read the old disk without starting anything.** This works today: the kernel
  mounts it, and the page reads its files.
- **Choose what belongs to the person.** That is what they added or changed
  since the computer was made. It needs a comparison with the original image,
  which the kernel refuses for an image of another version
  (`check_declared_abi`). A caller that only reads files should be able to ask
  for it. Images in an old format cannot be opened (`EOPNOTSUPP`), and an
  original image may no longer be available. Then the choice has to be by
  folder, `/home` first.
- **Decide about files that both computers have.** A changed
  `/etc/passwd` or `.bashrc` can hold something the person wants, or undo what
  the new version changed. Never overwrite one silently: keep the new file, put
  the old one beside it and list all of them. Files that were deleted in the old
  computer stay in the new one.
- **Keep owners, modes, times and links.** A ZIP loses most of them. Copy from
  one disk to the other in the kernel, or through an archive that keeps them.
  User and group numbers have to mean the same in both computers. Where the new
  one has other names for them, ask or map them.
- **Leave out programs, and say so.** What a package installed cannot run
  either way. List the packages, so that the person can install them again.
  Programs they compiled themselves have to be compiled again: copy the sources,
  and mark the old binaries. Scripts can be copied like any other file.
- **Leave out data that only an old program can read**, or say that it may need
  a conversion. A database directory is the main case: export it with the old
  version before the update.
- **Copy into a new computer, and keep the old one** until the person deletes
  it. The device needs room for both. If the copy stops halfway, the new
  computer is thrown away, and nothing else has changed.

A first version could copy only `/home`, with a list of what was left out.

### Model semantic ABI transitions in Rust-owned machine-readable data

The checked-in structural ABI snapshot detects covered layout, number,
marshalling, export, and generated-protocol changes, but it cannot prove that
an existing syscall retained the same argument meaning, errno space, blocking
and restart behavior, memory effects, fd/OFD effects, process and signal
effects, or inheritance rules. Tests reduce this risk but are not semantic
classification authority, and developers must not classify a change as
"implementation-only ABI" by declaration.

As more host/kernel behavior moves from TypeScript into Rust, define a
canonical Rust semantic ABI model whose typed primitives describe observable
state transitions. Generate structural metadata and TypeScript protocol views
from that model, restrict ABI-owned mutations to modeled primitives, normalize
and compare old/new transition models automatically, and prove or exhaustively
model-check that implementations refine the declared model. Ordinary
differential and conformance tests should remain supporting evidence. Moving
code into Rust makes ownership and typed modeling easier; Rust by itself does
not provide the proof.

### Ship manual pages for the POSIX interfaces

Images have `man` (mandoc), and packages bring the pages of their programs,
Kandelo's own tools included. There are no pages yet for the POSIX interfaces
that Kandelo implements, the gaps it still has, and its runtime configuration.
Generate or select them from the same ABI-qualified inputs as the images, so
that they cannot describe another kernel.

First find out what the licenses of the upstream POSIX and man-page sources
allow, and decide which pages are generated and which are imported.

### Separate source-only contracts from artifact resolution

Release-inventory review found otherwise source-testable contracts whose
import closures reach the binary resolver, sometimes through type-only
imports or repository-path helpers. The protected source-only checker
correctly refuses those closures; classifying the tests as prepared
preserves coverage but unnecessarily couples them to artifact provisioning.

Extract artifact-independent types/models and repository-path helpers
from artifact-resolution modules where appropriate. Reclassify only after
the canonical import guard and isolated source-only run pass; do not weaken
the guard or treat a mocked call as removal of an imported dependency.
Current examples are `destroy-progress-subscription.test.ts` (it needs only
types of the two hosts), `kernel-realm-destroy.test.ts`, and the session tests
`demo-config`, `gallery-roster` and `tracked-demo-parity`, which take only
`findRepoRoot` from `host/src/shared/binary-resolver.ts`.

### Detect source and ABI changes during long build plans earlier

Persistence development exposed late failures when a running source-only
build plan outlived changes to its kernel inputs or ABI snapshot. The snapshot
participates in library/program cache identities; a source edit can also
invalidate a documentation package's kernel prerequisite. A plan that was
valid when started can therefore finish substantial independent compilation
before rejecting its prerequisite or final program-authority receipts.

Each package of a local build now checks before and after its own build that the
package graph is still the planned one (`require_current_graph_authority` in
`tools/xtask/src/local_build.rs`). That covers manifests, products and the
supported set, not source files or the ABI snapshot.

Consider an explicit immutable input snapshot or an early check of those inputs
before scheduling further nodes and publishing the projection. Report the
changed contract and preserve valid completed cache entries for a fresh plan.
Do not bypass provenance checks, restamp stale sealed packages or silently
mix projections to salvage the old plan. Separately evaluate whether any
cache-key granularity can safely distinguish guest and host ABI additions;
that requires compatibility evidence, not just a desire to avoid rebuilding.
Observation timeouts alone are not evidence that a build stopped or needs
replacement.

## Kernel

### Serve the rest of the system-wide figures

`/proc` has no `/proc/vmstat` and no `/proc/sys`, so `vmstat` and `sysctl`
fail. The memory sizes in `/proc/<pid>/stat` read 0. `/proc/<pid>/maps` leaves
out the program's data and its main stack, because the kernel does not record
them as regions, so `pmap` prints too little. Serve these from kernel-owned
state. The kernel serves what `uptime`, `free` and `w` read, so the toybox
package could ship them. `setpriority()` changes only the calling process, so
`renice -p` on any other process fails with `ESRCH`.

**Files:** `crates/runtime-core/src/procfs.rs`,
`crates/runtime-core/src/syscalls.rs` (`sys_setpriority`),
`packages/registry/toybox/package.toml`

### Define generic noexec mount policy before exposing it

The source/prepared-image exec audit confirms that the current mount-flag
contract declares `ST_NOSUID`, but no `ST_NOEXEC` flag or generic noexec
admission policy. Keeping mount metadata unchanged is not enforcement of a
policy the kernel does not implement. Do not describe noexec as supported.

If noexec mounts are introduced, resolve policy from the actual retained
source backend for pathname exec, saved-descriptor exec and spawn. A procfs
executable link or derived image's storage mount is not source authority.
Check the policy before spawn file actions and revalidate it before commit.
Add Node/browser tests and treat any program-visible constants or behavior
as an explicit supported-ABI decision, not a paired-executable workaround.

### Close the remaining epoll completeness gaps

Epoll is an interface that came from Linux. The
[epoll contract and behavior matrix](epoll.md) records what Kandelo implements.
What is missing:

- **Expose `epoll_pwait2` through the normal platform path.** Add both SDK
  targets' headers and libc wrappers, syscall assignment and metadata,
  marshalling and kernel dispatch. Validate
  timespec precision, invalid arguments, null/infinite and zero timeouts,
  monotonic deadlines, interruption, cancellation, and atomic signal-mask
  restoration. Account for semantic and structural ABI changes normally.
- **Decide about the remaining Linux facilities**, each separately: suspend and
  capability behavior, watch quotas, busy-poll controls, and entropy-pool
  readiness. Record which need
  implementation and which have a demonstrated host boundary, with accurate
  observable behavior. The current unprivileged no-effect `EPOLLWAKEUP` behavior
  does not establish support for system suspend control.

Completion requires kernel and guest regressions, relevant conformance
coverage, Linux reference comparisons, and wasm32/wasm64 execution on Node
and Chromium, Firefox, and WebKit. Update the
behavior matrix and support status only after the corresponding evidence.

### Finish general resource admission and lifecycle hardening

The persistence memory audit exposed broader kernel and host ownership work.
These findings are not prerequisites for an OPFS byte-storage adapter or for
the next persistent WordPress checkpoint. They remain relevant to the broader
whole-system memory acceptance gate in [the durability contract](persistence-durability.md#release-acceptance-map).
This inventory records unfinished work, not demonstrated failures in every
listed path or a claim that existing admission limits bound total memory.

- **WebKit native memory reservation recovery.** WebKit refuses a new memory
  while the memories of ended programs still count against its limit
  ([measurements](measurements/2026-10-23-webkit-memory-construction.md)).
  `fork`, `exec` and `posix_spawn` now wait up to 5 seconds for them, then
  fail with `EAGAIN`
  ([process memory reclamation](browser-support.md#process-memory-reclamation)).
  That depends on when the engine collects, which nothing promises. Do not
  raise ceilings, rely on finalizers for correctness, or report such a refusal
  as a storage failure. A WordPress run on WebKit also stopped answering HTTP
  after its memory had been constructed
  ([ABI 54 follow-up](measurements/2026-10-25-abi54-persistence-acceptance.md#liveness-follow-up-and-remaining-scope)).
  Its cause was not found. Several causes of hanging WebKit Workers have been
  repaired since; repeat that run before looking further.
- **Artifact metadata admission.** ABI marker reads no longer copy every
  function body; focused allocation regressions cover that removal. Full
  artifact-fact catalogs still retain signature, import/export and name
  collections. Shared signatures cloned for many imports can amplify a small
  input, so input/output byte caps are not an aggregate heap bound. Audit
  fallible metadata admission across ordinary artifact consumers separately
  from filesystem cache bounds. If Kandelo ever prepares programs by itself,
  that service must use bounded checks or impose metadata admission first.
  Its reader, which runs in no host yet, is bounded, including nested
  type-count, compact-import and ABI-operator quotas. Native tests deny every
  valid-input catalog allocation and check scalar refusal. The pinned parser's
  malformed-input diagnostics still construct an infallible String/Box; the
  accounting allowance is not an allocator reservation. Preserve this separate
  failure-containment/fallible-diagnostic work, rather than claiming that a
  passing valid-input allocator probe covers all malformed-input OOM paths.
  The general ABI/thread-marker reader also still uses an allocating operator
  control stack for its selected body; removing unrelated-body copies did not
  bound that stack. Preparation uses a separate metered SDK-getter grammar.
  Keep ordinary marker/catalog hardening separate from filesystem cache bounds.
- **Signal queues and handler state.** Process and thread signal queues,
  mask-wait stacks and returned-handler-depth arrays retain ordinary heap
  collections. Prepare capacity before changing a mask or consuming a pending
  signal. Reserve any completion/return storage before accepting the work that
  will need it; handler return must not discover an allocation requirement after
  changing handler depth. Preserve standard-signal coalescing, queued metadata,
  real-time signal ordering and timer notification ownership. Trace each
  caller's refusal/retry behavior rather than treating allocation failure as
  successful delivery or a silently dropped signal.
- **Epoll allocation admission.** Subscriptions are counted but have no limit
  (`INDEX_MEMORY` in `epoll.rs`), and interests, their source lists and
  prepared batches are ordinary vectors. Filesystem-cache pressure must not
  change readiness or signal-mask semantics. Audit these collections, their
  copies and the order of failures before claiming memory bounds for the whole
  system, and keep the full [epoll behavior matrix](epoll.md) during that audit.
- **Wait and wake delivery.** Wait-source arrays, sleeper records and returned
  wake/cancellation cohorts need an ownership and allocation-order audit.
  Cancellation, process teardown and readiness delivery should consume already
  prepared storage or stream results, rather than needing a fresh allocation
  after retiring the authoritative waiter. Preserve execution-generation
  identity, exactly-once completion and retry-target pin release across exec,
  exit, timeout and cancellation. This is distinct from moving host parking
  policy into Rust; neither change should hide or lose a wakeup.
  The kernel's wait engine (`wait_park.rs`, `wait_queue.rs`) keeps maps,
  completion storage and retirement cohorts that still need that review.
  Its Rust ownership does not itself establish aggregate memory admission.
  Preserve native generation checks and process retirement while auditing
  those collections; filesystem payload admission is a separate contract.
- **Timed asynchronous subscriptions.** Repeatedly racing the same pending
  promise against a timeout does not remove the losing promise reactions.
  A slow but healthy operation can therefore retain one callback cohort for
  every timed retry until it finally settles. Audit other long-lived retry
  and cancellation paths for this ownership pattern. Require actual listener
  removal and timer cleanup on timeout as well as successful completion, and
  test many retries against an operation that intentionally stays pending.
- **Terminal input.** Canonical line and cooked-input buffers still use ordinary
  byte vectors. Define truthful admission/backpressure before consuming input
  or producing irreversible echo/control effects. Preserve termios processing
  and retry behavior; replacing the container alone does not establish safety.
- **Host retention and retirement.** Inventory worker/channel registries,
  pending callbacks, timers, transport buffers and retained typed-array views.
  Tie release to the actual last owner and execution generation, including
  partial startup and failed shutdown. A view can retain an entire Wasm
  backing after the nominal computer owner is gone; a missing detach
  acknowledgement must not be mistaken for successful retirement.
  Audit suspended async activations too: clearing an owner's descriptor field
  does not establish release if a pending function still holds its argument
  or local view across an unresolved await. Defer acquiring a backing until
  the awaited prerequisite settles, and keep thin public wrappers synchronous
  when they can directly return an owned promise. Preserve synchronous
  activation/error semantics and terminal late-completion checks; do not use
  presumed engine optimization of dead locals as the release proof.
- **Aggregate evidence.** Shared admission credits are not measured resident
  memory. Count retained capacity, old/new growth overlap, nested payloads,
  allocator overhead and host/engine reservations without double-counting
  aliases. Charging an inline process-table node does not charge its nested
  queues. Measure simultaneous Node/browser process-tree peaks during actual
  workloads before claiming whole-system bounds; kernel page counts alone
  cannot establish that claim.

Validate refusal before publication, preservation of accepted work, retry after
reclaim and final-owner release. Include forced allocation failure at lifecycle
boundaries and Node/browser integration, not only container unit tests.
File-backed mapping snapshots, dirty-byte coherence and persistence transport
buffers remain directly storage-related; their work stays in the persistence
plan rather than being deferred by this general-hardening inventory.

**Files:** `crates/runtime-core/src/signal.rs`,
`crates/runtime-core/src/process.rs`, `crates/runtime-core/src/terminal.rs`,
`crates/runtime-core/src/wait_queue.rs`, `crates/runtime-core/src/wait_park.rs`,
`crates/runtime-core/src/epoll.rs`, `crates/wasm-artifact/src/facts.rs`,
`host/src/kernel/driver.ts`, `host/src/program/main.ts`,
`host/src/shared/runtime-memory-profile.ts`

### Apply partial-failure lessons across kernel subsystems

Mapped-file writeback exposed two useful audit patterns: retrying an old
whole-page buffer can overwrite a newer descriptor write, and comparing
only the latest file size can miss a shrink followed by regrowth. The
broader follow-up is to audit similar ownership and retry boundaries in
queues, transports and lifecycle transitions. These are audit questions,
not evidence that those other subsystems have the same defects.

- **Record accepted progress before another fallible step.** A short write
  or partially delivered batch must retire exactly the accepted prefix.
  Retry only unfinished work; do not replay completed effects or replace
  newer state with a stale snapshot. Test failure after partial success,
  an intervening update by another owner, and then retry.
- **Preserve destructive transitions, not just final state.** Equal sizes
  or a changed generation number do not describe which bytes or resources
  became invalid. Record invalidation when it happens, before later growth
  or reuse can hide it. Audit truncate/regrow, exec, identifier reuse and
  cancellation boundaries for stale references and delayed completions.
- **Prepare the failure and completion paths too.** Reserve bookkeeping
  before accepting work or publishing ownership. Cleanup, cancellation
  and retry must not require a new allocation merely to discover pending
  work or release a pin. Prefer bounded scratch space and streaming walks
  where a temporary collection could fail after authoritative mutation.
- **Track provisional owners through cleanup.** Register a resource as
  soon as it is acquired, before an awaited validation or final publication
  can fail. An empty active-owner field does not prove provisional handles
  were closed. A logged close failure must remain an explicit unproven
  obligation; later cleanup must not acknowledge success merely because
  the original wrapper was forgotten. Audit worker construction, file
  handles and callback registration for the same ownership gap.
- **Stop admission and drain creators before final closure.** An operation
  awaiting a resource can acquire it after shutdown starts. Mark retirement
  before awaiting anything, reject new work, and account for already
  accepted operations until their resources are closed or their cleanup
  failure is retained. Closing only the currently published owners is not
  enough. Audit asynchronous worker startup, transport setup and device
  attachment; test shutdown while acquisition is still pending.
- **Bind retirement evidence to the exact owner.** A startup error is not
  proof that resource cleanup finished, and requesting worker termination
  is not a storage-close acknowledgement. Associate completion with the
  worker and execution generation that own the resources. Reject stale,
  malformed, failed or missing acknowledgements rather than releasing
  exclusive ownership on a timeout. Define separately what an explicit
  recovery procedure can safely do when closure remains unproven.
- **Recheck cleanup failures after callbacks finish.** Reentrant cleanup
  or a callback that catches an inner close error can create a new failure
  during the cleanup sweep. Preserve that failure and check it after all
  close attempts, not only before the sweep. A later no-op or repeated
  cleanup call must not turn an unproven close into success. Include
  swallowed errors, nested cleanup and late acquisition in lifecycle tests.
- **Test physical allocation failure as well as budget refusal.** An
  admission credit is not an allocation guarantee. Exercise both cuts,
  old/new allocation overlap, rollback before publication, and successful
  retry after reclaim. Repeated startup failure, shutdown and same-page
  reboot should also verify final-owner release on Node and each browser
  engine; a passing logical counter alone does not prove memory release.

The remaining storage-specific ownership work stays in the
[durability contract](persistence-durability.md); this cross-system audit must not
become a new prerequisite for delivering the persistent demo.

The storage-specific implementation and regression examples are
`host/src/kernel/storage-close-ledger.ts`, `host/test/storage-close-ledger.test.ts`
and `apps/browser-demos/test/saved-computer.spec.ts`. Use them as
starting points for the broader audit, not as evidence that unrelated
subsystems already satisfy these rules.

### Wake a program that waits for room when the room is there

A parent hears that its child has ended before the child has left their memory
group. If the group is full until then, a fork, a new thread or more memory
waits (`group_room.rs`). The kernel looks again every millisecond. It knows the
moment when the child's place comes back (`group_place`, `release_group_thread`),
so it could make the waiting call due then. A look after a time would still be
needed for a Worker that never leaves. Test: `room` in
`host/test/support/grouped-programs.ts`, and a count of the looks.

**Files:** `crates/runtime-core/src/group_operation.rs`,
`crates/runtime-core/src/group_room.rs`

### Publish files from the host atomically

`writeFileToVfs` on both hosts resolves once the kernel has the file on a saved
computer's disk. It writes into the destination (`rootfs::write_file_at`), so a
worker that is interrupted can leave a part of the file. An installer that
trusts existence alone can then mistake it for a complete install. Audit
profile assets, activity dependencies, exchanges, editor uploads and other
files that a host supplies. Guest `write` and `close` are a separate matter.

Prefer a publication in the kernel that is atomic: bounded writes to an
unpublished inode or a staging file on the same filesystem, a data durability
fence, a rename, and a durable name before the answer. A failed or cancelled
install must not replace a good destination, and a restart must tell unfinished
staging from published data. Group related installs behind one fence instead of
removing the final one.

Dedicated host storage workers are an experiment, not an assumed speedup.
They may do positioned byte I/O, but Rust must keep the cache, the journal,
recovery and the commit order. Forwarding a synchronous read to another worker
still stalls the kernel that asked. Profile first, to separate waiting for I/O
from Rust's own work.

### Let an image restrict who may bind low ports

Any user can bind a TCP or UDP port below 1024. macOS allows that too, for a
socket bound to no particular address, and Linux and FreeBSD let an
administrator turn their rule off. Kandelo keeps no rule by default, because one
person usually owns the whole computer. An image that runs services for several
users may still want one. Offer it as configuration, not as a new default, and
let it name users and groups, as FreeBSD's `mac_portacl` does
(`uid:80:tcp:443`), so that a server does not need root. The check belongs where
the kernel takes a port (`crates/runtime-core/src/ports.rs`), and a refused
`bind()` returns `EACCES`.

### Bound long kernel entries that starve audio

Browser audio stutter under load comes from the kernel Worker, not from the
relay or the mixer. In the measurements behind
[OSS virtual channels](superpowers/specs/2026-12-04-oss-virtual-channels-design.md),
91 % of underruns under load were late producers, each behind one kernel
entry of 190 ms–1.6 s: `read` over many `/usr` files, `getdents64` over
large directories, and process launch. Directory listings, file reads and
launches have changed since those measurements (2026-12-04), so measure again
first. No guest can `write()` and nothing is
relayed during such an entry, and it outlasts any reasonable audio lead.
Trace which part of those paths takes the time (a lazy image file is a
suspect, not established), then bound or split the work so the kernel Worker
returns to its queue. An OSS mmap fast path would let a producer fill its
buffer without a kernel entry, but the relay would still wait. A dedicated
audio Worker would not help on its own.

### Decide who may write to the console

The keyboard, the pointer, the clipboard, the sound and the screen belong to a
group ([architecture](architecture.md#who-may-open-the-devices)).
`/dev/console` is still open to every user. It only takes output, which goes to
the host's log. A program of another user can write lines there that look like
someone else's. Linux and the BSDs give the console to root or to the person
logged in at it.

Nothing that a person does shows there, so this is less urgent than the other
devices were. If the console gets a group, people have to add it to computers
they saved. Making it root's alone would avoid that, but then find out first
which services and programs write there as another user.

### Keep programs of one user apart at the screen

A group keeps other users out. Two programs of the same user are not kept
apart: a game can read what is typed for the terminal beside it, and take the
clipboard's text before the desktop does. A seat service would do it. It opens
the devices as root, hands them to the program that the person uses now, and
takes them back when that changes, as logind and seatd do on Linux and seatd on
FreeBSD. Our desktops already have `libseat`, with the backend that opens the
devices itself. The kernel has to be able to take a device back (`EVIOCREVOKE`,
`DRM_IOCTL_DROP_MASTER`).

**Files:** `crates/runtime-core/src/devfs.rs`,
`crates/runtime-core/src/syscalls.rs` (`virtual_device_stat`),
`packages/registry/libseat/`

### Per-stream OSS volume

Each `/dev/dsp` open is its own mixed stream, but `SNDCTL_DSP_SETPLAYVOL` and
`SNDCTL_DSP_GETPLAYVOL` are not available: their ioctl-contract entries are a
base program-surface addition, which the supported-baseline gate refuses.
Add them with the next program baseline or as a program extension, then apply
the level in the Rust mixer.

### Let the host choose the device rate

The mixed device stream is fixed at 48 kHz. A browser context running at
another rate resamples it a second time in the worklet. A host-advertised
device rate (a kernel-host interface change) would make that one conversion.

### Repeat the check that WebKit lets go of sound

The page attaches its audio worklet only once a program makes sound, and gives
it a small buffer of its own, not the kernel's memory. At the end the worklet
has one second to confirm that it has let go. Without that, the page plays no
more sound until it is reloaded. In October 2026 a worklet in WebKit that was
attached but never rendered missed that second in the shell. Nobody has
repeated that since the sound code changed. Repeat it before looking for a
cause, and keep a missing confirmation visible: elapsed time or a suspended
context does not replace it.

**Files:** `host/src/audio/browser-pcm-driver.ts`,
`host/src/audio/pcm-audio-worklet.js`

### Wake on time for a repeating timer of 1 or 2 ms

In browsers, a program that waits for a `timerfd` of 1 ms wakes 2 to 5 ms late. With
a period of 2 ms it is 1 to 2 ms late in some runs and up to 4 ms in others, mostly in
Chromium. The host sets its one timer again from inside
the last one, and after five such steps browsers make each wait at least 4 ms. Setting
it from another task should help, but `setImmediate` of
`host/src/kernel/browser/immediate-polyfill.ts` does not do: under load it goes through
a timer itself. Use a message channel of its own, and measure in all three browsers.

**Files:** `host/src/kernel/driver.ts` (`#armKernelWaitTimer`)

### Ask the kernel again without a timer

A host call that finds the kernel in the middle of a step is made again after
a timer of 0 ms, which takes over a millisecond on Node.js. The branch
`t3/entry-ask-again` uses `setImmediate` instead. Run the browser tests on it
and measure whether anything still gains from it.

**Files:** `host/src/kernel/entry-retry.ts`

### Propagate worker message-deserialization failures

Read-only lifecycle review found that the browser process-worker adapter
forwards ordinary messages and worker errors but not `messageerror`.
The child entry likewise has no initial-message deserialization handler.
If posting initialization succeeds but the receiving endpoint cannot
deserialize it, initialization may never start and the fork replay gate
can remain pending without a terminal launch result.

Route deserialization failures on both endpoints through the existing
launch-failure/cancellation path. Preserve fork rollback, completion of the
parent's pending syscall with an error, and release of inherited pipe/file
references. Add endpoint fault-injection regressions, including failure
before initialization begins, rather than substituting a longer timeout
or synthesizing successful readiness.

This is a statically identified missing failure path, not a confirmed cause
of the intermittent WebKit persistence-workload stall. Keep it separate
from storage-format work unless a reproduction reaches that path.

**Files:** `host/src/shared/browser/worker-adapter.ts`,
`host/src/program/browser/program-worker.ts`, `host/src/program/fork-replay-gate.ts`,
`host/src/kernel/browser/kernel-worker.ts`

### `sys_openat` duplicates `sys_open` logic

`sys_openat` repeats most of `sys_open`: the symlink rules, `/dev/fd`,
umask, creation flags and `O_CLOEXEC`. They differ in how they resolve
the path (`resolve_at_path` and `resolve_namespace_path`). Consider a shared
helper after that step, or `sys_open` as
`sys_openat(proc, host, AT_FDCWD, path, oflags, mode)`.

**Files:** `crates/runtime-core/src/syscalls.rs` — `sys_open`, `sys_openat`

### Make cross-process shared memory immediate and futex-addressable

Programs of one [shared-memory group](shared-memory-groups.md) share one
physical memory, so a store is visible to the others at once and a futex wakes
them. This entry is about ordinary processes. Each has a WebAssembly `Memory`
of its own, also when they share a mapping: an anonymous `MAP_SHARED` region,
SysV shared memory, or a file with a stable identity. They become coherent only
at syscall boundaries: the kernel (`SharedMappingTable`) merges the bytes that
a process changed since its snapshot and then imports the changes of its peers,
for files when a peer's syscall completes. A store does not change another
process's memory at once, and futex WAIT/WAKE cannot target it.

Closing this gap needs a memory architecture or host protocol that supports
both immediate observation and wakeups, not just periodic merging. Any
design must preserve independent address spaces, fork continuation,
Node/browser parity, and signal and cancellation behavior. It also needs
performance evidence: the current merging runs in the syscall hot path, and
its cost has not been measured on micro and application benchmarks on both
hosts.

**Files:** `crates/runtime-core/src/memory.rs`,
`crates/kernel/src/wasm_api/shared_memory.rs`

### Close the remaining regular-file `MAP_SHARED` gaps

The kernel keeps mappings of regular files coherent (`SharedMappingTable` in
`crates/runtime-core/src/memory.rs`). It keeps the file for its mappings and
sees descriptor writes through a per-file content generation. It
publishes every mapping of a file before a descriptor syscall touches the
file's bytes (`descriptor_fence_for`), and
pulls mappings lazily, when a peer's syscall completes, skipping processes
the host proves have not run since their last pull. A file in a host directory
needs an identity from the host, which Node and Wasmtime give. What remains is cost
rather than a semantic gap, in order of expected value:

- a process with any mapping of a file has all its system calls run by the
  kernel Worker, 20-35 µs each instead of under 1 µs, and a mapping of a file
  in kernel memory does this to every process of the computer (`eligible` in
  `crates/kernel/src/wasm_api/direct.rs`). The Go tools took two to four times
  as long, so the Go SDK patches them to read files instead. A read-only
  mapping of a file that nobody writes needs no work at a call at all;
- the quiescence query is one host import per pulled process; a completion
  that pulls many processes could ask once for all of them;
- kernel-direct wait completions (`publish_directly` in
  `crates/kernel/src/wasm_api.rs`) are refused for any process with a shared
  mapping and could run the completion pull first;
- a file mapping that can be written to keeps a second copy of its bytes in the
  kernel, which limits its size;
- SysV attachments, anonymous regions, and DRI
  CPU-buffer import synchronization still compare at every boundary, and
  could adopt the same pull-and-prove protocol;
- a comparison still reads the whole mapping. Only a store barrier in the
  SDK (a program-ABI change with a per-store cost) could make it
  proportional to the bytes actually written.

There are observable VM gaps too: stores beyond the current file
size are zero-filled or discarded instead of raising Linux `SIGBUS`, and
existing mappings do not notice
[changes that programs outside Kandelo make](architecture.md#host-files-that-outside-programs-use-too).
A host that watches the files it has mapped (`fs.watch`, inotify, kqueue) could
report them without a check at each call.

**Files:** `crates/runtime-core/src/memory.rs`,
`crates/runtime-core/src/kernel_file_mapping.rs`

### Move our own game frontends to the keyboard device

Games that draw on the bare screen should read key presses and releases from
evdev ([porting guide](porting-guide.md#keyboard-and-pointer-for-games)). Our
frontends for TyrQuake, DOSBox Pure and the retro emulators still use the key-code
mode of the terminal (`KDSKBMODE` with `K_MEDIUMRAW`). The last two contain an
evdev reader already, for a start without a terminal, so one of their two ways can
go. fbDOOM keeps the terminal mode, because its own source asks for it.

While a program owns `/dev/fb0`, its keys also arrive in its terminal as
characters. A frontend that no longer reads the terminal must switch that off
with `KDSKBMODE` and `K_OFF`, or everything typed in the game lands in the shell
afterward.

**Files:** `packages/registry/{tyrquake,dosbox-pure,retro-emulators}`,
`crates/runtime-core/src/input/console.rs`

### Let a long write to a terminal wait in the middle

A terminal with less than 64 KiB of unread output takes the next write whole, so
its buffer can grow by one write (less than 15 MiB). On macOS, the BSDs and Linux
such a write goes on as the reader makes room. #2853 does this for pipes and
stream sockets; a terminal can wait in the same way once that is merged.

**Files:** `crates/runtime-core/src/pty.rs`, `crates/runtime-core/src/syscalls.rs`

### Give games in a terminal key releases through the kitty protocol

A program inside a terminal window gets characters only. The
[kitty keyboard protocol](https://sw.kovidgoyal.net/kitty/keyboard-protocol/)
adds presses and releases as ordinary terminal text, so it also works over a
network session. foot, which we ship, speaks it. The page's xterm.js 6.0.0 does
not; its 6.1 beta does. When a stable version has it, turn it on in our terminals
and check that Vim, tmux and foot still behave. tmux 3.8 does not pass releases on.

### Refuse a loopback source that is routed off the computer

A UDP socket bound to `127.0.0.1` (for example by an earlier
`connect(127.0.0.1)`) can `connect()` to an address beyond the computer and keeps
its loopback source. Linux refuses that route with EINVAL once a route exists
(`udp/connect-loopback-reconnect-wan-getsockname`, which prints
`127.0.0.1:same port`). It is listed in `UDP_EXPECTED_FAIL`
(`scripts/sortix-expectations.sh`). Find out first what macOS and the BSDs do.

**Files:** `crates/runtime-core/src/syscalls.rs` — `sys_connect_impl`;
`scripts/sortix-expectations.sh`

### Close the POSIX gaps both hosts list as expected Sortix failures

Since PR #1600 the Node and browser Sortix runners share their expected failures, so these gaps are listed once, with recorded reasons:

- **`pathconf(_PC_FILESIZEBITS)` is indeterminate.** `filesystem_pathconf_value` returns -1 for it on every filesystem (`basic/unistd/pathconf`, `fpathconf`). Each filesystem should report the bit width it can actually address. Check that file offsets beyond that width fail with EFBIG rather than wrapping; a 64-bit offset narrowed to `usize` in the 32-bit kernel is a suspected case, not yet verified.
- **`syslog()` has no receiver there.** A daemon can bind `/dev/log`, and the `sysklogd` package does, but the conformance computer runs none, so `openlog`/`syslog` find nothing to connect to (`basic/syslog/closelog`, `syslog`). Decide whether that computer should run the daemon or the two failures stay.

Remove each entry from `scripts/sortix-expectations.sh` when its gap closes; a pass on an expected failure fails the run on both hosts.

**Files:** `crates/runtime-core/src/syscalls.rs` — `filesystem_pathconf_value`; `scripts/sortix-expectations.sh`

### Read `PR_SET_NAME` names only up to the terminating NUL

The `prctl` marshalling in `libc/glue/channel_syscall.c`, and the kernel's own
(`crates/runtime-core/src/guest_request.rs`), always copy 16
bytes for `PR_SET_NAME`, whatever the name's length. Linux reads the
name only up to its NUL, at most 16 bytes, so a short name at the end of
readable memory succeeds there. Check and fix this before enabling thread
names in the generic Qt build (row 5 of the table in "Build Qt as a
generic POSIX Unix instead of Linux").

**Files:** `libc/glue/channel_syscall.c`,
`crates/runtime-core/src/guest_request.rs`

### Use process and thread numbers again

One counter gives numbers up to 2,147,483,647 and never starts again
([#2914](https://github.com/Automattic/kandelo/issues/2914)). Other Unix systems
start again and skip the numbers in use. Before Kandelo can, every place that
trusts a number alone has to compare something that is never used again. A test
mode that uses numbers again very soon would show which places these are.

### Hear of changes that outside programs make to host directories

Nobody in Kandelo is told when an editor or `git` on the host changes a mounted
host directory
([architecture](architecture.md#changes-that-outside-programs-make-are-not-reported)).
A host could watch the native directory and tell the kernel, which would pass it
to those who watch. Native watching differs between systems and may lose events,
so it can only be a hint to look again, as `subscribeVfsChanges` is today.

## Graphics

Graphics run on the Rust GPU stack
([design](plans/2026-11-27-rust-gpu-driver-design.md),
[architecture](architecture.md#kernel-gpu-execution-kgpu)): the guest's
EGL and GLES driver owns GL state and validation, the kernel owns
submission and fences, and a kernel-owned GPU worker runs the commands on
WebGL 2. That stack replaced the earlier plan here to move GL authority
out of the host bridge and into a GPU worker, and the Rust GPU switch
deleted the bridge. The items below are what the switch left open.

### Explore how to keep GL programs from having to trust one another

**Tags:** security

**The problem.** Every GL program on a computer can read and write the
memory of every other GL program there, and of the compositor, the
terminals and whatever they start. kgpu serves only the members of the one
memory group created with the GPU attribute, and they share one
physical `WebAssembly.Memory`. Translation enforces program semantics; it
is not a security boundary
([shared memory groups](shared-memory-groups.md#purpose-and-trust),
[kgpu security model](architecture.md#security-model)).

A group has an owner and mode bits that decide who may join it, a set-user-ID
bit has no effect on a member, and browser desktops run as the ordinary user
`maker`. But only one live group can have the GPU, so whoever opens it to a
second user gives that user the memory of all its members. Two users cannot
both run GL programs on one computer and stay separate.

**What to explore.** Find a way to make group membership grant no more
than processes could already do to one another under POSIX credentials.
These are starting points, not a decision:

- **Remove the need.** Let programs outside a group use kgpu, with the
  kernel copying their submissions in, so only programs that need shared
  memory join a group.
- **Narrow the GPU group.** Let several groups use the GPU, one per user or
  per session instead of one per computer.
- **Device permissions.** A `render` or `video` group on `/dev/dri`, as
  Linux uses, decides who may use the GPU, not who may read whose
  memory, so on its own it would not close this gap.

Weigh each candidate against POSIX semantics, compatibility with
compositors and clients that share buffers (Sway, Foot and other wlroots
clients), the cost of kernel copy-in for programs that draw a lot, and
parity between Node.js and browser hosts. The result should state the
trust boundary a group provides and test it, whichever approach, or
combination, it turns out to be.

### Fix wrong-window input after Firefox releases pointer lock

On Firefox, `kandelo-sfwbar.spec.ts` ("native Start") fails often. On
2026-12-30 it failed in 6 of 13 runs with the host and kernel of develop
(dde2999672), and in 4 of 4 runs beside them with the host changes that were
then in review. Either typed text did not arrive in one of the two terminals,
or the Start menu was not painted within 60 seconds. It fails more often on a
quick host system. Chromium and WebKit pass.

Earlier, text typed for the second Foot landed in the first. The lead from then
is that Firefox reports canvas
`pointerenter` at the stale position from before the lock after pointer
lock is released, and that the page forwards that position
(`apps/browser-demos/pages/kandelo/panes/Modeset.tsx`), so Sway moves
focus to the window under it. Whether it also explains the menu is not known.
Bound the source step in the page's input path, fix
it there, and pin it with a test at that layer.

### Rerun dEQP since the kernel runs the GPU device

The last dEQP runs ([kgpu conformance](graphics/kgpu-conformance.md)) are from
2026-12-09 and 2026-12-10: all conformance groups of GLES3, GLES2 and EGL on
Chromium, Firefox and WebKit. Since then the kernel runs the GPU device, places
readbacks and finds records and vblanks, and the driver also exists as a shared
library. Run the same groups again and triage every new Fail against that
record.

### Run every runtime-workaround reproduction again

Since the Rust GPU switch, changes ran only single reproductions of
`tests/runtime-workarounds/`, and no run of all of them is recorded. Run
`bash scripts/ci-run-test-suite.sh runtime-workarounds` with the current
engines, record each new observation, and remove the workarounds that are no
longer needed.

### Soak the WebKit Service Worker with kgpu computers

A long WebKit soak of repeated computer switches lost its Service Worker
context at cycle 77 (follow-up F3 of Rust GPU slice 7). It was not rerun.
Repeat the soak, find whether WebKit ends the Service Worker or Kandelo
loses its registration, and fix the owning layer.

### Start GL programs from an ordinary terminal

A GL program typed by its name in an ordinary terminal fails
`eglInitialize` with the driver's one `EOPNOTSUPP` line, because the
driver serves only processes in the memory group that has the GPU and a
plain exec stays outside every group. The old GL stack ran such programs
on ordinary computers, so this is a loss users can see (maintainer
decision M3). A user can start one with `kandelo-memgroup`: `-n display
-- PROGRAM` joins the display group while it lives, and `--name display
--create --memory 512M --gpu -- PROGRAM` creates it when it does not.
What remains is starting it with no prefix: a decision in `runtime-core`
that an exec of a program built for the GPU asks for the computer's GPU
group, with Node and browser tests.

### Revive labwc

labwc is excluded from the supported build and its specs are skipped
(maintainer decision M4); its port's source stays in
`packages/registry/labwc`. Reviving it means relinking it through the SDK
sysroot's `-lEGL -lGLESv2`, adding a grouped output, and re-enabling its
Node smoke and browser spec on a display computer.

### Use the non-blocking submit in the driver

`kandelo.kgpu.v2` defines `KGPU_SUBMIT_NONBLOCK`, and the kernel and hosts
implement it: a submit that would park answers `EAGAIN` instead. The
driver does not set it yet, so a thread parked in a submit still holds
the driver lock. Using it means issuing the submit under the lock and
retrying without it, which needs `CommandBuffer::flush` and every locked
reader of its sequence number (`glFinish`, fence syncs, `glReadPixels`,
the throttle) restructured, with one context's submissions kept in order
across threads.

### Remove the inert DestroyBo release effect

Since the host BO registry was deleted, `DriReleaseEffect::DestroyBo`
reaches no host: applying it does nothing. Removal paths (pipes, process
exit, KMS ioctls, owned resources) and about nine tests in
`crates/runtime-core` still use it as the record of a final release. Replace it
with what those callers actually need, or remove it with its tests'
assertions moved to the kernel's BO registry.

### Run the wlcompositor smokes grouped

Twenty-one Node smokes and `kandelo-wayland.spec.ts` are skipped: sixteen of
the `wlcompositor` family, and those of mako, Waybar, Quickshell, qtgallery and
kclipd. Their compositor and clients make dumb buffers, which a
display computer gives only to memory-group processes, and `wayland-demo`
has no grouped output. Add grouped outputs to `wayland-demo` and the
`scripts/build-programs.sh` fixtures they run, then convert the smokes to
grouped launches as the Cage and Sway smokes were (`groupedProgram`, and a
`memoryGroup` launch attribute naming the display group). mako, Waybar,
Quickshell and qtgallery need grouped outputs of their own.

### Reduce per-Worker memory

Each process runs in its own Worker, and each Worker cost about 33 MiB
of engine state on Chromium beyond its guest pages (measured 2026-12-02 with
the development server): its JavaScript VM,
its copy of the host module graph and its instances. A
Sway desktop with one Foot runs 10 to 12 Workers. Fewer Workers per guest
task, or lighter ones (production bundles instead of the development
server's per-Worker module graph), would cut every computer's footprint,
ordinary ones included.

### Run the browser specs with images in CI

`browser-demos-ci.yml` runs unit tests and browser smokes that need no built
products. The browser specs that boot images need `./run.sh prepare-browser`, a
full local build that may exceed a job's time limit on a cold cache, and no
workflow runs them. Budget that build before adding them.

### Render GL on the Node host

Deferred because Node has no WebGL, so GL rendering there needs a software or
GPU renderer for Node, for example a GLES-on-WebGPU backend over Dawn's Node
bindings or a headless WebGL 2 implementation. Without an embedder-supplied
WebGL 2 renderer, `eglInitialize` fails with `EGL_NOT_INITIALIZED` on Node, as
it does in a browser without WebGL 2. The Node desktop still runs on the CPU
compositor, and the browser engines carry GL parity testing until this lands.

### Support `EGL_WL_bind_wayland_display` and GBM Wayland-buffer import

Deferred because modern clients and wlroots share buffers through
linux-dmabuf; the legacy `wl_drm` path this extension serves is not used by
any program in the current stack. Implementing it means a `wl_drm` server
global in libEGL, `eglBind/Unbind/QueryWaylandBufferWL`, and the GBM lookup
behind `gbm_bo_import(GBM_BO_IMPORT_WL_BUFFER)`. That import fails with
`EINVAL` today, which is also Mesa's behavior when no `wl_drm` is bound.

### Advertise the remaining optional wlroots GL extensions

`GL_EXT_disjoint_timer_query` (wlroots render timers),
`GL_EXT_texture_type_2_10_10_10_REV` and `GL_EXT_texture_norm16` (10- and
16-bit client buffers) and `GL_KHR_debug` (debug logging) were deferred
because no program in the current stack needs them; wlroots works without
them. Timer queries depend on browser support that Firefox and Safari do not
reliably provide. `GL_KHR_robustness` and `GL_EXT_read_format_bgra`, which
wlroots does use, are implemented.

### Expose more than one KMS display

Deferred because no current program needs a second monitor; wlroots can
already create headless virtual outputs without KMS changes. Multiple
displays mean extra CRTC/encoder/connector/plane pipes from boot, per-CRTC
vblank, hotplug through real `NETLINK_KOBJECT_UEVENT` events, one browser pane
per display, pointer mapping per output, and a measured presentation path,
since secondary displays may otherwise need a full-frame copy per frame.
Kandelo exposes one connector and one CRTC today.

### Port IGT and add a `sw_sync` test device

IGT GPU Tools is the Linux graphics community's DRM/KMS uAPI test suite.
Porting it was deferred because it is substantial (its C tests, a runner, and
a `sw_sync` timeline test device its sync tests need). Until then, Kandelo's
KMS, GBM and sync-object coverage comes from Rust and guest tests that mirror
IGT subtests by name, plus Cage and Sway as real consumers.

### Build the compositor packages for wasm64

Deferred because no program needs wasm64 compositors and the wasm32 builds
work. The foundation is in place: a wasm64 Meson cross file and an
architecture-aware package build-roots helper. What remains is libffi's
wasm64 dispatch and closures, a wasm64 Rust target (for librsvg), porting
about 30 libraries (glib, cairo, pango, libinput, libwayland and others),
wlroots, Cage and Sway, and deciding which images ship which
architecture and with what memory ceilings on WebKit. GL is wasm32 only
too: memory groups, which the kgpu driver needs, are memory32 only.

### Offer 10-bit and half-float window surfaces

Deferred because no program in the current stack requests them. EGL window
configs and `gbm_surface` are 8 bits per channel, and kgpu buffer objects
are 8888 only. KMS scans out 10-bit and half-float CPU framebuffers,
reduced to 8 bits per channel. Window surfaces would need kgpu BOs of those
formats, new EGL configs and matching presenter formats.

### Scan out YUV framebuffers on the KMS primary plane

Deferred because a primary plane that offers only RGB formats is
conformant (each driver defines its planes' formats). The Rust driver does
not import YUV dma-bufs as EGLImages either: an EGLImage from a buffer
without device storage is `EGL_BAD_MATCH`. Direct YUV scanout, as used by
`mpv --vo=drm`, would need the presenter to convert YUV to RGB at scanout.

## Browser

### Keep the dock still while somebody clicks it

The dock's buttons are centered. "Shortcuts" appears in it once the computer's
services are known, a moment after the website does, and pushes "More" to the
left. A click that is under way then misses its button. In the complete browser
run of 2026-12-31 this cost one test in Firefox its click on "More"
(`image-families.spec.ts`, WordPress with MariaDB); its picture shows the
pointer on "Shortcuts". It passed when repeated. That the move took the click is
read from the picture and the code, not reproduced. A person can meet it as
well: whoever aims at "More" hits "Shortcuts".

Give the button its place from the start, disabled until it has something to
show, as "Graphics" has.

**Files:** `apps/browser-demos/pages/kandelo/app/Dock.tsx`

### Keep a website's page when its preview loses the connection for a moment

On 2026-12-31 two tests of nginx with PHP stumbled in Firefox on a busy
computer: the preview's page had shown its content, was then empty for more
than five seconds, and came back complete (`kandelo-nginx-php.spec.ts`,
`kandelo-merge-gate.spec.ts`). Both passed when repeated. What loads the page
again is not proven. One cause is in the code: `Display.tsx` draws the preview's
frame only while the preview is "running". When the browser restarts the service
worker, the preview is "reconnecting" for a moment. The frame is then removed and
made anew, and loads its first address again. A person loses the page they were
on and what they had typed into it.

First show in a test whether ending the service worker does this. If so, keep the
frame and lay the message over it.

**Files:** `apps/browser-demos/pages/kandelo/panes/Display.tsx`,
`apps/browser-demos/public/service-worker.js`

### Find out how a terminal loses text right after it opens

On 2026-12-31 a test in WebKit opened the terminal of a computer that showed a
website, inserted a command in one piece and pressed Enter a quarter of a second
later. Enter arrived, the command did not (`image-families.spec.ts`, Web Stack).
It passed when repeated. The cause is not known. Two places to look: the preview
takes the focus whenever its page has loaded while it is the active view, and
the terminal gets its own input field only when it is attached to its program.

**Files:** `apps/browser-demos/pages/kandelo/panes/Display.tsx`,
`apps/browser-demos/pages/kandelo/panes/Shell.tsx`

### Decide what a program waits for when the browser takes the sound away

WebKit can interrupt a page's sound, for example when another page plays. The
page's audio clock then stands still, and a program that closes `/dev/dsp` or
writes to a full one waits without a limit. This is
[documented](browser-support.md), but no program expects it: on macOS, the BSDs
and Linux the clock of a sound card does not stop. Seen on 2026-12-31 in 3 of 6
runs of `blocked-calls.spec.ts` beside other tests in WebKit; the state was read
twice while it stood still: `AudioContext` "interrupted", 4,096 bytes written, none
played, the kernel answering as usual.

Two questions. Does the sound come back? The page says that it was interrupted
and offers "Enable", but nothing was tested after an interruption, neither that
the button helps nor that the waiting program goes on. And should the kernel let
the clock run on silently while the context is interrupted, as it does on Node?

**Files:** `host/src/audio/browser-pcm-driver.ts`,
`crates/runtime-core/src/audio.rs`

### Qualify the desktop shortcut presets

Qualify the Alt/Option desktop presets on real Windows as well as macOS,
including international layouts and user-reserved chords. Optional
fullscreen/Keyboard Lock and an explicit guest-config modifier selector
remain proposed product controls, not implemented features or substitutes
for working windowed bindings.

### Verify served bytes when validating frozen preview artifacts

`injectCorsProxyConfig` in `apps/browser-demos/vite.config.ts` intentionally
serves a source-derived service worker in local preview so its CORS relay
configuration follows the preview origin. Hashing a frozen output directory
therefore does not, by itself, prove the actual service-worker response bytes.
Other preview middleware can also consume a request before a later diagnostic
plugin sees it. A persistence diagnostic reproduced that exact distinction:
its kernel-worker probe was served but its service-worker probe was absent.

Add a generic preview-fidelity check that records the served service worker
and representative worker responses, including declared runtime substitutions,
and checks diagnostic installation with a healthy request/reply control.
An explicit immutable-artifact preview mode could serve emitted worker bytes
while leaving ordinary local CORS-relay behavior intact. Do not silently
remove preview's intentional proxy support or equate a directory hash audit
with an HTTP-response audit. This is test/deployment fidelity work, not a
filesystem durability guarantee.

### Keep downloaded deferred files across restarts

A deferred file's bytes are downloaded when a program first opens the file, and
are not kept on the computer's disk. In a production build the service worker
usually keeps the files that come from Kandelo's own deployment, such as
programs. It does not keep files with an `https://` address on another site. In
the shell image these are Doom's `doom1.wad`, Quake's `quake106.zip` and the
FFmpeg sample video. After a restart they are downloaded again unless the
browser's HTTP cache has them, and offline the open fails with `EIO`. The page
used to copy these three onto a new computer's disk, so they worked offline
after a restart. The maintainer accepted that loss on 2026-12-25, to be
followed up here.

Solve it for all deferred files, not for these three, and not by having the
page write to the disk again. Designs to compare:

- The service worker also keeps files from other sites. This is the smallest
  change and all computers share one copy, but the browser may evict it, and an
  exported disk still needs the network. The image's SHA-256 can be the key.
- The kernel stores the verified bytes in the computer's own disk after the
  first complete download. The file is then an ordinary file: it is exported
  with the disk, and uses the disk's free space.

Either way, a full disk or a full browser quota must not fail the read that
caused the download. The test is to open a file, restart the computer offline
and open it again, in all three browsers.

**Files:** `apps/browser-demos/public/service-worker.js`,
`crates/runtime-core/src/kifs_v3/`, `host/src/vfs/deferred-fetch.ts`,
`images/vfs/manifests/shell/shell.kandelo-manifest`

### Make an owned relay the default CORS proxy

Kandelo has a relay of its own, `apps/spacefast-cors-proxy`, with an origin
policy, checks of the destination, rate limits and response limits. A
deployment chooses it with `--cors-proxy` or `VITE_CORS_PROXY_URL`. The
default is still the public `wordpress-playground-cors-proxy.net`, with its
six allowed request headers and anonymous GET omission mode.

Make an owned relay the default, and settle who operates it. Then remove
omission mode (`allowAnonymousGetHeaderOmission`), and evaluate Node/browser
transport parity without presenting the browser boundary as complete POSIX
socket or HTTP fidelity.

**Files:** `apps/browser-demos/lib/browser-cors-proxy.ts`,
`apps/browser-demos/public/service-worker.js`, `apps/spacefast-cors-proxy/`,
`crates/kandelo-net/src/proxy.rs`

### Technical debt: drop the `X-Cors-Proxy-Range` workaround and its preflights

WP Cloud, which hosts the default proxy's PHP, strips the `Range` header
before the request reaches PHP, so the profile's
`rangeRequestHeaderAlias` makes every proxy dispatch repeat `Range` as
`X-Cors-Proxy-Range`, which that proxy forwards upstream as `Range`. This
workaround has two costs, accepted to make ranged reads work at all:

- **Preflights.** The alias is not CORS-safelisted, so a ranged request
  needs an `OPTIONS` preflight. In Chromium every ranged request pays one,
  because of the next item; WebKit reuses a preflight for 5 seconds. The time
  cost has not been measured.
- **No HTTP cache.** Aliased requests use the Fetch cache mode `no-store`,
  because the HTTP cache can rewrite `Range` without the alias and splice a
  short body. Ranged reads through the proxy are therefore never cached.

When `Range` reaches the proxy unchanged (re-measure a plain
`Range: bytes=0-15` through `wordpress-playground-cors-proxy.net` for a
`206`), remove `rangeRequestHeaderAlias` and the `no-store` mode from the
profile, `crates/kandelo-net`, the service worker, and the
development relay, together with their tests and the related text in
`docs/browser-support.md`. Simple `bytes=N-M` ranges then need no preflight
at all.

**Files:** `crates/kandelo-net/src/proxy.rs`,
`apps/browser-demos/lib/browser-cors-proxy.ts`,
`apps/browser-demos/public/service-worker.js`,
`apps/browser-demos/vite/dev-cors-proxy.ts`, upstream proxy deployment

### Relay `If-Range` instead of emulating it

The proxy cannot carry `If-Range`, so the browser host emulates it: a `206`
without the matching validator is discarded for a second, whole-entity
request. That costs a full extra request whenever the resource changed, and
always for a date-form `If-Range`, because the proxy does not expose the
response `Date` that proves `Last-Modified` is strong. If the proxy allowed
and forwarded `If-Range` (its front end strips it, so it would need an alias
like `Range`), the profile could list it and the emulation would step aside
on its own. Exposing `Date` would make date-form `If-Range` confirmable in
the meantime.

**Files:** `crates/kandelo-net/src/proxy.rs`,
`apps/browser-demos/public/service-worker.js`, upstream proxy deployment

### Reject credentialed Fetch modes at the constrained proxy boundary

The constrained proxy rejects explicit credential headers, but a
service-worker `Request` can also carry a credential mode independently of its
visible header list. Before the proxy path is used for authenticated browser
traffic, reject `credentials: "include"` and other credential-bearing modes.
Today the service worker does not look at the request's mode: it sends
`omit`, or `same-origin` when the proxy is on the deployment's own origin. Add
a real service-worker test that proves rejection happens before dispatch.

**Files:** `apps/browser-demos/public/service-worker.js`,
`apps/browser-demos/test/browser-cors-proxy.spec.ts`

### Forward `Content-Encoding` request bodies verbatim through the proxy

git compresses the smart-HTTP `git-upload-pack` fetch request and sets
`Content-Encoding: gzip`. The browser TLS-MITM currently decodes such bodies to
identity and drops the header so the request fits the proxy's six-name
allow-list — a faithful *equivalent* of what the guest sent, but not a
faithful *representation* of it. The more complete behavior is to forward
`Content-Encoding` and the compressed body unchanged. That requires
`content-encoding` in the CORS proxy request-header allow-list (the same
treatment the relay and upstream proxy already give `git-protocol`) and the
upstream proxy echoing it in `Access-Control-Allow-Headers` so the browser
preflight passes. Until then `unpack` in `crates/kandelo-net/src/gateway.rs` is the
compatibility shim.

**Files:** `crates/kandelo-net/src/gateway.rs`,
`crates/kandelo-net/src/proxy.rs`,
`apps/browser-demos/public/service-worker.js`,
`apps/browser-demos/vite/dev-cors-proxy.ts`, upstream CORS proxy deployment

### Show what system calls return in the Internals panel

The Syscalls tab shows calls without their results, because the kernel notes a
call when it begins (`runtime_core::syscall_trace`). To show results, the kernel
has to note the end of a call as well, on every path that answers one: the
kernel Worker's and the in-thread kernel's, and for calls that slept. The
record that goes to the page then carries which call it ends, and its result.

**Files:** `crates/runtime-core/src/syscall_trace.rs`,
`crates/shared/src/lib.rs` (`KIND_TRACE_SYSCALLS`),
`apps/browser-demos/pages/kandelo/panes/Inspector.tsx`

## Package artifacts

### Verify Kandelo bottles' build attestations

**Revisit:** the [CI base image](ci-base-image.md) sets
`HOMEBREW_NO_VERIFY_ATTESTATIONS=1` in the guest's `brew.env` as a
temporary measure. `brew test-bot --only-formulae` sets
`HOMEBREW_VERIFY_ATTESTATIONS` for homebrew/core (kandelo-dev/homebrew-core
on Kandelo), and Homebrew then installs `gh` from homebrew/core and checks
every bottle it pours against Homebrew's build attestations. Kandelo has
no `gh` formula, and its bottles are not attested, so CI could not install
any formula's dependencies. With the setting, CI pours bottles without
checking where they came from.

Remove the setting once Kandelo's bottles carry build-provenance
attestations from kandelo-dev/homebrew-core's workflows, `gh` is available
in the guest (a `gh` formula), and Homebrew accepts kandelo-dev's
attestations for Kandelo's homebrew/core. The last is a change to the
Homebrew fork and is discussed with the maintainer first.

### Restore external software gallery support

The browser currently exposes only repository-defined gallery entries and
does not request explicitly configured package-source manifests. Package
sources publish independently from Kandelo, and constructing a URL for
Kandelo's current ABI before that source has published the matching index and
gallery creates a failing request rather than a usable catalog.

Restore this feature only with an explicit trust, coordination, and
availability contract. The browser should validate the ABI-matching index and
surface fetch or schema failures truthfully; support must not imply that an
unpublished generation exists.

**Files:** `apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts`,
package-source publication workflows, `docs/package-sources.md`

### MariaDB's bootstrap is not reproducible

The `wordpress` image is byte-reproducible: its build-time installer runs
in deterministic image-build mode and each computer rotates its secrets on
first boot ("Reproducible VFS image packages" in
`docs/package-management.md`, which describes this gap in full). The
`lamp` image is not. Two builds under one key still differ in between 2
and about 76 files under `/var/lib/mysql` (the count varies from pair to pair), all
from the MariaDB bootstrap, and all from the order in which the server's
threads run:

- The InnoDB redo log and system tablespace, in every pair: after bootstrap
  the log sequence number was 43931 or 43943 across builds, and even with
  equal sequence numbers about 970 bytes of `ib_logfile0` and 12 bytes of
  two `ibdata1` pages differ -- the order in which the background threads'
  mini-transactions land.
- One byte of a time-based UUID, in some pairs: the Aria server UUID in
  `aria_log_control` and every `.MAI` header, and the `.frm` table version
  of the system tables the bootstrap creates. MariaDB builds these from its
  monotonic clock; in deterministic mode that is the bootstrap thread's
  logical clock, which counts the thread's own reads, and how many reads it
  makes depends on how often it waits for the background threads.

A deterministic clock and entropy source cannot remove a difference in
thread order. Fewer InnoDB purge and I/O threads did not either.

**Chosen direction: serialized build-time scheduling.** A
build-time kernel runs guest threads one at a time in a fixed order: a run
token granted by the kernel at syscall boundaries, the kernel choosing
which runnable thread proceeds, virtual time advancing only when every
thread is blocked, new threads and forked children held until granted the
token, and a build-time watchdog that fails the build loudly if a thread
spins without making syscalls. Same security boundary as the deterministic
mode: no syscall, set once before any task, Node image builders only.

The kernel has what the scheduler needs: futex waits, sleeps, `waitpid`,
signal waits and the retries of `poll`, `select`, `accept` and locks are
parked and woken in Rust (`crates/runtime-core/src/wait_queue.rs` and the
`wait_*.rs` files beside it). The scheduler itself is not written. The
rejected alternatives: a pinned, content-addressed pre-bootstrapped
`/var/lib/mysql` as a build input (fixes one package, and hides a still
non-reproducible step behind a checked-in artifact), or accepting `lamp` as
non-reproducible.

**Files:** `images/vfs/scripts/wordpress-preinstall.ts`,
`crates/runtime-core/src/image_build_determinism.rs`,
`crates/runtime-core/src/wait_queue.rs`

### `check-determinism run` cannot fetch sources under its fake clock

`xtask check-determinism run` gives each of its two builds a fresh source
cache and, when `faketime` is on `PATH` (the Nix dev shell provides it), runs
them at fixed wall clocks in 2001 and 2029. Source downloads then fail TLS
verification ("certificate not valid yet: verification time 981191313") after
eight attempts, so on a cold source cache the first build fails dozens of
packages and blocks what depends on them (observed 2026-09-26 with the product
that was then `browser-nginx-php`: 61 FAILED, shell and nginx-php-vfs
BLOCKED). The clock the check varies should reach the build steps, not the
source fetcher: fetch outside `faketime` (or seed both variations from one
verified source cache, which the source digests already pin) and apply the
fake clock only to the builds.

**Files:** `tools/xtask/src/determinism_check.rs`

### Define compatibility for deferred files on older disks

A saved computer's disk and an exported image can hold deferred files: only
their address, size and SHA-256 are on the disk, and the bytes come from the
deployment when a program first opens the file. The kernel refuses an image
for another ABI, and refuses bytes with another digest. But an address names
a file of the deployment, not its bytes. When a later release rebuilds that
file, an older disk that never opened it still boots, and the first open
fails with `EIO`.

Decide what a disk from an older release may rely on. For example, the
deployment keeps serving the bodies of earlier releases by digest, or the
page names the missing files before the computer starts.
[Keep downloaded deferred files across restarts](#keep-downloaded-deferred-files-across-restarts)
helps only with files that were opened once.

**Files:** `host/src/vfs/deferred-fetch.ts`, `crates/runtime-core/src/kifs_v3/`,
`apps/browser-demos/public/service-worker.js`, `images/vfs/`

### PHP builds differ between checkouts

On 2026-10-30 a full setup in a second checkout of main (`e4bca8639e`) failed with `php@8.5.12: concurrent cache winner differs from staged build`: the shared cache already held a php/wasm32 artifact under the same key, built in another checkout, with different bytes. The build preserved the winner and recorded receipts, and a rerun took php from the cache. An earlier instance of this class was an absolute checkout path embedded in an artifact (`kandelo.calltypes`, fixed in `scripts/build-musl.sh`). Compare the two builds' receipts and bytes to find what php embeds from its checkout, and remove it so builds under one key are identical wherever they run.

**Files:** `packages/registry/php/`, the local-build cache-winner receipts

### NetHack's in-Kandelo build is not reproducible

`packages/registry/nethack` compiles NetHack inside a Kandelo computer
booted from `kandelo-build-image` (`build-nethack-guest.sh`), then
fork-instruments `nethack.wasm` on the build machine. Two builds with
byte-identical `kandelo-build-image` artifacts produced different
`nethack.wasm` files. The cause has not been isolated. Compare the two
builds' guest-compiled objects and uninstrumented module to tell whether
the difference comes from the guest build or from host-side
instrumentation, then remove it.

**Files:** `packages/registry/nethack/`,
`packages/registry/kandelo-build-image/`

### Build Qt as a generic POSIX Unix instead of Linux

The Qt recipes (qtbase, qtshadertools, qtdeclarative, qtgallery and
quickshell) compile with `-D__linux__=1 -DQT_LINUXBASE`, and all but
qtgallery also configure CMake with `-DCMAKE_SYSTEM_NAME=Linux`. Qt's
`qsystemdetection.h` stops with an error for any OS it does not recognize,
and it recognizes Wasm only through `__EMSCRIPTEN__`. The SDK already
declares Kandelo as a POSIX Unix (`sdk/cmake/Platform/Kandelo.cmake`), but
Qt never sees it. Pretending to be Linux costs:

- Linux-header shims: qtbase's `src/include/linux/fs.h` and qtdeclarative's
  `src/include/linux/limits.h`.
- Patches: `qmutex` and `qthread-name`, where upstream forgot to honor
  `QT_LINUXBASE`, and `forkfd`, which `__linux__` routes to raw `clone(2)`.
- Linux-only code paths in Qt, for example raw `syscall(SYS_memfd_create)`.

**Direction.** Build Qt as a generic POSIX Unix, with no Kandelo identity
macro in source. The project avoids such a macro on purpose, so that porting
work improves general POSIX compatibility instead of inviting special cases.
That means:

- a generic `Q_OS_UNIX` fallback in `qsystemdetection.h` for an unrecognized
  `__unix__` system;
- a generic mkspec;
- Qt's CMake run with the SDK's `Kandelo` system name, which sets `UNIX`;
- Linux-gated CMake checks widened to capability checks: the Wayland and EGL
  discovery gated on `LINUX OR FREEBSD`, and `--gc-sections` gated on
  `LINUX OR BSD`;
- features enabled by capability, not by OS name.

**Gaps to resolve.**

| # | Feature | Today (Linux path) | Generic path | Plan |
|---|---|---|---|---|
| 1 | Wayland SHM pools | memfd via raw syscall | temp file | `memfd_create()` when declared |
| 2 | `applicationFilePath()` | `/proc/self/exe` | empty string | runtime readlink probe |
| 3 | QLockFile stale check | `/proc/<pid>/exe` | PID liveness only | same probe |
| 4 | `QStorageInfo::mountedVolumes()` | `/proc/self/mountinfo` | empty | read mountinfo, else `getmntent()` on `/etc/mtab` |
| 5 | thread names | disabled under `QT_LINUXBASE` | disabled | `pthread_setname_np` if present and working; Kandelo implements `prctl(PR_SET_NAME)` |
| 6 | thread ids in logs | `SYS_gettid` | `pthread_self` | `gettid()` when declared |
| 7 | abstract-namespace local sockets | supported | unsupported option | accept generic path |
| 8 | UDP pending-datagram size | `MSG_TRUNC` | generic sizing | accept generic path |
| 9 | file watching | inotify, `ENOSYS` today, so polling | polling | Qt's inotify feature test applies if Kandelo implements inotify |
| 10 | QMutex | futex-free dummy (`QT_LINUXBASE`) | generic Unix mutex | accept; benchmark |
| 11 | QML JS memory (bundled WTF) | memfd-backed pages; relies on `MADV_DONTNEED` zeroing, which Kandelo provides for private anonymous pages only | plain `mmap`, zeroed by WTF | accept |
| 12 | Wayland plugin, `--gc-sections` | built | silently dropped | widen the CMake gates; compare configure summaries |

Visible changes: `Qt.platform.os` becomes `"unix"`, the default Qt Quick
Controls style may change, and `QSysInfo` reports the kernel from `uname()`.

quickshell is not Linux-only: its upstream build has a FreeBSD branch.

**Other packages.** basu, erlang, libdrm and spidermonkey also define
`__linux__` (libdrm only while compiling its own sources), and mariadb's
build script widens two `__linux__` checks to Wasm. They should get the same
treatment: capability probes, or closing the Kandelo POSIX gap the Linux
path stands in for.

**Files:** `packages/registry/qt*/`, `packages/registry/quickshell/`,
`sdk/cmake/Platform/Kandelo.cmake`

### Name C++ functions as other linkers do

A program's `name` section lists its functions, for stack traces and tools.
`wasm-ld` writes C++ names there in full, such as
`std::__1::vector<int, std::__1::allocator<int>>::push_back(int&&)`. Linkers
for ELF (GNU ld, LLD) and Mach-O (Apple's ld) keep the mangled form,
`_ZNSt3__16vectorIiNS_9allocatorIiEEE9push_backEOi`, which refers back to
repeated parts instead of writing them again. Templates make the
difference large. In the facts for one source file of LLVM's `flang`, the names of
5,018 functions take 71 MB in full and 3.6 MB mangled. In the whole program they
take 506 of 585 MB, and the kernel reads the file at each start. Its formula
removes them with `strip`, so its crashes name no functions.

The compiler facts (`kandelo.calltypes`) use the full names too, because
`wasm-fork-instrument` matches them to the `name` section. Mangled names would
shrink that file's facts from 305 MB to about 30 MB before compression, and tell
a constructor's two variants apart, which share one full name.

Change both together: the linker's `name` section (`NameSection::writeBody` in
`sdk/lld`'s patch) and a new format of the facts. Objects compiled before that
have facts the instrumenter can't match, so every library must be compiled
again. Do it with an ABI change, which already needs that.

**Files:** `sdk/lld/`, `sdk/src/plugin/`, `crates/fork-instrument/src/facts/`

### Stage the SDK sysroot from output receipts instead of hand lists

`images/vfs/scripts/stage-sdk-sysroot.sh` copies the guest SDK's sysroot
out of the build machine's shared sysroot. Paths in musl's output receipt
(`.kandelo-musl.outputs.json`, written by `scripts/musl-output-state.mjs`)
are checked against their recorded digests after copying, but the receipt
covers only six `lib/` files plus `include/`. The rest of musl's `lib/`
output is listed by hand in `MUSL_LIBRARY_FILES`, and the graphics libraries in
`GRAPHICS_FILES` and `GRAPHICS_TREES`. Those files are checked only for
existence: a stale archive is copied as it is, and a file that a build
script starts installing is left out until someone edits the lists.

Extend the musl receipt to every file `scripts/build-musl.sh` installs
under `lib/`, then drop `MUSL_LIBRARY_FILES`. For the DRI libraries and
the GL driver, add output receipts, or check the input-hash stamps that
`scripts/build-dri-stubs.sh` and `scripts/build-gl-driver.sh` already
write (`.kandelo-dri-stubs.input-hash`, `.kandelo-gl.input-hash`).
`scripts/musl-output-state.mjs` is a global package build input
(`GLOBAL_PACKAGE_TOOLCHAIN_INPUTS` in `tools/xtask/src/build_deps.rs`), so
changing it re-keys every package.

**Files:** `images/vfs/scripts/stage-sdk-sysroot.sh`,
`scripts/musl-output-state.mjs`, `scripts/build-musl.sh`,
`scripts/build-dri-stubs.sh`, `scripts/build-gl-driver.sh`

### Reject symlinked parent directories when staging the SDK sysroot

`copy_file` in `images/vfs/scripts/stage-sdk-sysroot.sh` rejects a source
file that is itself a symlink, but not one reached through a symlinked
parent directory, such as a `lib/` that points elsewhere. Receipt files
are still caught by the final digest check. Files from `MUSL_LIBRARY_FILES`
and `GRAPHICS_FILES` have no such check, so their bytes could come from
outside the source sysroot. Check every path component below the source
sysroot.

**Files:** `images/vfs/scripts/stage-sdk-sysroot.sh`

### Make the `developer-kandelo-sdk` product's builder field truthful

`images/vfs/products/developer-kandelo-sdk.toml` declares
`builder = "images/vfs/scripts/build-kandelo-sdk-vfs-image.sh"`. Product
validation (`tools/xtask/src/vfs_products/product_manifest.rs`) only
checks that the path is a regular file; nothing runs it as the product's
build. The image is built by the `kandelo-sdk` package script
(`packages/registry/kandelo-sdk/build-kandelo-sdk.sh`), which stages the
sysroot with `stage-sdk-sysroot.sh` and then calls that builder with the
inputs it requires. Either run product builds through the declared
builder, or make the field name the real build path.

**Files:** `images/vfs/products/developer-kandelo-sdk.toml`,
`packages/registry/kandelo-sdk/build-kandelo-sdk.sh`,
`tools/xtask/src/vfs_products/product_manifest.rs`

### Keep the user's Cargo configuration out of Rust recipes

Cargo reads `.cargo/config.toml` from its working directory and from
every parent directory. Resolver work directories are created next to
their cache entries under the binary cache root (`$HOME/.cache/kandelo`
by default), so `$HOME/.cargo/config.toml` is in that search path for
every Rust recipe, even one that sets its own `CARGO_HOME`. A user's
target, linker, flags or source replacement can then change a package
build without appearing in its cache key. Stable Cargo has no switch to
stop the parent-directory search, so the fix has to come from where the
work directories live or from a check that refuses an inherited
configuration file.

**Files:** `tools/xtask/src/build_deps.rs` (`create_build_work_root`),
Rust package build scripts

### Share one C++ runtime per process across side modules

Upstream LLVM expects one C++ runtime per process: a single
`libunwind.so` defines the Wasm C++ exception tag, `__cpp_exception`, and
every module that throws or catches imports it. llvm-project #185770
(LLVM 23) moved the tag's definition from compiled code into libunwind on
that assumption.

Kandelo instead links `libc++-pic.a` and `libc++abi-pic.a`, which
bundles libunwind, statically into each C++ side module (PHP's `intl.so`,
the `fork-dlopen-replay-e2e` C++ fixture). A process that loads several
C++ side modules carries a copy of the C++ runtime, and of its global
state such as the terminate handler and emergency exception pool, in
each one. The exception tag is kept shared
only by a recipe patch,
[`0004-keep-cpp-exception-tag-imported-in-pic.patch`](../packages/registry/libcxx/patches/0004-keep-cpp-exception-tag-imported-in-pic.patch),
which leaves the tag undefined in the PIC build so each side module
imports the process's `env.__cpp_exception`.

A C program's C++ libraries already share one runtime, `libc++.so.1`
(`packages/registry/libcxx-shared`). A C++ program still contains its own,
which the libraries it loads can use only when the program offers it, and
only the parts it contains.

Provide one shared C++ runtime that every C++ module in a process uses:
link C++ programs with `libc++.so.1` too, or let it work on the state of the
program's copy, as `libc.so` does with libc's. Define the
exception tag once in that runtime, so the libcxx package no longer needs
the patch. This changes how C++ side modules are linked and which symbols
a main program exports, so it needs an ABI review
(`docs/abi-versioning.md`) and a plan for side modules built against the
static archives.

**Files:** `packages/registry/libcxx/`,
`packages/registry/php/build-php.sh` (`intl.so`), `host/src/program/dylink.ts`,
`host/src/program/main.ts`, `host/test/fork-dlopen-replay-e2e.test.ts`

## Performance

### Cut the grouped translator's CPU cost

Grouped code runs slower than the same ordinary code: on Chromium about
2.6 times for Lua, 3.3–3.6 times for Box2D and 4.7 times for Vorbis, and
6 to 7 times in the micro-benchmark on each engine. Candidates measured
or proposed so far: an immutable root global (a version bump), and
hoisting the per-access page check out of loops.

### Reduce browser memory per computer

A kgpu computer's footprint is close to develop's grouped one, but
grouping itself costs memory, most of all on WebKit. Candidates: size
WebKit's group backing (1 GiB on a Mac, 512 MiB on iPhone and iPad) to the
workload, right-size the GPU
worker and its executor, and defer the app page's own computer (about
180 MiB).

### Load a program without a copy of it in the kernel

`exec` reads the whole program into kernel memory, in one piece, before the
host gets it (`PreparedExecTarget::observed_bytes`). That is 3.4 MB for git and
55 MB for clang. The kernel's memory never shrinks, so each computer keeps room
for the largest program that it ran. When no free part of the memory is large
enough, it grows, even if there is enough free memory in smaller parts.

The host already copies the program in pieces (`kernel_exec_target_read`). Three
things need the whole copy:

- The kernel's check of a program (`describe_artifact_policy_failures`) reads
  every section and some function bodies.
- `revalidate` compares the copy with the file when nothing identifies the
  version of the file. Files of `/` and of a tmpfs have such a version.
- Launch reads the same sections again: the memory model, the layout, whether
  the program can join a memory group.

For a file with a version, the kernel could keep only what it looks at, as it
does for a program that the host supplies (`supplied_target` in
`exec_target.rs`), and let the host read the rest from the file, with a check
that the version is still the same. Bytes that are still being fetched must
then be able to wait between two pieces. A file without a version still needs
the copy.

### Revisit Binaryen's constraint-analysis pass

**Decision (2026-11-15): Kandelo skips Binaryen's `constraint-analysis` pass.
This is a deliberate, temporary choice. Both triggers below have fired, so the
re-measurement is due.** Every `wasm-opt` run Kandelo makes at a level that
schedules the pass (`-O3`, `-O4`, `-Os`, `-Oz`) passes
`--skip-pass=constraint-analysis`: the fork instrumenter's
post-instrumentation `-Os`, the SDK driver's post-link job for modules that do
not fork, the `-Oz` steps of the image-module and GPU executor builds, and
the D runtime's build (`sdk/d/lib.sh`). The sites carry the
`[RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS]` tag; the registry
entry
[`BINARYEN-133-CONSTRAINT-ANALYSIS`](../tests/runtime-workarounds/BINARYEN-133-CONSTRAINT-ANALYSIS/entry.md)
lists them.

**Why: it buys Kandelo nothing measurable.** Measured 2026-11-15 with
Binaryen 133 plus #9258 (so no input aborts), `wasm-opt -Os` with and
without the pass, three alternating runs per input, on macOS:

| inputs | size with the pass | `wasm-opt` CPU |
|---|---|---|
| raw links and instrumenter output: dash, bash, ffplay, jq, sqlite3, mariadbd | −0.002% to −0.022% (−10 to −1,507 bytes; largest relative: sqlite3, −455 of 2.07 MB) | +3% to +18% |
| `-O2`-optimized modules: git, vim, python, php | 0 bytes, except python −53 | +3% to +8% |
| published instrumented binaries: coreutils, bash, redis-server, perl, clang | 0 bytes, except bash −5 and clang −49 of 109 MB | +4% to +6% (clang, one single-threaded run: −0.7%) |

Runtime: sqlite3 built both ways ran a recursive-CTE and indexed-insert
workload on the Node host, five alternating runs each. The median was
18.62 s with the pass and 18.25 s without, inside a run-to-run spread of
12.4–21.1 s; smaller and startup-only workloads showed no difference
beyond noise either. Every output was deterministic across runs. The likely reason:
the pass removes comparisons that earlier checks already decide, which
matters most for bounds checks that managed-language compilers emit into
Wasm. Kandelo's C, C++ and Rust arrive already optimized by LLVM, which
removes most such checks first.

**Risk history.** The pass is new: added in
[#8853](https://github.com/WebAssembly/binaryen/pull/8853) and enabled by
default in [#9010](https://github.com/WebAssembly/binaryen/pull/9010), both
first released in 133. Before that release it needed five correctness fixes
([#9029](https://github.com/WebAssembly/binaryen/pull/9029) i64 parsing,
[#9037](https://github.com/WebAssembly/binaryen/pull/9037) increment
overflow, [#9041](https://github.com/WebAssembly/binaryen/pull/9041) float
comparisons, [#9045](https://github.com/WebAssembly/binaryen/pull/9045)
mixed signed/unsigned comparisons,
[#9049](https://github.com/WebAssembly/binaryen/pull/9049) floats without
fast-math) and a hang fix
([#9058](https://github.com/WebAssembly/binaryen/pull/9058)). After it,
[#9216](https://github.com/WebAssembly/binaryen/pull/9216) notes that the
pass in 133 can take quadratic or cubic time on consecutive loops, and 133
aborts on FFmpeg (next paragraph).

**The abort.** On FFmpeg's `ff_spatial_dwt` built by LLVM 23, 133's pass fails
`!constraints.provesEverything()` at `-O3`, `-Os` and `-Oz`, so `ffplay` could
not be built. The fix is
[#9258](https://github.com/WebAssembly/binaryen/pull/9258), merged 2026-10-13
and first released in 134. The registry entry has a standalone reproduction
that the runtime-workarounds suite runs.

**Revisit triggers.** Binaryen 134 (2026-12-03), which Kandelo has pinned
since 2026-12-13, contains both changes that were waited for. The pass has not
been measured again with it:

- #9258 fixes the abort. The registry run of the entry's reproduction reports
  `not-reproduced`.
- [#9136](https://github.com/WebAssembly/binaryen/pull/9136)
  ("ConstraintAnalysis: Optimize `local.get`") makes the pass find more (and
  run about 30% slower). Its broader analysis is the most likely source of a
  real win.

**Re-measurement procedure.** In the dev shell:

1. Collect the inputs `wasm-opt` sees in real builds: raw links of programs
   that do not fork (`wasm32posix-cc ... --no-wasm-opt`), instrumenter
   output before its own pass (`wasm-fork-instrument IN -o OUT --resume replay
   --post-optimize none`; to capture links from a package build, set
   `WASM_POSIX_FORK_INSTRUMENT` to a wrapper that copies its input before
   running the real tool), and installed binaries. Use at least the
   programs above.
2. Run `scripts/measure-wasm-opt-pass.sh --runs 3 --out DIR INPUT...`. It
   alternates `wasm-opt -Os` with and without the pass and prints size,
   identical-output and median CPU per input. Repeat with `--level O3` or
   `--level Oz` for SDK links built at those levels.
3. For any input whose size changes, build the program both ways and
   compare run time on the Node host, alternating runs, with a workload that
   runs long enough to beat the noise (sqlite3 above: 5 runs of a
   15M-row recursive CTE). Use the benchmark suites for programs they cover.

**Criteria for re-enabling** (remove the skip from every tagged site and
retire the entry):

- a meaningful size or runtime win on Kandelo's programs or benchmarks,
  well beyond run-to-run noise, that justifies the extra `wasm-opt` time;
- no open wrong-code, abort or hang bugs against the pass in the released
  Binaryen being pinned;
- the registry reproduction reports `not-reproduced` on that release.

If the re-measurement still shows no win, keep the skip, record the new
numbers here, and retire the registry entry as described in its removal
criteria (the skip is then a measured choice, not a workaround).

### Copy the bytes of channel calls through the memory bridge too

A call that the in-thread kernel runs copies directly between the program's
memory and the kernel's, through a small Wasm module that imports both
(`host/src/direct/bridge32.wat`, `bridge64.wat` and `groupbridge32.wat`; see
[in-thread kernel](in-thread-kernel.md)). A call that takes the channel does
not: a call that sleeps or needs the host, and every call in an engine without
multi-memory. The kernel Worker's JavaScript copies its bytes between the
process's memory and a scratch area of the kernel.

Use the same bridge in the kernel Worker for those calls. The split must stay
mechanism versus policy: the host supplies the bridge the way it supplies the
memory, and the kernel alone decides pid, addresses, lengths and ordering. Any
follow-up should:

- measure first how many bytes still take this path, with the
  `stdin-throughput` and `syscall-io` suites on Node and in the browsers;
- keep exactly one copy interface: in an engine without multi-memory, a
  JavaScript fallback implements the same interface and bounds, selected once
  at startup;
- rebuild a process's bridge when `exec` replaces its memory and create a new
  one for each `fork` child;
- keep bytes in kernel-owned buffers. Considered and rejected, 2026-09-28:
  leaving pipe bytes in the writer's memory (POSIX lets a writer reuse its
  buffer as soon as `write()` returns; a pipe outlives and is shared across
  writers), a shared pipe arena imported by every process (any process could
  read every pipe, and C cannot address a second memory), and a host-backed
  stdin stream that keeps all bytes in host memory (a second read path and
  more host surface to save one copy through a 64 KiB window).

**Files:** `host/src/kernel/driver.ts`, `host/src/direct/`,
`crates/kernel/src/wasm_api.rs`

### Close the Node gap in host stdin throughput
The `stdin-throughput` suite (24 MiB of host-supplied stdin read by one
process) measured the ABI 47 kernel-pipe path against the per-pid host
buffer it replaced on 2026-09-28, alternating runs at load average 6–10:

| Host | Per-pid host buffer (before) | Kernel pipe (ABI 47) |
|---|---|---|
| Node | 818, 796, 793 MiB/s | 691, 705, 679 MiB/s |
| Chromium | 727, 774 MiB/s | 800, 828 MiB/s |

These numbers are older than the in-thread kernel and the move of host input
into Rust (PR #2671), so measure again first.

Node was about 13–16% slower; Chromium was no worse (its runs take 30–33 ms and
the guest clock has 1 ms granularity there). The likely cause, not yet
profiled: the pipe holds 64 KiB, so 24 MiB takes about 384 refills, and if the
reader drains the pipe before the host refills it, each refill costs a
parked-worker wake. The follow-up should profile Node first; if wakes
dominate, refill within the kernel entry that drained the pipe so the reader
never observes it empty. A larger host-stdin pipe would also cut refills,
at a kernel-memory cost per spawned process. Copies are the less likely cause;
the bridge entry above addresses them.

### Building small fork-instrumented SDL test programs takes minutes

The DRI resize and SDL2 evdev tests each build a small SDL2 program through the SDK, link it against the resolved SDL2, Wayland, xkbcommon and libffi packages, fork-instrument it and stamp it. On 2026-10-30 that took about 153 and 155 s, while the programs themselves ran in about 1 s. PR #1600 moved those builds out of the tests' time limits but did not make them faster. Those two tests are gone since 2026-12-07, and the time has not been measured for another program since. The split between compiling, linking and instrumentation was not measured; measure it first, then decide whether the instrumenter (for example its baseline when compiler facts are unavailable) or the link is the cost.

**Files:** `host/test/support/compile-sdk-fixture.ts`, `scripts/run-wasm-fork-instrument.sh`, `crates/fork-instrument/`

## Kernel — regressions

### wasm64 musl: missing `__NR_pselect6_time64` alias forces select() through SYS_select
`libc/musl-overlay/arch/wasm32posix/bits/syscall.h.in` defines `__NR_pselect6_time64 = __NR_pselect6`, so musl's `select.c` routes wasm32 through SYS_pselect6 (252). The wasm64 overlay omits that alias; musl falls through to `#ifdef SYS_select` and uses **SYS_select (103)** instead. The kernel handles SYS_SELECT with its timeout, so this works correctly today, but as defense-in-depth the wasm64 overlay should mirror wasm32 — fewer code paths, single canonical entry point. Doing this requires rebuilding the cached wasm64 binaries (the libc.a baked into them changes), so it's a coordinated rebuild task.

**Files:** `libc/musl-overlay/arch/wasm64posix/bits/syscall.h.in`

## Host runtime

### Preserve receipts for deferred Playwright storage cleanup

A persistence acceptance run can finish while another Playwright WebKit
browser remains alive. The conservative teardown then retains its storage
instead of sweeping a live browser's files. Persist the exact run-owned root
and staging-file inventory/identities when deferring, and include the retained
root in the warning, so a later no-browser/no-open-descriptor pass can safely
reclaim it. Do not infer ownership solely from a filename prefix or age, and
do not turn missing receipts into permission to sweep global WebKit storage.
The PID ownership guard rightly keeps a new process from claiming a home
whose runner has exited, so the hand-over needs a record of its own, checked
against process death, file identity and closed descriptors. Do not rewrite
ownership records.
This is test-runner housekeeping, not a filesystem durability guarantee.

**Files:** `apps/browser-demos/playwright-storage-setup.ts`,
`apps/browser-demos/playwright-storage.ts`

### Honor listener backlog and define accept preparation headroom

The persistent WordPress investigation exposed contention between injected
HTTP sockets and other ordinary kernel I/O owners. Host admission and
token-scoped cancellation bound the supported host HTTP path; they do not
make arbitrary guest socket pressure infallible. `listen` still does not
enforce the requested backlog, and preparing an accepted socket's descriptor
and backing can fail before dequeue when ordinary admission is exhausted.
Define queue admission and failure/retry semantics through the ordinary
socket implementation, with accept-wins/cancel-wins and descriptor-preparation
failure tests. Do not hide the problem by globally raising I/O limits or
adding a guessed reserve. This is broader socket hardening, not another
requirement for the OPFS byte adapter or permission to lose accepted ownership.

### End threads under Wasmtime that never call the kernel

The Wasmtime host ends a thread only through its syscall channel. One that
computes, or waits in `memory.atomic.wait` on the program's own memory, stays,
with the program's memory. `exec` beside it never starts the new program, and at
the end of the first program the runner waits a minute and fails.

Turn on `Config::epoch_interruption`. Call `Engine::increment_epoch` when a
program is over, and let a callback in each store decide whether its thread
leaves. Epochs reach only code that runs, so a wait on the program's own memory
needs an answer of its own. Then replace the case `saved-busy-guest` in
`scripts/test-wasmtime-smoke.sh`, which expects the failure of today. Tests: a
child that computes is killed and the run ends at once; a program execs beside
a thread that computes; the same with a thread in `memory.atomic.wait`.

**Files:** `crates/host-native/src/computer.rs`, `crates/host-native/src/tasks.rs`

### Let the Wasmtime host outlive a thread that fails to start or panics

- When the system refuses a thread for a new program, the runner ends with all
  its programs. Only that program should fail. If just the second thread of the
  two that each guest thread needs is refused, the first runs unknown to the
  host. Make the listener first. Test: refuse the first, then the second thread
  through a hook, and see that `fork` fails and the parent goes on.
- A panic in the host's code of a guest thread is never reported, so everybody
  waits for that thread. Report it from a guard. Test: a hook that panics in one
  import, and a parent that sees its child die.

**Files:** `crates/host-native/src/tasks.rs`, `crates/host-native/src/computer.rs`

### Give programs process-shared locks under Wasmtime

The Wasmtime host does not define the import `kandelo.psync.v1`. The first use of
a process-shared mutex, condition or semaphore ends the program with signal 11.
Define it, or refuse the program at its start and name the import. Test: the
program `examples/psync_semantics_test.c` runs there too.

**Files:** `crates/host-native/src/main.rs`

### Runtime tuning for the default pthread limit
Kernel worker creation currently accepts `defaultThreadSlots`, and processes
that declare `__wasm_posix_thread_slots = -1` use that boot-time default.
The next step is a runtime control surface, likely under `/sys` or `/proc`,
so an integration can tune the host default pthread concurrency limit without
rebuilding the SDK output or recreating the worker.

**Files:** `crates/runtime-core/src/thread_slots.rs`,
`host/src/kernel/start-computer.ts`, `host/src/kernel/driver.ts`

### Move pthread control channels to a separate Wasm control memory
WebAssembly multi-memory can eventually split guest process memory from
host/kernel communication memory. That would let pthread syscall channels,
spill buffers, and fork-save scratch storage grow in a separate per-process
control memory instead of being statically reserved in the guest process memory
prefix. Safari has multi-memory only since 27.3
([browser support](browser-support.md)), so this cannot be the only browser ABI
yet, and remains future work with a single-memory fallback.

**Plan:** `docs/plans/2026-06-04-pthread-control-memory-multimemory-plan.md`

### Use a tracked dlopen memory arena instead of one mmap per side module
`host/src/program/main.ts` currently allocates each dlopen side module's
linear-memory data with a synchronous anonymous `mmap` through the syscall
channel. That is intentionally correct for address-space accounting: the
kernel's mmap allocator records the range, so later guest mmaps cannot overlap
and zero side-module data/GOT by accident.

The cleaner version is a small per-process dlopen arena: reserve one tracked
anonymous mmap region on first `dlopen`, then suballocate side-module data from
that arena with the dylink alignment requirements. This would reduce syscall
traffic, avoid page-sized waste for many tiny side modules, and give `dlclose`
a clearer place to reclaim or recycle side-module data later.

**Files:** `host/src/program/main.ts` (`buildDlopenImports`),
`host/src/program/dylink.ts` (`LoadSharedLibraryOptions.allocateMemory`).
### Clarify and encapsulate dlopen side-module memory allocation
`host/src/program/dylink.ts` exposes the lower-level `DynamicLinker` machinery used
to parse `dylink.0`, lay out side-module data, apply relocations, and resolve
symbols. The real process path is broader: guest C `dlopen()` enters
`libc/glue/dlopen.c`, calls the worker import in `host/src/program/main.ts`, and
then reaches `DynamicLinker` with a runtime-provided allocator.

That split is useful, but it should be harder for tests and production to
accidentally exercise different contracts. The practical regression test for
runtime dlopen behavior should be an integration test such as
`examples/dlopen/test.test.ts`, because it covers the same path used by real
guest programs. Lower-level `DynamicLinker` tests are still useful for linker
internals, but they should be described and structured as core-linker coverage,
not as evidence that guest `dlopen()` works end to end.

Future cleanup:

- extract the process-worker side-module allocator into a named helper or
  small object, for example `createDlopenDataAllocator(...)`;
- make that helper's contract explicit: allocated side-module data must be
  visible to the guest address-space manager, so later guest `mmap()` calls
  cannot overlap and zero it;
- keep syscall/channel details out of `DynamicLinker`; it should require an
  allocator, while the process worker supplies the runtime-specific tracked
  mmap allocator;
- consider replacing one mmap per side module with a tracked per-process
  dlopen arena that reserves one anonymous mmap and suballocates with dylink
  alignment;
- keep `examples/dlopen/test.test.ts` or an equivalent guest-level test as the
  primary regression test whenever changing dlopen allocation behavior.

**Files:** `host/src/program/main.ts` (`buildDlopenImports`),
`host/src/program/dylink.ts` (`DynamicLinker`, `LoadSharedLibraryOptions`),
`examples/dlopen/test.test.ts`, `host/test/dylink.test.ts`.

## User-space programs

### Run WASI programs as their compilers make them

Kandelo runs a WASI Preview 1 program only if it imports a shared memory as
`env.memory`. Compilers make a memory inside the program, which is not shared, unless
they are told otherwise, and a libc that was built without atomics cannot be linked
with `--shared-memory` at all. So a WASI program from elsewhere is refused, with
advice to build it again.

The kernel should change such a program when it starts it: turn the program's own
memory, or an imported one that is not shared, into the import that Kandelo needs,
with the same minimum and with a maximum. The code of the program stays as it is,
because loads, stores and `memory.grow` do the same on a shared memory. The WASI module
(`crates/wasi`) needs no change, and the kernel, `ps` and the memory limits then see
the memory as they see any other.

The WASI module could instead copy between the program's memory and that of the
process. That needs an engine with several memories in one module, or copying in
JavaScript, and costs a copy for each call, so it is not the way to go.

To settle: which maximum a program gets that declares none, and where its syscall
channel goes if its memory has no room to grow. Test with ordinary programs from
wasi-sdk, Rust (`wasm32-wasip1`), TinyGo and Zig, on Node and in the three browsers.

**Files:** `crates/wasm-artifact/src/host_imports.rs` (the refusal),
`crates/runtime-core/src/exec_request/resolve.rs`, `crates/wasi`,
`host/src/program/wasi.ts`

### Leave out the Linux calls that always fail

musl brings functions that only Linux has, and some of them can never work here:
`clone()` as programs call it, `unshare()`, `setns()`, `inotify_init()`, `fanotify_init()`
and others that `docs/posix-status.md` lists as stubs. They are in the headers and in
libc, so a program's build finds them and may choose a way that fails when it runs. On
macOS and the BSDs it does not find them and takes another way.

Take those functions out of the headers and out of libc. Go through the list one by
one: some have a use that works, or programs that handle the failure well and expect
the function to exist. Check which packages refer to each, and what their builds choose
without it. `pthread_create()` keeps the kernel's `clone` call, which only libc makes.
All packages are rebuilt, so do it together with another change of libc, after ABI 57.

### Limit a program's arguments only by their total size

`execve()` and `posix_spawn()` fail with `E2BIG` when one argument or
environment string is longer than 64 KiB, or when there are more than 4,096 of
either, although all of them together may take 4 MiB (`ARG_MAX`). macOS and
the BSDs limit only the total. Linux also limits one string, to 128 KiB. So on
Kandelo `rm *` fails in a directory with 5,000 files, and ICU's build fails
because it gives `sh -c` a 112 KB command.

The limits are `PROCESS_METADATA_ENTRY_MAX_BYTES` and
`PROCESS_STARTUP_MAX_{ARGV,ENVP}_COUNT` in `crates/shared/src/lib.rs`. Programs
linked before 2026-12-27 also have them in their startup code
(`libc/musl-overlay/crt/crt1.c`): a table with one length for every possible
string, and a trap when a string or the count is over the limit. Startup code
now accepts anything up to `ARG_MAX`, but the kernel can't tell which programs
have it. ABI 57 needs every program linked again, so lift the limits then:

- Raise the string limit to `ARG_MAX_BYTES`, and the counts to
  `ARG_MAX_BYTES / 5`: each string takes at least a 4-byte pointer and a NUL.
- Pass arguments between the kernel and both hosts in pieces of at most 64 KiB,
  as `kernel_exec_request_read` already does for a program's name
  (`entry()` and `piece()` in `exec_request.rs`). The host's scratch memory in
  the kernel holds one 64 KiB transfer.
- Do the same for `getenv()`, `setenv()` and `unsetenv()`
  (`channel_scratch.rs`).
- Change the tests that expect the separate limits, in `exec_request/tests.rs`,
  `exec_request/resolve/tests.rs` and `spawn.rs`.

### Generate Node.js diagnostic reports

Node on SpiderMonkey has no diagnostic reports. `process.report.getReport()`
and `writeReport()` throw. Options that turn on a report trigger
(`--report-on-signal` or `--report-signal`, `--report-uncaught-exception`,
`--report-on-fatalerror`, `--report-on-process-timeout`) are refused at
startup, and so are the matching `process.report` setters, with "Node.js
diagnostic report triggers are deferred in this runtime" (spidermonkey-node
patch 0012). Refusing up front keeps the gap
visible instead of accepting a trigger that would never write a report.

Real reports need the JavaScript stack, heap statistics and libuv handle
lists the report format names; some of those fields come from V8 today and
need SpiderMonkey or bridge equivalents. Implement them once Node core
compatibility is close, then drop the refusal in patch 0012.

### Build Node.js startup snapshots

Node on SpiderMonkey cannot build a startup snapshot: a snapshot is V8's
serialized heap, and SpiderMonkey has no equivalent. `node --build-snapshot`
exits with status 9 and "startup snapshots are deferred in this runtime"
before it runs the script, and a single-executable configuration with
`"useSnapshot": true` is refused with the same words (spidermonkey-node
patch 0026). Supporting snapshots needs an engine format that can save and
restore a realm's heap. Then drop patch 0026.

### Share a native addon's memory with JavaScript

`node_api_create_external_sharedarraybuffer` returns
`napi_no_external_buffers_allowed` (spidermonkey-node patch 0025), as Node
does when V8 is built with its sandbox. An addon can still create an ordinary
`ArrayBuffer` over its own memory. SpiderMonkey keeps a shared buffer's bytes
and its reference count in one allocation, so it cannot adopt a block the
addon owns. Supporting it needs a shared raw buffer in the engine that points
at outside memory and runs the addon's finalizer when the last reference in
any thread is dropped. Then drop patch 0025.

### Engine call-stack exhaustion is still uncatchable

The linear-memory shadow stack now has a per-thread overflow check. See
[posix-status.md](posix-status.md) (Signals, "Shadow-stack overflow") and
[sdk-guide.md](sdk-guide.md) ("Why an 8 MiB main-thread stack"). A program
that recurses in registers, or whose wasm call frames exhaust the JavaScript
engine's own stack before the shadow stack moves, still dies as an uncatchable
engine trap. Do not catch that trap to imitate `SIGSEGV`.

The engine stack is smaller in a browser worker than in Node. A recursion
whose frames hold a few dozen bytes of linear-memory stack runs out of
Chromium's engine stack long before it crosses an 8 MiB shadow stack, so it
dies with the engine's `RangeError` (reported as `SIGSEGV` by the trap
classifier, without running a handler). The same program on Node reaches the
shadow-stack limit and gets a catchable `SIGSEGV`. Frames of hundreds of
kilobytes reach the shadow-stack limit on both hosts.

History, for the capacity default that remains: upstream `wasm-ld` reserves a
default 64 KiB shadow stack (the linear-memory region the compiler uses for
spilled locals, `alloca`, and address-taken locals). Kandelo's SDK applies an
8 MiB default to executable links that make no explicit stack-size request,
and honours an explicit request verbatim (with a warning below the default).
That default is capacity. The check, not the 8 MiB, is what stops an overflow
from writing through `__stack_pointer`.

The shadow stack grows **downward** from `__stack_high`, and `wasm-ld` places it
*immediately below* the `.data` / `.bss` segments in the same linear memory.
There is no guard page. Before the check, a function that consumed more than
its budget silently wrote into the data segment above the stack.

The check compares the new pointer before the assignment, in every function
that moves `__stack_pointer`. It is not a syscall-entry check and not a guard
page: linear memory cannot mark a page inaccessible. A pure register recursion
never touches `__stack_pointer`, so it can still exhaust the engine stack.

PR #423 (PHP opcache) is why the 8 MiB default exists. `zend_build_ssa`
recursed until the shadow stack wrote into `alloc_globals`. That overflow now
raises `SIGSEGV` instead of corrupting the heap. Packages that go through the
SDK driver keep the 8 MiB default unless they ask for another size.

**Related:** PR #423 (commit `fa9f579f6`) for the original root-cause analysis.

### Support D fibers without instrumenting whole programs

The D SDK builds without `core.thread.Fiber`, `std.concurrency.Generator`
and `FiberScheduler`, as upstream DRuntime does on every WebAssembly
target. An implementation on the SDK's guest-local continuation provider
exists. It stays in `sdk/d/ldc-1.43.0-kandelo.patch` behind the opt-in
`KandeloFibers` version, which is off by default
([sdk/d/README.md](../sdk/d/README.md#fibers)). It was turned off because
of its cost, not because it was wrong. We are open to supporting D fibers,
and an opt-in version looks like modest work (see the first step below).

**Who is affected.** D programs that use `Fiber`, `Generator` or a library
built on them, such as vibe.d. We know of nothing Kandelo ships that is
waiting for this.

**The challenge.** Wasm has no portable way to switch stacks, so a fiber
suspends the way a fork does. The instrumenter
([fork-instrumentation.md](fork-instrumentation.md)) rewrites every function
that might be on a fiber's stack when it suspends, so that it can unwind into
linear memory and later rewind. Which functions that is comes from the call
graph, between the provider's dispatcher (which calls the fiber's entry
through a function pointer) and the suspend call. D reaches nearly all code
through delegates and virtual calls. LDC does not emit the per-call-site
type facts that the C/C++ SDK's KandeloCallTypes plugin provides
([sdk-guide.md](sdk-guide.md#compiler-facts-for-fork-instrumentation)), so
every indirect call must be assumed to reach a suspend. Phobos links
`Fiber` for `std.concurrency`, so the cost lands on programs that never
create a fiber. The guest D compiler is one example:
- No fiber is used anywhere in LDC's sources.
- The rewrite took ldc2's code section from 28.8 MB to 53.6 MB, and the
  optimized binary was 49.3 MB instead of 25.2 MB (ldc2 on LLVM 21).
  That was with the code that rebuilds each stack in the program. The
  default [on-demand resume](fork-instrumentation.md#on-demand-resume)
  leaves that code out; ldc2 has not been measured with it.
- Its larger frames made the DMD frontend overflow WebKit's first-tier Wasm
  stack in the first in-guest DUB compile (exit 139, 2026-11-25). The same
  compiler without the rewrite passed three cold WebKit runs.

The same applies to any runtime that would use the continuation provider.
D is only the first. Meanwhile DUB, which wraps its SDLang parser in a
fiber, carries a small patch that parses a whole recipe up front instead
(`sdk/d/dub-1.43.0-sdlang-without-fiber.patch`); drop it with this work.

**Possible solutions**, which can be combined:
- **Compiler facts from LDC.** Emit `kandelo.calltypes` records for D
  functions, delegates and vtable slots, so the analysis follows only the
  indirect calls that can reach `Fiber.yield`. This is the general fix, and
  fork analysis of D programs gains from it too. How far it narrows the
  rewrite for a program that does use fibers has not been measured.
- **Rewrite only programs that can create a fiber.** Skip the rewrite when
  nothing reachable from the program's roots can start a continuation.
  Without facts, reachability through vtables is as coarse as the suspend
  analysis itself, so this mostly depends on the facts above.
- **Opt in per program.** Ship a second build of DRuntime and Phobos with
  `KandeloFibers` on, and an option that selects it. Programs that don't ask
  keep today's libraries and pay nothing, ldc2 included. The cost is a larger
  D download and a choice in every program's build.
- **Engine stack switching.** The WebAssembly stack-switching proposal would
  give each fiber its own engine stack and need no rewrite at all. That waits
  until Chromium, Firefox and WebKit all ship it.

Spilling activations off the engine stack
([fork-instrumentation.md](fork-instrumentation.md#possible-future-work-spilling-activations-off-the-engine-stack))
would remove the WebKit overflow, but not the code size.

**Possible first step.** The opt-in version, because it needs no compiler
work. Build the second set of libraries and run `sdk/d/test/fibers.d` on
Node, since the continuation provider has changed how it resumes fibers
since D's were turned off. Then add the option to `sdk/d/build-program.sh`,
and to ldc2 and DUB inside Kandelo. Measure the size and switching speed of
a program that opts in, and check a large one on WebKit, where ldc2 ran out
of stack. Fibers without opting in need the compiler facts.

**Done when:** a D program that uses fibers builds and passes
`sdk/d/test/fibers.d` on Node, Chromium, Firefox and WebKit. A program that
links Phobos but creates no fiber must also pay no rewrite cost; the guest
ldc2 compile on a cold WebKit run is the check.

**Files:** `sdk/d/ldc-1.43.0-kandelo.patch` (`KandeloFibers`),
`sdk/kandelo/continuation/`, `crates/fork-instrument/`

### Let fibers move between threads

A paused fiber (a [guest-local continuation](../sdk/kandelo/continuation/README.md))
can only be resumed or destroyed on the pthread that last ran it. On any
other, both calls return `-1` with `EXDEV`. A fiber that has not started yet
can start on any pthread. This is a known limitation that we are open to
lifting, not a decision against it.

**Who is affected.** We know of nothing Kandelo ships that needs this. Ruby
and PHP keep each fiber on one thread. Go and Rust `async` move paused tasks
between threads, but keep them in ordinary memory instead of using this
library. It would matter to runtimes that give each task its own stack and
spread the tasks over several threads: Julia, C++ libraries such as bRPC's
bthread, and D programs that call `Fiber.allowMigration()` once
[D has fibers](#support-d-fibers-without-instrumenting-whole-programs).

**What is already in place.** A paused fiber's frames and its stack are in
the process's shared memory, which every thread can read. Resume code is
looked up separately in each Wasm instance, and a `fork` or `vfork` child,
which is a new instance, can already resume a fiber its parent paused.

**The challenge.** Each pthread is its own Wasm instance:
- **References.** Function, exception and garbage-collected references
  cannot be stored in linear memory. A saved frame holds an index into a
  table of the instance that paused it, which means nothing in another one.
  `fork` converts references into a form another instance can rebuild, but
  only the instance that owns them can do that.
- **Thread-local variables.** Compiled code may keep the address of a
  thread-local variable, such as `errno`, across a pause. After a move it
  would go on using the old thread's copy. Native fibers have the same
  problem, so a program has to say that it is safe.

**Possible first step.** Let a program opt in for each fiber, move only
fibers whose saved frames hold no references, and keep returning `EXDEV`
for the rest. Convert references later, if a real program needs it.

**Done when:** a fiber that opted in pauses on one pthread and resumes on
another on Node, Chromium, Firefox and WebKit, including with a loaded
library's functions on its stack. One that did not opt in, or that holds a
reference, still fails with `EXDEV` and can resume on its own thread.

**Files:** `sdk/kandelo/continuation/`, `crates/fork-instrument/`,
`host/test/local-continuation.test.ts`

## Testing

### Give the test programs one place and an honest name

`examples/` holds 103 C programs, and tests or scripts use 87 of them; about ten
are examples. `programs/` has about 190 more entries, most of them test programs
as well. Neither name says so, and nobody can tell where a new one belongs.

- `tests/programs/` gets the test programs of both directories.
- `examples/` keeps the examples, with a README that fits.
- The runner scripts (`examples/run-example*.ts`, `run-wasm.ts`), which the
  conformance suites use, move to `tests/` too.
- A test program that nothing uses gets a test or goes.

About 150 files name these paths, so this is one commit made by a script. It
should wait until ABI 57 and the Homebrew work are merged.

### Call the Wasmtime host by its name

Comments, a few documents and the crate `crates/host-native` say "native host" for
the host that runs Kandelo with Wasmtime. "Native" also means the build machine's
own programs in the same files. Say "Wasmtime host" everywhere, and rename the
crate to match (60 places in 37 files). This too is best done by a script, after
ABI 57.

### Freeze prepared product projections during acceptance

The ABI-55 persistence batch overlaps its Node/conformance consumers with
normal browser-product preparation. One resolver correctly rejects a lamp
member whose new file size no longer matches the metadata captured by that
consumer; another stops because the registry changes during projection
generation. Neither is evidence of a guest filesystem failure, but both
invalidate an otherwise expensive acceptance batch. Normal Vitest setup
also legitimately replaces private SDK-helper outputs with its own
source/toolchain-fingerprinted recipe, so an earlier helper-only hash list
cannot remain authoritative for those paths.

Provision first, record each fixture's actual builder and freeze product
identities before starting consumers. Consider a reader lease or immutable
generation-root capture so a running consumer can retain a verified closure
while another build publishes a new projection. Keep the current size,
content, ABI and single-provenance-tier checks; do not resolve this by mixing
generations, accepting stale metadata or retrying guest operations. Source
and artifact receipts must distinguish declaration-only host checking from
`npm run build`, which actually replaces the JavaScript worker bundles.

### Type-check browser and host test fixtures before running them

Playwright specs (`apps/browser-demos/test/*.spec.ts`) and the host's tests
(`host/test/`) are transpiled and never type-checked, so a test can call a
method that does not exist and fail only after an expensive run has started.
The browser app's `*.test.ts` files are checked
(`apps/browser-demos/tsconfig.node-tests.json`, run by
`apps/browser-demos/scripts/typecheck.mjs`). Add projects without output for
the other two, with the types of Node, the browser and the test runner, and
run them before the expensive suites. Keep the projects that emit code
separate.

**Files:** `apps/browser-demos/scripts/typecheck.mjs`, `host/tsconfig.json`,
`host/package.json`

### Browser-host vitest parity via `@vitest/browser`
Today's host test coverage is asymmetric: `host/test/*.test.ts` runs about 700 vitest files against the Node host (kernel worker, NodeComputer, NodePlatformIO, syscall behavior, dlopen, mmap, fork via worker_threads), but the browser host is exercised only by:

- `host/test/browser-worker-adapter.test.ts` — single vitest file using mocked Web Workers in Node; does not run real browser code.
- `apps/browser-demos/test/*.spec.ts` - Playwright over the Kandelo UI and retained browser labs.

Real-browser regressions land here repeatedly because the Node vitest suite is the de-facto fast feedback loop, and Playwright tests are slow and often `@slow`-tagged in CI. The dual-host-parity requirement (`CLAUDE.md` -> *Two hosts: Browser AND Node.js*) is enforced by review prompts, not by tests - which has already failed twice (PRs #388 and #410 shipped Node-only fixes that broke browser behavior with no test signal).

The structural fix is to stand up `@vitest/browser` (Vitest's official browser provider, Playwright or WebdriverIO transport) so the existing `host/test/*.test.ts` suite can re-run inside a real Chromium. Each test that doesn't depend on Node-only APIs (worker_threads, fs from Node, etc.) becomes free dual-host coverage. The tests that *do* hit Node-only APIs would either be tagged `@node-only` or refactored against the host abstractions (`PlatformIO`, `WorkerAdapter`) so they pass through `BrowserWorkerAdapter` in browser mode.

Approximate scope:

- `host/vitest.config.ts`: add a `browser` workspace project (Vitest supports per-project provider config).
- Per-test audit: most fork/exec/pipe/socket tests should run unchanged once `node:fs`/`node:worker_threads` imports are routed through host adapters. File-resolution helpers (e.g., `tryResolveBinary`, `centralized-test-helper.ts`) need a browser-side equivalent that fetches `.wasm` via `import.meta.glob` or a vite-served URL.
- CI: a new daily validation job runs the browser vitest project. Should run in headless Chromium against pre-built kernel + fixtures, not require a full demo page.
- Migration is incremental: light up the browser project, run it with `--bail=0`, audit failures, tag genuinely Node-only tests, refactor the rest.

End state: a regression that shows up only on the browser host (signal delivery race, worker exit message wiring, dlopen GOT handling) fails a vitest test in the same PR, not a Playwright demo or a user-reported `./run.sh browser` failure.

**Files:** `host/vitest.config.ts`, `host/test/centralized-test-helper.ts`, `host/test/*.test.ts` (per-test audit), `host/src/shared/browser/worker-adapter.ts`.

**Related:** `CLAUDE.md` § *Two hosts: Browser AND Node.js — DUAL-HOST PARITY IS LOAD-BEARING*; PR #388 (brk-base) and PR #410 (a_crash trap) as the failure-mode precedents this would close.

### Fork-instrument callback discovery broadening

The instrumenter finds functions that can fork through direct calls and
through calls by table. With compiler facts it also knows which functions a
program registers as callbacks, for a fixed list of registration calls such
as `signal()`, `pthread_cleanup_push()`, `atexit()`, `pthread_atfork()`,
`pthread_key_create()` and `qsort()` (`REG_APIS` and `HUBS` in the file
below; [fork instrumentation](fork-instrumentation.md)).

Trigger: a shipping port reaches `fork()` from a registered callback that is
absent from `wasm-fork-instrument --discover-only` output, and fails because
the callback's callers were not instrumented. Then add that registration call
to the list. Do not instrument every function whose address is taken.

**Files:** `crates/fork-instrument/src/facts/side.rs`,
`crates/fork-instrument/src/call_graph.rs`

### Judge SNKRX's rates by several runs

`kandelo-love-snkrx.spec.ts` judges one run of 20 seconds. Its floor of 18
frames per second would not notice a loss of 40 percent: on 2026-12-31 the
slowest of 19 runs in Chromium drew 29. A higher floor alone would not help,
because the same code drew 30 to 53 in nine runs. In Firefox the floor of 48
updates per second is as high as what a correct state gives (47.3 and 48.3 in
two single runs), so the test can fail without a defect.

Measure each browser several times on a settled state and a quiet machine.
Then find what makes the runs differ, or let the test take several runs and
judge their middle value, with floors for each browser from those numbers.
Those of 2026-12-31 will not do: builds ran beside most of them.

**Files:** `apps/browser-demos/test/kandelo-love-snkrx.spec.ts`

### Key baseline test results on what each suite reads

`tests/baselines/` records the failures last observed on main, one record per
suite and host, with the commit they were seen on. A record does not say
whether it is still current: any later commit may have changed what the suite
reads, so a batch PR still rebuilds main in a second checkout and runs the full
suites there, which takes hours.

Give each record a digest of what the suite consumes: the built artifacts it
used, the source paths it was measured to read, and the browser and Node
versions. A README change then leaves every record current. Add an xtask command
that records, checks and classifies: it compares a run with a record and
refuses a stale one. A record never turns a failing run green.

**Files:** `tests/baselines/`, a new xtask command,
`docs/agent-guidance/validation.md`
