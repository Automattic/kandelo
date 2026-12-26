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

### Keep program build inputs separate from kernel-host changes

Program ABI 55 and its exact supported digest remain unchanged across the
adapter-4 launch work, but normal package resolution still selected new build
generations for the canonical rootfs dependencies. Investigate which shared
SDK, resolver and generated-metadata inputs cause that invalidation. Preserve
all real compiler, libc, instrumentation and program-admission inputs; do not
drop verifier code or accept a stale projection merely to obtain cache hits.
Prove a kernel-host-only change leaves eligible program keys unchanged while
a program-contract or relevant build-tool change still invalidates them.
This is build reuse work, not evidence that existing program bytes became
incompatible or permission to restamp old artifacts.

### Advisory closure memo selection authority

The artifact preflight memo now includes retained originals and file metadata,
but remains an advisory build optimization, not execution authority. Audit
reuse when a different provenance tier, registry context or canonical package
generation becomes selected while old immutable files remain available.
Unchanged stamps on those old files do not by themselves establish the current
selection or its ownership receipts. Bind any stronger memo to the complete
native selection authority and cover retargeting, replacement and corrupted
receipts. Fresh native product resolution remains required for acceptance.

### Stable userspace ABI and durable computer upgrades

The product direction is to prioritize a supported stable userspace ABI so
saved computers, including user-compiled programs, can survive application
releases without an archive of every previous kernel and host build. The
initial ABI-55 baseline and frozen-program test gates are implemented; the
complete supported upgrade path is not.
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

### Ship ABI-matched POSIX and Kandelo manual pages

Provide user-space manual pages for the POSIX interfaces Kandelo implements,
the explicit boundaries it does not yet implement, and Kandelo-specific tools
and runtime configuration. Generate or select the pages through the same
ABI-qualified product inputs used to build VFS images so documentation cannot
silently describe a different kernel contract. Package the pages as normal
VFS software with content-addressed provenance rather than embedding a
browser-only help copy.

This is separate from the ABI-staging MVP. The initial work should inventory
upstream POSIX/man-page licensing and source roles, decide which pages are
generated versus imported, and add a basic `man` smoke test in Node and the
browser product that ships them.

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
Current examples include destroy-progress subscriptions, kernel-realm
destruction, and session demo-config/gallery/tracked-demo contracts.
The WebMCP launch test also retains a stale erased type import from the
removed session `gallery` module. Prepared classification keeps that test
enabled but does not repair the type path; resolve it during contract/test
maintenance before restoring source-only admission.

### Detect source and ABI changes during long build plans earlier

Persistence development exposed late failures when a running source-only
build plan outlived changes to its kernel inputs or ABI snapshot. The snapshot
participates in library/program cache identities; a source edit can also
invalidate a documentation package's kernel prerequisite. A plan that was
valid when started can therefore finish substantial independent compilation
before rejecting its prerequisite or final program-authority receipts.

Consider an explicit immutable input snapshot or an early input-change check
before scheduling further nodes and publishing the projection. Report the
changed contract and preserve valid completed cache entries for a fresh plan.
Do not bypass provenance checks, restamp stale sealed packages or silently
mix projections to salvage the old plan. Separately evaluate whether any
cache-key granularity can safely distinguish guest and host ABI additions;
that requires compatibility evidence, not just a desire to avoid rebuilding.
Observation timeouts alone are not evidence that a build stopped or needs
replacement.

## Kernel

### Serve system-wide process and memory figures

`sysinfo()` fails with `ENOSYS`, and procfs serves no `/proc/stat`,
`/proc/meminfo`, `/proc/uptime`, `/proc/loadavg` or `/proc/sys`.
`/proc/<pid>/maps` lists only part of a process's mappings, and the user
and system times `wait4()` reports for a child can exceed its wall time.
So the toybox package does not ship `top`, `uptime`, `free`, `vmstat`,
`w`, `pmap`, `time` or `sysctl`, which would print zeros or wrong figures,
or fail. Serve these from kernel-owned state, then add those applets to
`packages/registry/toybox`. `setpriority()` also changes only the calling
process, so `renice -p` on any other process fails with `ESRCH`.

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

Completeness is a core Kandelo feature and a platform advantage. Exposed
interfaces should provide faithful semantics across processes, guest widths,
and Node/browser hosts. Track missing behavior as platform work with explicit
completion criteria. Passing a port's exercised paths is supporting evidence;
the full supported interface contract remains the goal. Epoll is a Linux
extension, alongside Kandelo's broader POSIX conformance work.

The [epoll contract and behavior matrix](epoll.md) records the implemented
semantics and current gaps. Complete the following work:

- **Expose `epoll_pwait2` through the normal platform path.** Add both SDK
  targets' headers and libc wrappers, syscall assignment and metadata,
  marshalling, kernel dispatch, and Node/browser wait handling. Validate
  timespec precision, invalid arguments, null/infinite and zero timeouts,
  monotonic deadlines, interruption, cancellation, and atomic signal-mask
  restoration. Account for semantic and structural ABI changes normally.
- **Share inherited datagram and display-device readiness state correctly.**
  Move datagram queues and the mutable socket state that belongs to an open
  file description into shared backing. Give inherited Kernel Mode Setting
  (KMS) descriptors the correct shared event state instead of reconstructing
  an empty event ring on fork. Preserve process-owned state
  separately. Parent and child must observe the same queue mutations,
  shutdowns, readiness notifications, and final-owner cleanup through aliases
  and sibling-only retained descriptors. These are platform correctness gaps
  to fix, including their effects on poll and epoll.
- **Complete notification history for supported network adapters.** Define
  and validate the adapter contract for real receive/send notifications,
  including arrivals while an object remains ready and drain/refill between
  waits. Provide reusable adapter conformance tests and add history wherever
  the backend can support faithful edge/exclusive delivery. Keep explicit
  `EOPNOTSUPP` for adapters that cannot provide it until that gap is closed.

Audit the remaining Linux facilities separately: suspend/capability behavior,
watch quotas, busy-poll controls, and entropy-pool readiness. Record which need
implementation and which have a demonstrated host boundary, with accurate
observable behavior. The current unprivileged no-effect `EPOLLWAKEUP` behavior
does not establish support for system suspend control.

Completion requires kernel and guest regressions, relevant conformance
coverage, Linux reference comparisons, and wasm32/wasm64 execution on Node
and Chromium, Firefox, and WebKit. Exercise cross-process queue consumption,
capacity edges, close/shutdown, one-shot rearming, exclusive waits, and cleanup.
Also validate an actual mio consumer once Kandelo target selection is added;
direct syscall probes alone do not establish that integration. Update the
behavior matrix and support status only after the corresponding evidence.

### Complete privileged inspection of kernel-generated virtual file bytes

The bounded file-read audit reproduces an existing host-inspection gap:
`readFileFromVfs("/proc/mounts")` returns `null` on the minimal checked-image
fixture even though native namespace stat recognizes procfs. The Rust
`inspect_namespace_read_file` dispatches bytes to tmpfs, rootfs or a foreign
host handle, but does not dispatch procfs to its existing native renderer.
Guest procfs reads have a separate implementation; this is not evidence that
guest reads fail or that procfs content should be stored in OPFS.

Complete that native dispatch and test host inspection against the same
authoritative virtual content as guest reads on Node and browser. Do not
synthesize procfs strings in TypeScript or treat a zero stat size as EOF:
generated files can produce nonempty content. Preserve ordinary-file bounds,
resource errors and namespace permissions. The bounded collector has separate
zero-size-hint and short-read coverage; that does not close this dispatch gap.

### Finish general resource admission and lifecycle hardening

The persistence memory audit exposed broader kernel and host ownership work.
These findings are not prerequisites for an OPFS byte-storage adapter or for
the next persistent WordPress checkpoint. They remain relevant to the broader
whole-system memory acceptance gate in [the durability contract](persistence-durability.md#release-acceptance-map).
This inventory records unfinished work, not demonstrated failures in every
listed path or a claim that existing admission limits bound total memory.

- **Packaged sudo versus demo account policy.** An ABI-54 in-memory WordPress
  control reaches a normal maker shell, but upstream sudo reports that maker
  is not in sudoers after stdin authentication. Inspect the actual passwd,
  group, sudoers and effective/supplementary credentials before attributing
  this to the image, libc or kernel. The sudo-lite fixture is a different
  program and cannot establish the upstream package's behavior. Do not grant
  passwordless access or change guest policy just to collect test logs; use
  the existing read-only Internals VFS inspector for diagnostics. This is an
  independent follow-up, not evidence of OPFS corruption or an established
  security vulnerability.
- **WebKit native memory reservation recovery.** The mixed persistent
  WordPress workload reached native constructor exhaustion even with the
  host's byte admission enabled. A final synchronous allocation attempt in
  the kernel realm then stopped independent worker-message delivery; private
  instrumentation placed the stall inside that attempt, after completed
  filesystem operations. Keep native construction in disposable workers and
  propagate refusal instead of retrying in the kernel realm. Investigate
  retired shared-memory wrappers and engine reservation accounting separately:
  modeled live bytes do not prove that JavaScriptCore can construct another
  memory. Do not raise ceilings, rely on finalizers for correctness, or report
  an allocation refusal as an OPFS corruption failure. After removing the
  fallback, normal three-engine post/upload recovery passes, but both larger
  WebKit workloads fail during guest mutations with process allocation errors.
  Sustained application acceptance is still open; returning a failure instead
  of stalling does not close native reservation recovery.
  The [native construction controls](measurements/2026-10-23-webkit-memory-construction.md)
  now reproduce reservation refusal without OPFS or substantial resident
  payload. Direct owner allocation passes that control and two real WebKit
  application workloads. The 1.33 source candidate removes factory selection
  after a separate read-only ownership review. Its rebuilt three-engine mixed
  workloads and both constrained-profile WebKit workloads pass, along with
  600 fork/exec churn cycles. Public 1.32 still uses the factory; 1.33 uses
  canonical construction. These scoped results do not promise a portable
  native allocation or collection deadline. Review
  earlier native-collection stalls and ownership before release; smaller
  ceilings merely postpone the synthetic failure.
  The [ABI 54 follow-up](measurements/2026-10-25-abi54-persistence-acceptance.md#liveness-follow-up-and-remaining-scope)
  captures a different post-maintenance HTTP failure while the latest memory
  constructor has completed and the kernel still answers independent echoes.
  Correlate guest-worker launch/exit and request progress before attributing
  a later stall to the earlier constructor hypothesis. Keep browser process
  ownership checks strict when native stack sampling cannot identify its target.
- **Resident nonpersistent file data.** Rootfs `Regular(Vec<u8>)` payloads
  grow through fallible `try_reserve` in `grow_file_bytes`, but are not charged
  to the shared storage-I/O ledger used by persistent caches and export plans.
  Include their retained capacity and growth overlap in the general resource
  accounting audit. This applies to nonpersistent roots and private image
  builder modifications, not persistent journal-backed file payloads. The
  composer now bounds patch-text inputs and configured-asset intake; those
  host intake limits do not establish native-wide file-data admission or
  aggregate process-memory acceptance. Preserve the distinction between an
  input limit, a memory budget and logical filesystem capacity.
- **Artifact metadata admission.** ABI marker reads no longer copy every
  function body; focused allocation regressions cover that removal. Full
  artifact-fact catalogs still retain signature, import/export and name
  collections. Shared signatures cloned for many imports can amplify a small
  input, so input/output byte caps are not an aggregate heap bound. Audit
  fallible metadata admission across ordinary artifact consumers separately
  from filesystem cache bounds. The new automatic-preparation service must
  use bounded checks or impose metadata admission before exposure; that is
  part of its release gate, not permission to defer its own work budget.
  Preparation binding now has a bounded scalar/index reader, including nested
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
- **Epoll allocation admission after main convergence.** Main's ABI 51/52
  epoll engine adds nested interests, source snapshots, fairness and parked
  wait leases. Persistence retains that implementation and its existing heap
  allocation model rather than substituting the prototype's older bounded
  epoll engine. Filesystem-cache pressure must not change its readiness or
  signal-mask semantics. Audit these new collections, deep-copy overlap and
  failure ordering separately before claiming whole-system memory bounds;
  the earlier prototype's allocation-refusal test is not proof for main's
  different engine. Preserve main's full epoll behavior matrix during that
  audit. Persistent block-cache bounds do not establish epoll memory bounds.
- **Wait and wake delivery.** Wait-source arrays, sleeper records and returned
  wake/cancellation cohorts need an ownership and allocation-order audit.
  Cancellation, process teardown and readiness delivery should consume already
  prepared storage or stream results, rather than needing a fresh allocation
  after retiring the authoritative waiter. Preserve execution-generation
  identity, exactly-once completion and retry-target pin release across exec,
  exit, timeout and cancellation. This is distinct from moving host parking
  policy into Rust; neither change should hide or lose a wakeup.
  Main's ABI-54 native wait engine adds `wait_park` maps, completion storage
  and retirement cohorts that still need that broader accounting review.
  Its Rust ownership does not itself establish aggregate memory admission.
  Preserve native generation checks and process retirement while auditing
  those collections; filesystem payload admission is a separate contract.
- **Timed asynchronous subscriptions.** Repeatedly racing the same pending
  promise against a timeout does not remove the losing promise reactions.
  A slow but healthy operation can therefore retain one callback cohort for
  every timed retry until it finally settles. Audit other long-lived retry
  and cancellation paths for this ownership pattern. Persistent deferred reads
  now use a shared settlement signal with admitted, removable wait listeners;
  that fix does not prove other queues are bounded. Require actual listener
  removal and timer cleanup on timeout as well as successful completion, and
  test many retries against an operation that intentionally stays pending.
- **Terminal input.** Canonical line and cooked-input buffers still use ordinary
  byte vectors. Define truthful admission/backpressure before consuming input
  or producing irreversible echo/control effects. Preserve termios processing
  and retry behavior; replacing the container alone does not establish safety.
- **Host retention and retirement.** Inventory worker/channel registries,
  pending callbacks, timers, transport buffers and retained typed-array views.
  Tie release to the actual last owner and execution generation, including
  partial startup and failed shutdown. A view or AudioWorklet can retain an
  entire Wasm backing after the nominal machine owner is gone; a missing detach
  acknowledgement must not be mistaken for successful retirement. Demand-driven
  audio setup is a candidate to avoid unused owners, not proof that detach or
  same-page reboot is correct.
  Audit suspended async activations too: clearing an owner's descriptor field
  does not establish release if a pending function still holds its argument
  or local view across an unresolved await. Defer acquiring a backing until
  the awaited prerequisite settles, and keep thin public wrappers synchronous
  when they can directly return an owned promise. Preserve synchronous
  activation/error semantics and terminal late-completion checks; do not use
  presumed engine optimization of dead locals as the release proof.
- **Stage VM growth before authoritative mutation.** The storage-mapping
  work adds rollback for nonfixed `mmap` when process-memory growth fails.
  Audit `brk` and `mremap` for the same ordering: a host allocation failure
  after a Rust VM change must not leave the guest observing an error while
  authoritative address-space state has changed. Fixed-map pre-growth also
  cannot undo the physical memory growth when later preparation refuses.
  Prefer explicit preparation/commit ownership and test genuine engine
  allocation failure, not only logical-budget rejection. These are remaining
  audit questions, not evidence that generic VM rollback is complete.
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
`crates/runtime-core/src/wait_queue.rs`, `host/src/kernel-worker.ts`,
`host/src/worker-main.ts`, `host/src/runtime-memory-profile.ts`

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
`host/src/storage-close-ledger.ts`, `host/test/storage-close-ledger.test.ts`
and `apps/browser-demos/test/fixed-rootfs-persistence.spec.ts`. Use them as
starting points for the broader audit, not as evidence that unrelated
subsystems already satisfy these rules.

### Separate durable host installs from ordinary filesystem writeback

Completed `writeFileToVfs` calls on both hosts sync through Rust before their
success response. This fixes cached suffixes disappearing on immediate refresh,
but it is a rootfs-wide durability fence and not atomic replacement. A worker
interrupted before acknowledgment can leave a partial destination. An asset
installer that trusts existence alone can subsequently mistake it for a complete
install. Audit profile assets, activity dependencies, exchanges, editor uploads,
and other host-fed file publication boundaries separately from guest POSIX
`write`/`close` semantics.

Prefer a Rust-owned atomic publication path: bounded writes to an unpublished
inode or same-filesystem staging file, a data durability fence, atomic rename,
and durable namespace publication before acknowledgment. Failed or cancelled
installs must not replace a good destination; restart must distinguish unfinished
staging from published data. Group related installs behind an explicit batch
fence instead of removing the final fence or syncing every guest write. Preserve
Node/browser parity, error propagation, quota admission and bounded staging.

Ordinary writeback still needs evaluation of bounded dirty-age/group-commit
policy so idle dirty files do not depend solely on eviction or application
sync. Such a policy bounds the loss window, not absolute durability for every
successful `write`; `fsync`/`fdatasync`/`sync` must remain explicit fences.
Measure journal transaction counts, flush latency, foreground syscall stalls,
and complete application throughput before changing batching or cache budgets.

Dedicated host storage workers are an experiment, not an assumed speedup.
They may own positioned byte I/O, but Rust must retain cache, journal, recovery
and commit-order authority; process workers must not open OPFS. Forwarding a
synchronous read to another worker still stalls its calling kernel unless the
pipeline changes, and adds queue/wakeup costs. Any asynchronous design needs
bounded in-flight buffers, ordered durable acknowledgments, cancellation and
shutdown fences, and fault tests across worker death and quota exhaustion.
Profile first to separate I/O wait from Rust bookkeeping and transaction cost.

### Bound long kernel entries that starve audio

Browser audio stutter under load comes from the kernel Worker, not from the
relay or the mixer. In the measurements behind
[OSS virtual channels](superpowers/specs/2026-12-04-oss-virtual-channels-design.md),
91 % of underruns under load were late producers, each behind one kernel
entry of 190 ms–1.6 s: `read` over many `/usr` files, `getdents64` over
large directories, and process launch. No guest can `write()` and nothing is
relayed during such an entry, and it outlasts any reasonable audio lead.
Trace which part of those paths takes the time (a lazy image file is a
suspect, not established), then bound or split the work so the kernel Worker
returns to its queue. An OSS mmap fast path would let a producer fill its
buffer without a kernel entry, but the relay would still wait. A dedicated
audio Worker would not help on its own.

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

### Separate audio activation from kernel-memory attachment

The browser eagerly prepares an AudioWorklet with the kernel's shared PCM
memory even when no guest opens `/dev/dsp`; global user gestures resume it.
Checkpoint 1.16 shell traces confirm zero stream generation and empty cursors
on transports whose retirement later fails. Consider separating a trusted
gesture's audio-context unlock from attaching the kernel buffer on actual
guest audio demand. Preserve automatic later playback and explicit audio API
behavior; an unused guest stream is not evidence that an already-attached
worklet released its memory.

In five repeated WebKit shell checkpoints, the context reports running while
its clock remains zero. An immediate real-suspension diagnostic also fails
all five checkpoints, so changing suspension order alone is not a proven fix.
Fresh-context worklet lifecycle cases pass on Chromium and WebKit and do not
explain the full application failure. Trace actual processor construction,
message delivery and memory release before changing retirement policy. Keep
missing detach acknowledgements visible; do not replace them with elapsed
time, a suspended context, or an assumed absence of audio activity.

A private actual-module diagnostic narrows this further: the processor is
constructed, but its render callback never runs and its shared detach witness
remains unset at 50, 500 and 900 ms. The real detach handler eventually runs
near the existing one-second deadline. Suspending the context before posting
detach also fails all three repetitions. This is not merely a late main-thread
acknowledgement, and neither suspension ordering nor a small shared witness
is a proven retirement fix. These observations concern the existing eager
attachment in the real shell application; they do not establish a general
WebKit audio limit or justify changing the filesystem's durability contract.

The checkpoint 1.18 combined application run reproduces the shell detach
failure after it did not occur in 1.17. Do not count the intervening passing
run as a diagnosed fix. Its separate WebKit mixed WordPress workload stalls
after content and alias comparison, before completing the inode `stat`
command substitutions. The new failure capture includes the active journal
and its activation controls, not just the checkpoint base. Strict native
recovery and real Bash metadata commands succeed against those captured
bytes on Node without changing the original capture. This narrows the
investigation but does not prove WebKit process execution correct or connect
that stall to PCM retirement. Keep both failures visible in release evidence.
An isolated WebKit kernel subsequently runs the captured current state and
the actual metadata commands successfully too, using the application's normal
lazy-asset mapping. Investigate the full application's services, concurrent
work and lifecycle history rather than assuming that this passing isolated
run diagnoses the stall or establishes correct release behavior.

The subsequent demand-driven host candidate separates context activation from
worklet transport attachment. It avoids creating an unused kernel-memory owner,
but does not establish reliable detach for an already attached, nonprocessing
WebKit worklet. Retain that distinction in future audio work. Pending module
preparation now has bounded shutdown and terminal late completion; that targeted
ownership fix does not prove all other host promises or queues are bounded.

### Exercise synchronous process-worker construction failure

A private boot-measurement fixture accidentally changes a kernel worker's URL
base to a blob URL. Its process-worker constructor then rejects the normal
root-relative asset URL before the guest starts. The subsequent cleanup logs
that it retains pid 100's exact process-memory registration because unregister
would re-enter an active kernel export. The fixture is corrected to preserve
the original worker URL; no production persistence change is needed for that
measurement error, and no escaping registration leak is established.

Keep the general failure path as future lifecycle hardening: inject a
synchronous process-worker constructor exception, prove terminal spawn failure,
and verify deferred unregister and exact inherited-resource reclamation after
the original kernel entry closes. Exercise both hosts where applicable. Retain
ownership until that proof exists rather than declaring a reentrant cleanup
successful. This is not an OPFS persistence prerequisite or a diagnosis of the
earlier WordPress failures.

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

**Files:** `host/src/worker-adapter-browser.ts`,
`host/src/worker-entry-browser.ts`, `host/src/fork-replay-gate.ts`,
`host/src/browser-kernel-worker-entry.ts`

### `sys_openat` duplicates `sys_open` logic
`sys_openat` reimplements umask application, file type determination, creation flag stripping, and O_CLOEXEC handling rather than sharing code with `sys_open`. Consider extracting a shared internal helper or implementing `sys_open` as `sys_openat(proc, host, AT_FDCWD, path, oflags, mode)`.

**Files:** `crates/kernel/src/syscalls.rs` — `sys_open`, `sys_openat`

### Fork deserialization lacks bounds checks on variable-length fields
`deserialize_fork_state` and `deserialize_exec_state` read length-prefixed fields (env vars, cwd, OFD paths) without capping the length. A malformed buffer could request a multi-GB allocation via `to_vec()`, causing OOM abort in `no_std`. Consider adding `if len > MAX_LEN { return Err(Errno::EINVAL); }` guards.

**Files:** `crates/kernel/src/fork.rs` — `deserialize_fork_state`, `deserialize_exec_state`

### `deliver_pending_signals` silently discards handler call errors
When `host_call_signal_handler` fails (invalid function table index, handler throws), the error is discarded via `let _ =` and the signal is consumed (already dequeued). Consider falling back to the default action on handler failure, or re-raising the signal.

**Files:** `crates/kernel/src/wasm_api.rs` — `deliver_pending_signals`

### Make cross-process shared memory immediate and futex-addressable

Anonymous `MAP_SHARED` inherits one host-owned backing across fork; SysV SHM,
mappings of files the kernel owns, and stable-identity host-file mappings
share backings across separately attached or mapped processes. Because each
PID still owns a different WebAssembly `Memory`, coherence happens only at
syscall boundaries: the host (for the objects whose bytes it owns) or the
kernel (`SharedMappingTable`) merges bytes changed relative to a process's
snapshot and then imports peer changes, the kernel's half when a peer's
syscall completes. A direct store does not immediately change another
PID's memory, and futex WAIT/WAKE cannot target the peer's separate
`SharedArrayBuffer`.

Closing this gap requires a memory architecture or host protocol that supports
both immediate observation and wakeups, not just periodic byte merging. Any
design must preserve independent process address spaces, fork continuation,
Node/browser parity, and signal/cancellation behavior. It also needs explicit
performance evidence: the current boundary coordinator runs in the syscall hot
path, and its cost has not yet been established by before/after micro and full
application benchmarks on both hosts.

**Files:** `host/src/kernel-worker.ts`, `host/src/worker-main.ts`,
`host/src/browser-kernel-worker-entry.ts`,
`host/src/node-kernel-worker-entry.ts`, `crates/runtime-core/src/memory.rs`

### Close the remaining regular-file `MAP_SHARED` gaps

Two kinds of regular file are mapped differently, by whoever owns their
bytes, and each has gaps.

**Files on a host-mounted directory** (Node `extraMounts`, session seeds, a
host-backed scratch mount; OPFS where a host mounts it) go through the host
page cache, which deliberately rejects objects it cannot identify or keep
alive safely. Node and supported OPFS browsers provide exact live-handle
identity; OPFS uses session-scoped inode tokens and preserves an open object
across rename and unlink. Initial mappings retain the descriptor's live
handle rather than reopening its remembered pathname, and separate mappings
of one file converge at syscall boundaries.

**Files the kernel owns** (everything under `/` and the scratch mounts,
including `/tmp` and `/dev/shm`, and memfds) are kept coherent by the
kernel's shared-mapping table (`SharedMappingTable` in
`crates/runtime-core/src/memory.rs`), which pins the file for its mappings
and sees descriptor writes through a per-file content generation. It
publishes every mapping of a file before a descriptor syscall touches the
file's bytes (`descriptor_fence_for`), as the host does for its kind, and
pulls mappings lazily, when a peer's syscall completes, skipping processes
the host proves have not run since their last pull. What remains is cost
rather than a semantic gap, in order of expected value:

- the host still enters the kernel at every syscall *entry* of a process
  holding a kernel-owned mapping, only to synchronize SysV attachments; a
  process with file mappings alone could skip that call;
- the quiescence query is one host import per pulled process; a completion
  that pulls many processes could ask once for all of them;
- kernel-direct wait completions (`publish_transfer_directly`) are refused
  for any process with a shared mapping and could run the completion pull
  in the kernel instead;
- SysV attachments, host-owned anonymous and host-file mappings, and DRI
  CPU-buffer import synchronization still compare at every boundary, and
  could adopt the same pull-and-prove protocol;
- a comparison still reads the whole mapping. Only a store barrier in the
  SDK (a program-ABI change with a per-store cost) could make it
  proportional to the bytes actually written.

Both kinds share the observable VM gaps: stores beyond the current file
size are zero-filled or discarded instead of raising Linux `SIGBUS`, and
writers outside Kandelo's direct file syscall paths do not invalidate
cached pages.

**Files:** `host/src/kernel-worker.ts`, `host/src/vfs/opfs-worker.ts`,
`host/src/vfs/vfs.ts`, `crates/runtime-core/src/memory.rs`,
`crates/runtime-core/src/kernel_file_mapping.rs`

### Re-evaluate the Linux-specificity of the VT keyboard input path

The framebuffer keyboard path is Linux-shaped end to end so that
Linux-VT software such as fbDOOM runs unmodified. The host encodes key
events as single-byte Linux console MEDIUMRAW (`byte = keycode`, bit 7
set on release) in `host/src/framebuffer/browser-controls.ts`, the
kernel carries those bytes opaquely, and the guest decodes them. The
kernel also answers three Linux-VT keyboard ioctls
(`KDGKBTYPE`/`KDGKBMODE`/`KDSKBMODE`) on the process's terminal fd as
compatibility stubs: they report a Linux VT keyboard with sensible
defaults and treat mode changes as a no-op, without translating the
byte stream.

This is deliberate Linux-observable compatibility at a non-POSIX
boundary — VT keyboard input has no POSIX equivalent — but it has not
been evaluated as a long-term contract. Revisit whether the MEDIUMRAW
encoding and the VT-ioctl stubs are the model we want, whether they
should sit behind an explicitly documented input-device boundary, and
what the correct behavior is for non-VT consumers. Any change must keep
existing Linux-VT guests working and preserve Node/browser parity.

A Firefox Doom save/quit regression also observed a released MEDIUMRAW key
byte (`0xc4`, F10 release) reaching the restored interactive shell and prefixing
its next command after Doom exited on the key press. The fixture clears the
pending input line with Ctrl+U before probing that shell's exit status. Audit
display-owner transitions and outstanding key releases so a frame's input
cannot become command-line bytes after termios restoration. This observation
does not establish a browser defect and is separate from filesystem durability.

**Files:** `crates/runtime-core/src/syscalls.rs` (VT keyboard ioctls),
`host/src/framebuffer/browser-controls.ts`
(`encodeLinuxMediumRawKeyCode`), `crates/shared/src/ioctl_contract.rs`,
`docs/posix-status.md`

### Fix the three UDP routing defects behind both hosts' expected failures

PR #1600 made the Node and browser conformance runners boot the same machine (eth0 at 10.0.2.15/24 behind the egress gateway), and three UDP defects then showed up identically on both. They stay listed in `UDP_EXPECTED_FAIL` (`scripts/sortix-expectations.sh`), each with its exact output, and are described in `docs/posix-status.md`:

- **A loopback source routed off the machine.** A UDP socket bound to `127.0.0.1` (for example by an earlier `connect(127.0.0.1)`) can `connect()` to an off-machine address and keeps its loopback source. Linux refuses that route with EINVAL once a route exists (`udp/connect-loopback-reconnect-wan-getsockname`, which prints `127.0.0.1:same port`).
- **No local delivery to the machine's own address.** A datagram sent to the machine's own eth0 address is handed to the egress gateway, which answers EHOSTUNREACH, instead of being delivered on the machine (`udp/cross-netif-loopback-send-lan-recv`). Linux keeps its own addresses in the local routing table.
- **The link's broadcast address cannot be bound.** `EgressLink.bindUdp` refuses `10.0.2.255` with EADDRNOTAVAIL; Linux allows binding a local broadcast address (`udp/bind-lan-subnet-broadcast`).

Each fix changes what an existing call returns, so they need an ABI version bump and a regenerated `abi/snapshot.json` (`docs/abi-versioning.md`). Remove the three entries from `UDP_EXPECTED_FAIL` in the same change and update `docs/posix-status.md`. The two remaining entries (`connect-wan-send-reconnect-loopback-send`, `shutdown-r-send`) are the real boundary: no UDP datagram leaves the machine.

**Files:** `crates/runtime-core/src/syscalls.rs` — `sys_connect_impl`, `udp_send_datagram`, `cross_process_loopback_udp_route`; `host/src/networking/egress-link.ts` — `bindUdp`; `scripts/sortix-expectations.sh`

### Close the POSIX gaps both hosts list as expected Sortix failures

Since PR #1600 the Node and browser Sortix runners share their expected failures, so these gaps are listed once, with recorded reasons:

- **`pathconf(_PC_FILESIZEBITS)` is indeterminate.** `filesystem_pathconf_value` returns -1 for it on every filesystem (`basic/unistd/pathconf`, `fpathconf`). Each filesystem should report the bit width it can actually address. Check that file offsets beyond that width fail with EFBIG rather than wrapping; a 64-bit offset narrowed to `usize` in the 32-bit kernel is a suspected case, not yet verified.
- **Thread CPU-time clocks are not recognized.** musl encodes a thread's CPU clock from `pthread_getcpuclockid()` as `(-tid-1)*8+6`; `host_clock_id` only recognizes the process encoding, so `clock_gettime` returns EINVAL (`basic/pthread/pthread_getcpuclockid`). More broadly, the CPU-time clocks report elapsed monotonic time rather than CPU usage (`docs/posix-status.md`).
- **There is no `/dev/log` receiver.** `openlog`/`syslog` find nothing to connect to (`basic/syslog/closelog`, `syslog`). A kernel-owned datagram receiver with a bounded, readable log would close it.

Remove each entry from `scripts/sortix-expectations.sh` when its gap closes; a pass on an expected failure fails the run on both hosts.

**Files:** `crates/runtime-core/src/syscalls.rs` — `filesystem_pathconf_value`, `host_clock_id`, `is_encoded_process_cpu_clock_id`; `scripts/sortix-expectations.sh`

### Read `PR_SET_NAME` names only up to the terminating NUL

The `prctl` marshalling in `libc/glue/channel_syscall.c` always copies 16
bytes for `PR_SET_NAME`, whatever the name's length. Linux reads the
name only up to its NUL, at most 16 bytes, so a short name at the end of
readable memory succeeds there. Check and fix this before enabling thread
names in the generic Qt build (row 5 of the table in "Build Qt as a
generic POSIX Unix instead of Linux").

**Files:** `libc/glue/channel_syscall.c`

## Graphics

Graphics run on the Rust GPU stack
([design](plans/2026-11-27-rust-gpu-driver-design.md),
[architecture](architecture.md#kernel-gpu-execution-kgpu)): the guest's
EGL and GLES2 driver owns GL state and validation, the kernel owns
submission and fences, and a kernel-owned GPU worker runs the commands on
WebGL 2. That stack replaced the earlier plan here to move GL authority
out of the host bridge and into a GPU worker, and the Rust GPU switch
deleted the bridge. The items below are what the switch left open.

### Explore how to keep GL programs from having to trust one another

**Tags:** security

**The problem.** Every GL program on a machine can read and write the
memory of every other GL program there, and of the compositor, the
terminals and whatever they start. kgpu serves only the members of the one
memory group created with the GPU attribute, and they share one
physical `WebAssembly.Memory`. Translation enforces program semantics; it
is not a security boundary
([shared memory groups](shared-memory-groups.md#purpose-and-trust),
[kgpu security model](architecture.md#security-model)).

Group admission also ignores guest credentials, so the exposure crosses
guest user IDs. A member running as an ordinary user can change the
memory of a root member, and a setuid program that joins the group can
be tampered with by its peers. Guest processes run as uid 0 by default,
so nothing separates them today, but as it stands a graphical machine
can never separate its users, however its images are set up.

**What to explore.** Find a way to make group membership grant no more
than processes could already do to one another under POSIX credentials.
These are starting points, not a decision:

- **Remove the need.** Let programs outside a group use kgpu, with the
  kernel copying their submissions in, so only programs that need shared
  memory join a group.
- **Tie admission to credentials,** as Linux's `ptrace` access check
  does. A group would belong to one set of user and group IDs, a process
  with different ones could not join, and exec of a setuid or setgid
  program would leave the group or be refused.
- **Narrow a group's scope.** One group per user or per session instead
  of one per machine.
- **Run desktops as an ordinary user.** Images would start the
  compositor and GL programs without root and keep root for system
  services, so a credential rule has something to separate.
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

On Firefox, `kandelo-sfwbar.spec.ts` (the task-tooltip step) fails because
text typed for the second Foot lands in the first: SFWBar's task button
then reads "foot", and the check never finds its tooltip. Hover delivery
and GTK's tooltip work. Kandelo already drops unchanged absolute pointer
values and empty input frames, as Linux does, which fixed the focus steps
before it. The remaining lead is that Firefox reports canvas
`pointerenter`/`pointerleave` at the stale pre-lock position after pointer
lock is released, and the page forwards that position, so Sway moves
focus to the window under it. Bound the source step in the page's input
path, fix it there, and pin it with a test at that layer.

### Benchmark the Rust GPU branch against develop

The general benchmark suites (`benchmarks/run.ts`) have not been run on
the Rust GPU branch against develop, on Node or in the browser. The
footprint was compared, but
syscall-heavy and CPU-heavy suites may move with the grouped translator
and the new kernel paths. Run every suite on both hosts against the
develop commit the branch merged, alternating the order, record the
artifact hashes, and report any regression above the run-to-run spread.

### Rerun dEQP on the final stack

The last full dEQP-GLES2 and dEQP-EGL runs
([kgpu conformance](graphics/kgpu-conformance.md)) predate the switch,
which moved the driver into the SDK sysroot, retired the first kgpu
interface and added errors and a submit flag to the second. Rerun
dEQP-GLES2 `all` and the dEQP-EGL families on Firefox, WebKit and
Chromium from the world-rebuilt `graphics-cts`, and triage every new Fail
against the slice 7 record.

### Run the full conformance suites on the switched tree

The switch changed the kernel's DRI paths, the sysroot and libc glue, but
libc-test, Open POSIX, Sortix and the runtime-workaround suite have not run
on that tree. The last libc-test run (Rust GPU slice 7) had 306 passes,
17 expected failures and none unexpected. Run them after the world
rebuild, and reproduce any new failure on develop before calling it
pre-existing.

### Find the WebKit dock delay

Replacing a game from the dock takes about 1.4 s on WebKit. The slow phase
is the new process Worker's start: about 1.05 s between the kernel's
module compile and the Worker's first message, against 0.04–0.08 s on
Chromium and Firefox. It was constant in four replacements and appeared
in one of nine later launches. Find what WebKit does in that time
(module transfer, Worker script fetch or instantiation) and fix it at the
owning layer.

### Soak the WebKit Service Worker with kgpu machines

A long WebKit soak of repeated machine switches lost its Service Worker
context at cycle 77 (follow-up F3 of Rust GPU slice 7). It was not rerun.
Repeat the soak, find whether WebKit ends the Service Worker or Kandelo
loses its registration, and fix the owning layer.

### Start GL programs from an ordinary terminal

A GL program typed by its name in an ordinary terminal fails
`eglInitialize` with the driver's one `EOPNOTSUPP` line, because the
driver serves only processes in the memory group that has the GPU and a
plain exec stays outside every group. The old GL stack ran such programs
on ordinary machines, so this is a loss users can see (maintainer
decision M3). A user can start one with `kandelo-memgroup`: `-n display
-- PROGRAM` joins the display group while it lives, and `--name display
--create --memory 512M --gpu -- PROGRAM` creates it when it does not.
What remains is starting it with no prefix: a decision in `runtime-core`
that an exec of a program built for the GPU asks for the machine's GPU
group, with Node and browser tests.

### Revive labwc

labwc is excluded from the supported build and its specs are skipped
(maintainer decision M4); its port's source stays in
`packages/registry/labwc`. Reviving it means relinking it through the SDK
sysroot's `-lEGL -lGLESv2`, adding a grouped output, and re-enabling its
Node smoke and browser spec on a display machine.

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
reaches no host: applying it does nothing. Removal paths (pipes, the
process table, atomic commits, KMS ioctls, owned resources) and about
eight tests still use it as the record of a final release. Replace it
with what those callers actually need, or remove it with its tests'
assertions moved to the kernel's BO registry.

### Let detached threads exit in memory-group processes

A detached thread that exits inside a memory-group process crashes the
whole process with SIGSEGV; ordinary processes are unaffected.
`libc/musl-overlay/src/thread/wasm32posix/__unmapself.c` unmaps the
thread's own stack and then makes the exit syscall, which still needs
that stack. In a group the unmap takes effect at once, so the syscall
faults. The fix is in libc, so it relinks every package and belongs with
a world rebuild. Found by the grouped exit-threads probe; joinable
threads, which that test and gtk3 use, are fine.

### Run the wlcompositor smokes grouped

Twenty-one `wlcompositor`-family Node smokes and `kandelo-wayland.spec.ts`
are skipped: their compositor and clients make dumb buffers, which a
display machine gives only to memory-group processes, and `wayland-demo`
has no grouped output. Add grouped outputs to `wayland-demo` and the
`scripts/build-programs.sh` fixtures they run, then convert the smokes to
grouped launches as the Cage and Sway smokes were (`groupedProgram`, and a
`memoryGroup` launch attribute naming the display group). mako, Waybar, Quickshell, qtgallery
and kclipd need the same.

### Reduce per-Worker memory

Each process runs in its own Worker, and each Worker costs about 33 MiB
of engine state on Chromium beyond its guest pages: its JavaScript VM,
its copy of the host module graph and its instances. A
Sway desktop with one Foot runs 10 to 12 Workers. Fewer Workers per guest
task, or lighter ones (production bundles instead of the development
server's per-Worker module graph), would cut every computer's footprint,
ordinary ones included. See
[Release the Workers of sleeping threads](#release-the-workers-of-sleeping-threads).

### Rework the CI browser job

The CI browser path now calls the supported `./run.sh prepare-browser`, a full
local build that may exceed the job's time limit on a cold cache. CI does not
run today and will be reworked before it resumes; budget the build then.

### Implement OpenGL ES 3.0 contexts

Deferred because Cage and Sway (through the wlroots GLES2 renderer),
SFWBar, ScummVM and Kandelo's own wlcompositor all use GLES 2, so ES 3.0 was not on the
desktop's critical path and would roughly double conformance-testing time.
WebGL 2 is close to ES 3.0, so most executor operations map directly; the
driver work is ES 3.0 state, GLSL ES 3.00 input in the front end, and
where WebGL 2 falls short: `glMapBufferRange` (a guest-side shadow with
write-back), ETC2/EAC texture formats (CPU decode where the browser lacks
them), texture swizzle state (applied by the emitted shaders), primitive restart that cannot
be disabled, and sync timeouts that must be polled. EGL needs ES3 configs and
contexts, and dEQP-GLES3 must be packaged and inventoried. A full design and
work breakdown is in the 2026-11-01 expansion plan (units G0-G13 and GC).
Today an ES 3 context request fails with `EGL_BAD_MATCH`.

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
`crates/runtime-core/src/kifs_v3/`, `host/src/vfs/lazy-fetch-bytes.ts`,
`images/vfs/manifests/shell/shell.kandelo-manifest`

### Investigate the WebKit fbDOOM WAD-drop failure
The test that is now `apps/browser-demos/test/kandelo-doom-exchange.spec.ts`
"dropping a WAD on the framebuffer loads it" failed in WebKit in three of three local runs on
2026-09-28, each at a different step: the 90 s wait for the restarted
fbDOOM to render, and a locator that never became visible. The drop itself
works — the screenshot shows the shell running
`/usr/local/bin/fbdoom -iwad /user.wad`, and the new fbDOOM initializing
through `HU_Init` before it stops making visible progress. Chromium passes
the same test, and WebKit passes the Load WAD button path, which uses the
same restart command.

That demo's keyboard input goes through the PTY (`ptyWrite`), not the host
stdin pipe that ABI 47 changed, and no old-code baseline was available
locally to compare against, so the failure is recorded here rather than
attributed. The investigation should: run the test on main in WebKit to
establish whether it predates ABI 47; compare what the drop path does
differently from the button path (synthetic `DataTransfer` drop, focus,
pane switching to the terminal); and capture the kernel's view of the
restarted fbDOOM (blocked syscall, fb0 ownership) when it stalls.

On 2026-10-21 the test passed in local Playwright WebKit on main at
`050922f79` (6 of 6 runs), and again with `/dev/fb0` released at exit
rather than at reap (6 of 6). Neither run reproduced the stall, so the
cause remains unknown; the entry stays open until a failing run can be
captured as described above.

On 2026-10-22 profile `ingest` was replaced by Kandelo exchange: the drop
now reaches the machine's agent, and DOOM's launch wrapper restarts fbDOOM
on SIGHUP instead of the browser typing a restart command. Re-run the drop
test in WebKit against the new path; if it does not stall, close this
entry.

### Replace the constrained public CORS proxy with an owned relay

The current public proxy has a narrow six-name request-header profile. A
Kandelo-owned authenticated relay should add explicit origin policy, private
network controls, rate limiting, abuse prevention, response limits, and
operational ownership. Once that capability exists, remove anonymous GET
omission mode and evaluate Node/browser transport parity without presenting the
current browser boundary as complete POSIX socket or HTTP fidelity.

**Files:** `host/src/networking/`, `apps/browser-demos/public/service-worker.js`,
deployment infrastructure and browser acceptance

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
profile, `BrowserCorsProxy.fetch()`/`project()`, the service worker, and the
development relay, together with their tests and the related text in
`docs/browser-support.md`. Simple `bytes=N-M` ranges then need no preflight
at all.

**Files:** `host/src/networking/browser-cors-proxy.ts`,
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

**Files:** `host/src/networking/browser-cors-proxy.ts`,
`apps/browser-demos/public/service-worker.js`, upstream proxy deployment

### Reject credentialed Fetch modes at the constrained proxy boundary

The constrained proxy rejects explicit credential headers, but a
service-worker `Request` can also carry a credential mode independently of its
visible header list. Before the proxy path is used for authenticated browser
traffic, reject `credentials: "include"` and other credential-bearing modes
instead of rebuilding them as anonymous requests. Add a real service-worker
test that proves rejection happens before dispatch.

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
preflight passes. Until then the decode path in `tls-network-backend.ts` is the
compatibility shim.

**Files:** `host/src/networking/tls-network-backend.ts`,
`host/src/networking/browser-cors-proxy.ts`,
`apps/browser-demos/public/service-worker.js`,
`apps/browser-demos/vite/dev-cors-proxy.ts`, upstream CORS proxy deployment

### Provide a real CA bundle at the shared `SSL_CERT_FILE` path on Node

Both hosts export `SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt`, but the
rootfs ships only `/etc/ssl/cert.pem`. The browser worker creates
`ca-certificates.crt` at runtime holding the per-session MITM CA; the Node host
creates nothing, so `SSL_CERT_FILE`-honoring clients (curl, openssl) find no CA
file on Node and external HTTPS from those clients cannot verify. git's remote
helper happens to fall back to libcurl's compiled-in real-root bundle, so the
gap is masked today and the Node git test only exercises plain HTTP. The Node
host should populate `ca-certificates.crt` with real roots (or the image should
ship it), so the same VFS image verifies real certificates on Node and MITM
certificates in the browser.

**Files:** `host/src/node-kernel-host.ts`,
`host/src/node-kernel-worker-entry.ts`, `images/rootfs/etc/ssl/`

### PTY terminal integration with xterm.js
The kernel has full PTY support (PR #181), and browser UI surfaces should use xterm.js-backed PTYs rather than plain `<div>` output with `appendStdinData`. Connecting PTY pairs to xterm.js gives proper terminal rendering (ANSI escapes, cursor, scrollback) and real terminal behavior (isatty=true, proper termios).

### Make the Internals Syscalls tab show live syscalls, with an end-to-end test

Reported on 2026-10-30: the Syscalls tab of the Internals panel shows nothing on a running machine. Not yet investigated. Trace it through the normal path before changing the UI: `SyscallsTab` subscribes with `host.subscribeSyscalls`, which depends on the kernel worker publishing syscall trace events. Add a Playwright spec that boots a machine, opens Internals → Syscalls, and requires live records to appear, so the tab cannot silently go blank again.

**Files:** `apps/browser-demos/pages/kandelo/panes/Inspector.tsx` — `SyscallsTab`; `web-libs/kandelo-session/src/kernel-host.ts`; `crates/runtime-core/src/syscall_trace.rs` (the kernel's trace ring); `host/src/kernel-worker.ts` (trace drain)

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
in deterministic image-build mode and each machine rotates its secrets on
first boot ("Reproducible VFS image packages" in
`docs/package-management.md`, which describes this gap in full). The
`lamp` image is not. Two builds under one key still differ in between 2
and about 76 files under `/data` (the count varies from pair to pair), all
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

**It waits on moving blocking waits into Rust.** The scheduler needs the
kernel to know which threads are blocked and to decide every wakeup, and
today it does not: `futex` wait/wake is handled entirely in
`host/src/kernel-worker.ts` (`Atomics.waitAsync` on guest memory; the Rust
`kernel_futex` is bypassed), and sleeps, `waitpid`, `rt_sigtimedwait` and
the poll/select/accept/advisory-lock retries are parked in host lists and
resumed by host timers, several polling every 10, 50 or 500 ms of real
time. A scheduler layered on those would still order threads by host
timing, and writing it in TypeScript would put kernel scheduling policy in
the host. Moving futex, sleep, timed-wait and `waitpid` parking into the
Rust wait queue (`crates/runtime-core/src/wait_queue.rs`, which already
owns the deadlines) comes first; the scheduler follows it. The rejected alternatives: a pinned,
content-addressed pre-bootstrapped `/data` as a build input (fixes one
package, and hides a still non-reproducible step behind a checked-in
artifact), or accepting `lamp` as non-reproducible.

**Files:** `images/vfs/scripts/wordpress-preinstall.ts`,
`crates/runtime-core/src/image_build_determinism.rs`,
`crates/runtime-core/src/wait_queue.rs`, `host/src/kernel-worker.ts`

### `check-determinism run` cannot fetch sources under its fake clock

`xtask check-determinism run` gives each of its two builds a fresh source
cache and, when `faketime` is on `PATH` (the Nix dev shell provides it),
runs them at fixed wall clocks in 2001 and 2029. Source downloads then
fail TLS verification ("certificate not valid yet: verification time
981191313") after eight attempts, so on a cold source cache the first
build fails dozens of packages and blocks what depends on them (observed
2026-09-26 with `--product browser-nginx-php`: 61 FAILED, shell and
nginx-php-vfs BLOCKED). The clock the check varies should reach the build
steps, not the source fetcher: fetch outside `faketime` (or seed both
variations from one verified source cache, which the source digests
already pin) and apply the fake clock only to the builds.

**Files:** `tools/xtask/src/determinism_check.rs`

### PHP-FPM workers cannot add opcache entries under prewarmed directories

`opcache-prewarm.ts` writes the cache tree it dumps
(`/var/cache/opcache/<system-id>/var/www/...`) as root-owned `0755`
directories. The nginx-php image's FPM workers run as `nobody` (uid
65534), so a worker that compiles a PHP file the build did not prewarm (a
file added or edited from the demo terminal, or a replacement for an entry
it rejected) cannot store it: on the Node host, `file_put_contents` into
`/var/cache/opcache/<system-id>/var/www/html` fails with `EACCES`, and a
new script's entry never appears. The prewarmed entries themselves are
read and used. (The kernel enforces the parent-directory permission check
on its own filesystems, so the store fails at `mkdir` rather than at the
file.) The same applies to
the WordPress and LAMP images, whose build deliberately does not prewarm
`wp-config.php`; PHP recompiles it on every request. The fix belongs in the image builders: give the cache tree
the ownership and mode the runtime writer needs, as the WordPress builder
already does for its database directory.

**Files:** `images/vfs/scripts/opcache-prewarm.ts`, the PHP image builders

### Compare WordPress REST upload request paths

Checkpoint 1.34 profiling observes a valid browser-generated PNG submitted
as REST multipart form data returning HTTP 400 with
`rest_upload_image_type_not_supported`, while the existing tested raw
`image/png` POST with `Content-Disposition` succeeds. Real media-library UI
uploads also have passing coverage. This is an observed request-path
discrepancy, not evidence of filesystem corruption or a diagnosed parser bug.
Retain a comparison of multipart and raw REST uploads before changing PHP,
HTTP transport or file-type policy; do not weaken image validation to hide it.
See the [profiling evidence](measurements/2026-10-23-wordpress-persisted-navigation.md).

### Define compatibility for restored lazy VFS images

Kandelo currently rebuilds and publishes canonical VFS images for the current
runtime; it does not persist a machine image for restoration across releases.
Old lazy images can describe deferred files whose authenticated bytes
depend on the producer's guest prefix and relocation inputs. If a later host
uses different relocation defaults, allowing the image to boot and consulting
those defaults on first access can produce bytes that no longer match the
image's registered size and digest.

Before downloaded, shared, historical, or persisted lazy images become a
supported cross-release contract, image admission needs an explicit strategy:
carry and authenticate every relocation input needed to reproduce the
producer's deferred bytes, or reject an incompatible image before boot. The
runtime must not silently reinterpret authenticated image content through
mutable host defaults and fail only when a deferred file is first opened.

**Files:** `host/src/vfs/`, `images/vfs/`, package image builders and metadata

### PHP builds differ between checkouts

On 2026-10-30 a full setup in a second checkout of main (`e4bca8639e`) failed with `php@8.5.12: concurrent cache winner differs from staged build`: the shared cache already held a php/wasm32 artifact under the same key, built in another checkout, with different bytes. The build preserved the winner and recorded receipts, and a rerun took php from the cache. An earlier instance of this class was an absolute checkout path embedded in an artifact (`kandelo.calltypes`, fixed in `scripts/build-musl.sh`). Compare the two builds' receipts and bytes to find what php embeds from its checkout, and remove it so builds under one key are identical wherever they run.

**Files:** `packages/registry/php/`, the local-build cache-winner receipts

### NetHack's in-Kandelo build is not reproducible

`packages/registry/nethack` compiles NetHack inside a Kandelo machine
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
| 11 | QML JS memory (bundled WTF) | memfd-backed pages; relies on Linux `MADV_DONTNEED` zeroing that Kandelo does not provide | plain `mmap`, zeroed by WTF | accept |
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

### Stage the SDK sysroot from output receipts instead of hand lists

`images/vfs/scripts/stage-sdk-sysroot.sh` copies the guest SDK's sysroot
out of the build machine's shared sysroot. Paths in musl's output receipt
(`.kandelo-musl.outputs.json`, written by `scripts/musl-output-state.mjs`)
are checked against their recorded digests after copying, but the receipt
covers only five `lib/` files plus `include/`. The rest of musl's `lib/`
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

### Move the Rust toolchain to an LLVM 23 nightly

The C/C++ toolchain is LLVM 23.1.3, while Rust stays on
`nightly-2026-04-27` with LLVM 22.1.2, and the guest `rust-llvm` (22.1.2)
and `rustc` packages match that nightly. Moving Rust to an LLVM 23 nightly
is a separate change: rebase `sdk/rust/std-kandelo.patch` and
`sdk/rust/libc-kandelo.patch` onto the new nightly, and move the guest
`rust-llvm` and `rustc` packages to the matching fork. LLVM 23's own CMake
build defaults to precompiled headers, which change KandeloCallTypes
compiler facts (see "Known gap: precompiled headers" in
`docs/sdk-guide.md`). The `clang` package turns them off; a `rust-llvm`
built from LLVM 23 sources needs the same.

**Files:** `rust-toolchain.toml`, `sdk/rust/`,
`packages/registry/rust-llvm/`, `packages/registry/rustc/`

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

Provide one shared C++ runtime that every C++ module in a process uses:
either a `libc++` side module that C++ side modules import, or exports
from a C++ main program that side modules link against. Define the
exception tag once in that runtime, so the libcxx package no longer needs
the patch. This changes how C++ side modules are linked and which symbols
a main program exports, so it needs an ABI review
(`docs/abi-versioning.md`) and a plan for side modules built against the
static archives.

**Files:** `packages/registry/libcxx/`,
`packages/registry/php/build-php.sh` (`intl.so`), `host/src/dylink.ts`,
`host/src/worker-main.ts`, `host/test/fork-dlopen-replay-e2e.test.ts`

## Performance

### Shorten the grouped syscall round trip

A syscall from a memory-group process costs about 35–40 µs on Chromium,
far more than an ordinary process's. LÖVE's 1 KiB reads made that cost
about 2.3 s of SNKRX's startup before its audio reads were fixed. Measure
where the round trip goes on each engine (the channel wake, the kernel
entry, the grouped memory copy) and shorten it at the owning layer.

### Grow libc's default stdio read buffer

musl's stdio buffer for a regular file is 1 KiB, so a program that reads
through `fread` (stb_vorbis, for one) makes one syscall per KiB. On
Kandelo each syscall crosses Workers, so that pattern is far costlier
than on Linux. A larger default buffer for regular files, sized from
`st_blksize`, would help every such program; measure its memory cost
against the syscalls saved.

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
worker and its executor, and defer the app page's own machine (about
180 MiB).

### Release the Workers of sleeping threads

Every guest process and thread has its own Worker for as long as it lives,
even while it sleeps. Each Worker is a whole JavaScript engine with its own
instance of the program and of every shared library the program links. Browsers
share compiled code between Workers, but not instances, and a
[memory group](shared-memory-groups.md) does not change that.

**Evidence** (2026-12-26, Chromium on macOS, all browser processes, one run
each; a local LXDE prototype with shared GTK 3 libraries, the memory fixes of
PRs #2336 to #2399, the GPU worker fix of #2360 and no user input):

| Desktop | Memory |
|---|---|
| Idle LXDE: 9 programs and 20 helper threads asleep, plus the X server | 2,220 MB |
| The same after ending the helper threads' Workers | 1,865 MB |
| The same after ending every sleeping Worker except the X server's | 1,242 MB |
| X server only | 785 MB |

Ending Workers this way breaks the desktop, so these are upper limits. The
1,242 MB also leaves out about 280 MB of the programs' own memory, which a
real implementation must keep. In a separate test an empty Worker took 2.6 MB,
one with the host's script 4.3 MB, and one that also instantiated GTK's 20
libraries about 25 MB. That one took about 35 ms to start. Its function table
was larger than GTK needs, so 25 MB is slightly high.

Everything a sleeping Worker holds can be made again, except its paused Wasm
stack. The ideas differ in what happens to that stack:

- **Save it and resume it in a new Worker**, as fork does. The fork
  instrumenter ([fork-instrumentation.md](fork-instrumentation.md)) would also
  have to cover waiting calls such as `poll`. This is the only idea here that
  reaches a program's main thread, and it needs no change to the program's
  source. We estimate about 1.5 GB for the desktop above: the 1,242 MB plus the
  programs' own memory. Programs and libraries need a rebuild, probably with
  an ABI bump. The cost in code size and speed is not measured.
- **Drop it and restart the thread at a function it names**, as Mach's
  continuations do for blocked kernel threads. The thread asks the kernel to
  sleep until an event and then call `f` on an empty stack, with the same
  thread ID, thread-local data and memory. It needs a new kernel call and a
  patch to each program or library that uses it, but no rewinding. GLib's
  `gmain`, `gdbus` and `pool-spawner` threads fit: they are loops that keep
  almost nothing on the stack between rounds. The patch must split GLib's loop
  around its wait, because GLib is in the middle of its own bookkeeping when
  it sleeps. It saves at most about 355 MB on the desktop above.
- **Let the engine hold it** with JavaScript Promise Integration. A paused
  stack cannot leave its Worker, so the threads of one process would share one
  Worker and one set of instances. They could not run in parallel, and a
  thread that blocks or spins without pausing would stop the others. Check
  browser support first; Safari's was unclear.

For the first two, signals, timeouts, locks, `pthread_join` and process exit
must behave the same while a thread has no Worker, and waking takes at least
the Worker's start time.

Two smaller ideas keep every Worker:

- **Instantiate only the libraries a thread uses.** A Worker with GLib's
  libraries alone was about 8 MB smaller than one with all of GTK's.
- **Fill the fork tables on first use.** The instrumenter gives each library a
  table of all its functions and a table of resume functions, which every
  instance fills at start. Leaving them empty saved 2 to 5 MB per process.
  Filling them on demand changes the ABI.

Moving host JavaScript to Wasm helps less than it may seem: we estimate up to
about 250 MB for the desktop above, because the engine makes the instances
either way. It does make a Worker easier to discard and rebuild. Wasm memory
cannot shrink, so a loader's scratch memory should be shared or reused.

### Revisit Binaryen's constraint-analysis pass

**Decision (2026-11-15): Kandelo skips Binaryen's `constraint-analysis`
pass. This is a deliberate, temporary choice; revisit it when a trigger
below fires.** Every `wasm-opt` run Kandelo makes at a level that schedules
the pass (`-O3`, `-O4`, `-Os`, `-Oz`) passes
`--skip-pass=constraint-analysis`: the fork instrumenter's post-instrumentation
`-Os`, the SDK driver's post-link job for modules that do not fork, and the
`-Oz` steps of the image-module and program-policy builds. The sites carry
the `[RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS]` tag; the
registry entry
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

**The abort.** On FFmpeg's `ff_spatial_dwt` built by LLVM 23, 133's pass
fails `!constraints.provesEverything()` at `-O3`, `-Os` and `-Oz`, so
`ffplay` could not be built. The fix is
[#9258](https://github.com/WebAssembly/binaryen/pull/9258), merged
2026-10-13 and in no release yet. The registry entry has a standalone
reproduction that the runtime-workarounds suite runs.

**Revisit triggers.** Re-measure when either happens:

- a released Binaryen contains #9258 (the abort is fixed; the registry run
  of the entry's reproduction reports `not-reproduced` on it);
- a released Binaryen contains
  [#9136](https://github.com/WebAssembly/binaryen/pull/9136)
  ("ConstraintAnalysis: Optimize `local.get`"), which makes the pass find
  more (and run about 30% slower). Its broader analysis is the most likely
  source of a real win and has not been measured on Kandelo; it postdates 133.

**Re-measurement procedure.** With the candidate Binaryen in the dev shell:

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

If the triggers fire and the re-measurement still shows no win, keep the
skip, record the new numbers here, and retire the registry entry as
described in its removal criteria (the skip is then a measured choice, not
a workaround).

### Revisit an optional wasm32 kernel build for IPC-heavy workloads
A May 6, 2026 prototype found that the Rust kernel can likely be built as
`wasm32-unknown-unknown` while keeping user-process pointer width independent
through the host's existing `ptrWidth` handling. The ABI 7 syscall channel
layout remained unchanged (72-byte header, 6 x i64 args, i64 return, i32
errno, 64KiB data buffer), and focused local tests covered wasm32 users,
wasm64 users, pipe IPC, and fork/exec on a wasm32 kernel.

The performance result was not stable enough to justify changing the default.
The first Node benchmark pass showed modest wins in some syscall and process
lifecycle paths, but the rerun was noisy: wasm32 process-lifecycle results
stayed close to the first run, while wasm32 syscall latency and wasm64 process
lifecycle numbers varied widely. Treat `kernel32.wasm` as a possible optional
artifact to investigate, not a replacement for the current wasm64 kernel path.

Any follow-up should:

- keep ABI 7 and wasm64 user-program support intact;
- keep the wasm64 kernel as the default until broader benchmark evidence exists;
- run all benchmark suites on both Node and browser hosts with repeated,
  alternating wasm32/wasm64 runs;
- check whether IPC time is dominated by host-side copying, wakeup scheduling,
  or retry logic rather than kernel pointer width;
- if the approach still looks useful, expose it as a separate `kernel32.wasm`
  build option.

### Copy between kernel and process memories with a multi-memory bridge module
Every byte that moves between a process and the kernel crosses two separate
`WebAssembly.Memory` objects. Wasm code can address only the memories it was
instantiated with, so today the kernel worker's JavaScript makes that hop, and
a pipe read travels pipe buffer → kernel scratch → the reader's syscall
channel area. Host-supplied stdin adds host → kernel scratch → pipe buffer in
front of that (ABI 47 made host stdin a kernel pipe so a forked child shares
fd 0 with its parent; see `docs/abi-versioning.md`).

A small reusable Wasm module could remove the JavaScript hop and the scratch
copies. It would import two memories (the kernel's and one process's, or a
pipe arena and a process's) and export only fixed-shape copies built on
cross-memory `memory.copy`. The host instantiates one per registered process
and places its exports in a table the kernel owns, and the kernel calls
through `call_indirect`, so no JavaScript sits on the copy path. A pipe read
then becomes one copy from the pipe buffer into the reader's destination, for
every pipe and socket, not only stdin. Importing existing memories reserves
no new memory, so this adds no declared ceiling for JavaScriptCore to charge.

The split must stay mechanism versus policy: the host supplies the bridge the
way it supplies the memory, and the kernel alone decides pid, addresses,
lengths, and ordering. Any follow-up should:

- verify multi-memory support in every shipped engine, JavaScriptCore first
  (V8 and SpiderMonkey ship it); without it the gain is not available on
  Safari/iOS;
- keep exactly one copy interface: if an engine lacks multi-memory, a
  JavaScript fallback (`Uint8Array.set`) implements the same interface and
  bounds, selected once at startup, never a second transfer implementation;
- rebuild a process's bridge when `exec` replaces its memory and create a new
  one for each `fork` child;
- keep bytes in kernel-owned buffers. Considered and rejected, 2026-09-28:
  leaving pipe bytes in the writer's memory (POSIX lets a writer reuse its
  buffer as soon as `write()` returns; a pipe outlives and is shared across
  writers), a shared pipe arena imported by every process (any process could
  read every pipe, and C cannot address a second memory), and a host-backed
  stdin stream that keeps all bytes in host memory (a second read path and
  more host surface to save one copy through a 64 KiB window);
- measure with the `stdin-throughput` and `syscall-io` suites on Node and
  browser, before and after.

### Close the Node gap in host stdin throughput
The `stdin-throughput` suite (24 MiB of host-supplied stdin read by one
process) measured the ABI 47 kernel-pipe path against the per-pid host
buffer it replaced on 2026-09-28, alternating runs at load average 6–10:

| Host | Per-pid host buffer (before) | Kernel pipe (ABI 47) |
|---|---|---|
| Node | 818, 796, 793 MiB/s | 691, 705, 679 MiB/s |
| Chromium | 727, 774 MiB/s | 800, 828 MiB/s |

Node is about 13–16% slower; Chromium is no worse (its runs take 30–33 ms and
the guest clock has 1 ms granularity there). The likely cause, not yet
profiled: the pipe holds 64 KiB, so 24 MiB takes about 384 refills, and if the
reader drains the pipe before the host refills it, each refill costs a
parked-worker wake. A second candidate is visible in the code: every refill
defers `notifyPipeReadable`, whose last step is a broad
`scheduleWakeBlockedRetries`, so 24 MiB schedules about 384 broad wakes of
every blocked retry. The follow-up should profile Node first; if wakes
dominate, refill within the kernel entry that drained the pipe so the reader
never observes it empty, and wake only this pipe's readers and pollers. A larger host-stdin pipe would also cut refills,
at a kernel-memory cost per spawned process. Copies are the less likely cause;
the bridge module above addresses them.

### Building small fork-instrumented SDL test programs takes minutes

The DRI resize and SDL2 evdev tests each build a small SDL2 program through the SDK, link it against the resolved SDL2, Wayland, xkbcommon and libffi packages, fork-instrument it and stamp it. On 2026-10-30 that took about 153 and 155 s, while the programs themselves ran in about 1 s. PR #1600 moved those builds out of the tests' time limits but did not make them faster. The split between compiling, linking and instrumentation was not measured; measure it first, then decide whether the instrumenter (for example its baseline when compiler facts are unavailable) or the link is the cost.

**Files:** `host/test/support/compile-sdk-fixture.ts`, `scripts/run-wasm-fork-instrument.sh`, `crates/fork-instrument/`

## Kernel — regressions

### wasm64 musl: missing `__NR_pselect6_time64` alias forces select() through SYS_select
`libc/musl-overlay/arch/wasm32posix/bits/syscall.h.in:109` defines `__NR_pselect6_time64 = __NR_pselect6`, so musl's `select.c` routes wasm32 through SYS_pselect6 (252). The wasm64 overlay omits that alias; musl falls through to `#ifdef SYS_select` and uses **SYS_select (103)** instead. The host gained a SYS_SELECT timeout-aware handler (kernel-worker.ts `handleSelect`) so this works correctly today, but as defense-in-depth the wasm64 overlay should mirror wasm32 — fewer code paths, single canonical entry point. Doing this requires rebuilding the cached wasm64 binaries (the libc.a baked into them changes), so it's a coordinated rebuild task.

**Files:** `libc/musl-overlay/arch/wasm64posix/bits/syscall.h.in`

### Audit other PR #383 callers that may have missed the `GLOBAL_PIPE_PID` migration
PR #383 (`fix(kernel): share AF_INET accept queue across fork — nginx multi-worker`, May 2026) moved injected-connection pipes to the kernel's GLOBAL pipe table. `kernel_pipe_{read,write,close_*,is_*_open}` now treat `pid == 0` as a sentinel meaning "use the global pipe table". The HTTP bridge in `host/src/browser-kernel-worker-entry.ts` and `NodeKernelHost` were updated; `apps/browser-demos/lib/mysql-client.ts` and `apps/browser-demos/lib/redis-client.ts` have since been fixed. **Audit any future call site that does `kernel.injectConnection(...)` and then `kernel.pipeRead/pipeWrite` with a non-zero pid** — it will be broken in the same way (silent EBADF; bytes never reach the accepted worker).

**Files:** `apps/browser-demos/lib/*-client.ts`, anything calling `BrowserKernel.injectConnection`. Convention: store `this.pid = 0` (or import `GLOBAL_PIPE_PID = 0`) for all pipe ops on injected pipes.

## Host runtime

### Preserve receipts for deferred Playwright storage cleanup

A persistence acceptance run can finish while another Playwright WebKit
browser remains alive. The conservative teardown then retains its storage
instead of sweeping a live browser's files. Persist the exact run-owned root
and staging-file inventory/identities when deferring, and include the retained
root in the warning, so a later no-browser/no-open-descriptor pass can safely
reclaim it. Do not infer ownership solely from a filename prefix or age, and
do not turn missing receipts into permission to sweep global WebKit storage.
This is test-runner housekeeping, not a filesystem durability guarantee.

### Await TLS record writes before closing their streams

ScummVM game-download and activity-replacement coverage exposed Chromium
page errors saying `Cannot write to a CLOSED writable stream`, independently
of the Firefox canvas failure. The stack reaches the vendored browser TLS
implementation's `writeTLSRecord`: its final
`clientDownstreamWriter.write(record)` promise is not awaited or returned.
The caller can therefore finish encryption before the stream write settles,
and a rejected write is not observed by its surrounding async operation.

Preserve write ordering and backpressure through record emission, handle
shutdown while encryption is pending, and retire stream owners explicitly.
Add deterministic deferred-write/close tests. Do not suppress browser page
errors in activity tests or treat an error-free game render as proof that
the download's asynchronous owners finished successfully.

**Files:** `packages/registry/openssl/src/tls/1_2/connection.ts`,
`host/src/networking/tls-network-backend.ts`.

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

### Complete SpiderMonkey nonblocking TLS cancellation and write ordering

The native Node compatibility layer now retries OpenSSL `WANT_READ` and
`WANT_WRITE` through the existing readiness dispatcher, which is sufficient
for ordinary HTTPS and npm traffic. Two lifecycle edges remain to harden:

- serialize concurrent writes per TLS handle so a later write cannot enter
  OpenSSL while an earlier write is waiting to retry; and
- retain a cancellation handle for a handshake that has not produced a socket
  object yet, so destroying the JavaScript socket can unlink its readiness
  watch and release the file descriptor, `SSL`, and context exactly once.

Add focused cases for two writes where the first returns `WANT_WRITE`, and for
socket destruction while a handshake remains pending.

**Files:** `packages/registry/node-compat/bootstrap.js`,
`packages/registry/spidermonkey/patches/0012-kandelo-node-compat-shell-entry.patch`

### Resolve main-script relative imports in SpiderMonkey Node compatibility

The installed cowsay package works through its public module API, but directly
executing its CLI currently fails to resolve `./index` relative to the package
entry script. Fix the main-script module base so normal installed bin shims can
run without an API-level invocation, then restore browser acceptance to execute
`./node_modules/.bin/cowsay Kandelo` through the ordinary shell path.

**Files:** `packages/registry/node-compat/bootstrap.js`,
`apps/browser-demos/test/kandelo-node.spec.ts`

### Match Node's exit status and timer order in spidermonkey-node

These differences from Node were observed on the Node host with the
current `spidermonkey-node`:

- A CommonJS main that throws an uncaught error, or leaves a promise
  rejection unhandled, exits with status 3; Node exits with 1.
- An ES module main runs through `_runEsmMain`
  (`packages/registry/node-compat/bootstrap.js`), which rewrites static
  imports and `import.meta.url` with regular expressions and evaluates
  the result as an async function body, not through the native module
  loader. Other `import.meta` properties fail: `import.meta.dirname`
  raises "import.meta may only appear in a module".
- `setTimeout(fn, 0)` and `setImmediate(fn)` queue microtasks
  (`packages/registry/spidermonkey/node-compat/adapter.js`), so they run
  before promise callbacks queued after them. Node runs those promise
  callbacks first.
- An exception thrown by a delayed timer callback is discarded:
  `KandeloRunDueTimers` in
  `packages/registry/spidermonkey/patches/0022-kandelo-async-subprocess.patch`
  clears it, and the process exits 0. Node reports an uncaught exception
  and exits with 1.

The node-compat inventory in `docs/posix-status.md` does not list these
yet.

**Files:** `packages/registry/node-compat/bootstrap.js`,
`packages/registry/spidermonkey/node-compat/adapter.js`,
`packages/registry/spidermonkey/patches/0022-kandelo-async-subprocess.patch`

### Runtime tuning for the default pthread limit
Kernel worker creation currently accepts `defaultThreadSlots`, and processes
that declare `__wasm_posix_thread_slots = -1` use that boot-time default.
The next step is a runtime control surface, likely under `/sys` or `/proc`,
so an integration can tune the host default pthread concurrency limit without
rebuilding the SDK output or recreating the worker.

**Files:** `host/src/browser-kernel-worker-entry.ts`,
`host/src/node-kernel-worker-entry.ts`, `host/src/process-memory.ts`

### Move pthread control channels to a separate Wasm control memory
WebAssembly multi-memory can eventually split guest process memory from
host/kernel communication memory. That would let pthread syscall channels,
spill buffers, and fork-save scratch storage grow in a separate per-process
control memory instead of being statically reserved in the guest process memory
prefix. Safari/iOS Safari support is not sufficient for this to be the only
browser ABI yet, so this remains future work with a single-memory fallback.

**Plan:** `docs/plans/2026-06-04-pthread-control-memory-multimemory-plan.md`

### Use a tracked dlopen memory arena instead of one mmap per side module
`host/src/worker-main.ts` currently allocates each dlopen side module's
linear-memory data with a synchronous anonymous `mmap` through the syscall
channel. That is intentionally correct for address-space accounting: the
kernel's mmap allocator records the range, so later guest mmaps cannot overlap
and zero side-module data/GOT by accident.

The cleaner version is a small per-process dlopen arena: reserve one tracked
anonymous mmap region on first `dlopen`, then suballocate side-module data from
that arena with the dylink alignment requirements. This would reduce syscall
traffic, avoid page-sized waste for many tiny side modules, and give `dlclose`
a clearer place to reclaim or recycle side-module data later.

**Files:** `host/src/worker-main.ts` (`buildDlopenImports`),
`host/src/dylink.ts` (`LoadSharedLibraryOptions.allocateMemory`).
### Clarify and encapsulate dlopen side-module memory allocation
`host/src/dylink.ts` exposes the lower-level `DynamicLinker` machinery used
to parse `dylink.0`, lay out side-module data, apply relocations, and resolve
symbols. The real process path is broader: guest C `dlopen()` enters
`libc/glue/dlopen.c`, calls the worker import in `host/src/worker-main.ts`, and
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

**Files:** `host/src/worker-main.ts` (`buildDlopenImports`),
`host/src/dylink.ts` (`DynamicLinker`, `LoadSharedLibraryOptions`),
`examples/dlopen/test.test.ts`, `host/test/dylink.test.ts`.

## User-space programs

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
SDK driver keep the 8 MiB default unless they ask for another size. MariaDB
still passes an explicit size because it links with raw clang, which does not
apply the SDK default or this check.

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

### Provide the missing complex-multiply and `__int128` conversion builtins

`libc/glue/compiler_rt.c` does not define `__floattitf` (`__int128` to
`long double`) or the complex-multiply helpers `__muldc3`, `__mulsc3` and
`__multc3`. Clang emits calls to them, and libc.a's `cpow`, `cpowf` and
`cpowl` need the multiply helpers. An executable that uses any of them
fails to link with an undefined symbol, so a configure probe for `cpow`
reports it as missing.

**Files:** `libc/glue/compiler_rt.c`

## Testing

### Restore the Doom network-invitation smoke test

The persistence follow-up's Chromium smoke test
`kandelo-network-session.spec.ts` ("Doom's package offer acquires a WAD from
bare shell and sends it to the player over WebRTC") currently fails before
joining. The host link decodes to a complete `fbdoom` offer, but after the
recipient opens the link, closes the invitation to inspect its terminal, and
reopens the network dialog, the dialog says "Shared network · no activity
selected" instead of showing the Deathmatch/E1M2 metadata. A fresh run with an
explicit decoded-offer publication barrier reproduces it. File transfer and
multiplayer startup are therefore not validated by that case.

Trace invitation ownership across computer creation, terminal inspection and
dialog reopening; establish whether the test's navigation sequence still
matches the intended UI contract before changing production behavior. Keep
the real guest-process, settings and peer-transfer assertions rather than
removing them or treating a plain network invitation as an activity invite.
The separate persistent Doom save/load, WAD recovery and WAD exchange tests
pass in Chromium, Firefox and WebKit; they do not cover this invitation flow.

Evidence: `.context/persistent-homes-network-final-output` and agent job
`persistent-homes-final-validation-1029-154717-c4f4`. This observation is not
attributed to a browser engine or the storage backend.

### Avoid repeated unrelated program-index regeneration on source-checkout boot

The ABI-55 persistence comparison finds a real developer-workflow cost in
Node's automatic default-rootfs selection. Preferring the current registry
rootfs over a possibly stale packaged alias enters `withFreshProgramIndexes`,
which regenerates/checks the complete source program projection on every
lookup. Three phase observations spend 2.05–2.52 seconds resolving that image;
explicit-image initialization takes 252–265 ms instead of 2.22–2.32 seconds.
Guest hello execution remains about 90–97 ms. This is not OPFS read latency,
but it must not be called a neutral default-boot change.

Teach resolution to prove the selected current generation without repeatedly
rebuilding unrelated registry context. Preserve ordered-registry precedence,
complete package closures, source/ABI identity, member hashes and refusals of
present-but-invalid artifacts. Reverting to the older alias, caching a path
forever, suppressing provenance checks or bypassing the normal resolver in
benchmarks is not an acceptable fix. Existing synchronous freshness boundaries
can batch callers, but an asynchronous operation must not borrow a global
boundary after its scope has ended. Add mutation, replacement and stale-index
controls before accepting any memoization. The current persistent-image paths
use explicit installed images and do not require this development-only source
projection step. See the ABI-55 persistence acceptance record for retained
full-suite comparisons and phase attribution.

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

### Avoid redundant native debug builds in prepared-product setup

The host global setup still invokes `cargo run -p xtask` even when a matching
release tool is already supplied through `WASM_POSIX_XTASK_BIN`. During a
persistence acceptance run, default debug information and incremental outputs
exhausted the remaining disk before tests started. Prefer a verified prepared
tool and retain a canonical build fallback with an explicit resource profile.
Environment exports in a child builder do not propagate back to the parent
validation script; the resource profile must cover the actual setup process.
This is build/test hardening, not an OPFS filesystem completion prerequisite.

### Reclaim deferred run-owned WebKit storage safely

Current teardown deliberately skips cleanup while any Playwright WebKit is
alive. Concurrent runs can therefore leave an owned home after its original
runner exits, and the PID ownership guard correctly prevents a new process
from claiming it. Add a recorded deferred-cleanup handoff with process-death,
file-identity and closed-descriptor checks, without weakening live-run or
global-store protections. Do not rewrite ownership records or sweep the user's
existing WebKit store to compensate for a skipped teardown.

### Type-check browser and host test fixtures before running them

The browser app TypeScript project includes `lib` and `pages`, not Playwright
tests; the host project similarly includes `src`, not Vitest fixtures.
Transpilation alone can therefore admit a test that calls a nonexistent
runtime method. A persistence recovery fixture exposed this with a misspelled
shutdown-ownership query, wasting a browser cohort and masking earlier errors
inside cleanup. Add dedicated no-emit test projects with the appropriate
Node/browser/test-runner types and run their checks before expensive suites.
Keep production emit roots separate and retain real browser validation;
type checking cannot prove storage closure or recovery behavior.

### Browser-host vitest parity via `@vitest/browser`
Today's host test coverage is asymmetric: `host/test/*.test.ts` runs 56 vitest files against the Node host (kernel worker, NodeKernelHost, NodePlatformIO, syscall behavior, dlopen, mmap, fork via worker_threads), but the browser host is exercised only by:

- `host/test/browser-worker-adapter.test.ts` — single vitest file using mocked Web Workers in Node; does not run real browser code.
- `host/test/php-browser.spec.ts` — Playwright, one fixture.
- `apps/browser-demos/test/*.spec.ts` - Playwright over the Kandelo UI and retained browser labs.

Real-browser regressions land here repeatedly because the Node vitest suite is the de-facto fast feedback loop, and Playwright tests are slow and often `@slow`-tagged in CI. The dual-host-parity requirement (`CLAUDE.md` -> *Two hosts: Browser AND Node.js*) is enforced by review prompts, not by tests - which has already failed twice (PRs #388 and #410 shipped Node-only fixes that broke browser behavior with no test signal).

The structural fix is to stand up `@vitest/browser` (Vitest's official browser provider, Playwright or WebdriverIO transport) so the existing `host/test/*.test.ts` suite can re-run inside a real Chromium. Each test that doesn't depend on Node-only APIs (worker_threads, fs from Node, etc.) becomes free dual-host coverage. The tests that *do* hit Node-only APIs would either be tagged `@node-only` or refactored against the host abstractions (`PlatformIO`, `WorkerAdapter`) so they pass through `BrowserWorkerAdapter` + `VirtualPlatformIO` in browser mode.

Approximate scope:

- `host/vitest.config.ts`: add a `browser` workspace project (Vitest 3.x supports per-project provider config).
- Per-test audit: most fork/exec/pipe/socket tests should run unchanged once `node:fs`/`node:worker_threads` imports are routed through host adapters. File-resolution helpers (e.g., `tryResolveBinary`, `centralized-test-helper.ts`) need a browser-side equivalent that fetches `.wasm` via `import.meta.glob` or a vite-served URL.
- CI: a new job under `prepare-merge.yml` / `staging-build.yml`'s `test-gate` runs the browser vitest project. Should run in headless Chromium against pre-built kernel + fixtures, not require a full demo page.
- Migration is incremental: light up the browser project, run it with `--bail=0`, audit failures, tag genuinely Node-only tests, refactor the rest.

End state: a regression that shows up only on the browser host (signal delivery race, worker exit message wiring, dlopen GOT handling) fails a vitest test in the same PR, not a Playwright demo or a user-reported `./run.sh browser` failure.

**Files:** `host/vitest.config.ts`, `host/test/centralized-test-helper.ts`, `host/test/*.test.ts` (per-test audit), `host/src/worker-adapter-browser.ts`, `.github/workflows/prepare-merge.yml`, `.github/workflows/staging-build.yml`.

**Related:** `CLAUDE.md` § *Two hosts: Browser AND Node.js — DUAL-HOST PARITY IS LOAD-BEARING*; PR #388 (brk-base) and PR #410 (a_crash trap) as the failure-mode precedents this would close.

### Fork-instrument callback discovery broadening
PR #307's C3/C4 fixtures pass through the existing direct + table/`call_indirect`
closure, so the originally proposed "instrument every address-taken function"
rule was not added. If a future port registers a fork-calling callback that is
not discovered by that closure, implement a targeted callback-root rule rather
than broad full address-taken expansion. Two approaches:

- **Inter-procedural analysis:** identify `sigaction()` / `signal()` / `pthread_cleanup_push()` callers and propagate the function-pointer argument to determine which functions are actually registered as callbacks. Requires constant-propagation through the wasm bytecode. Complex but tool-internal.
- **Libc-hook approach:** intercept `sigaction()` / `signal()` / `pthread_cleanup_push()` at the libc layer (a wpk-specific override in musl-overlay) and surface the registered callbacks to the kernel at runtime. The fork-instrument tool then doesn't need to discover them statically — it instruments only the call graph from `kernel_fork`, and the kernel rejects fork attempts from un-instrumented callbacks at delivery time. Simpler to implement but breaks the "fork from anywhere works statically" property.

Any targeted rule must cover the callback-registration entry points proven by
the current regression matrix:

- `sigaction()` / `signal()` — signal handlers (C3).
- `pthread_cleanup_push()` — pthread cancellation cleanup handlers (C4).
- Any future address-taken host callback (`atexit`, `pthread_atfork`, `pthread_key_create` destructors, `qsort` comparators if they ever fork — pathological but possible).

Trigger criterion: a shipping port reaches `fork()` from a registered callback
that is absent from `wasm-fork-instrument --discover-only` output and fails at
runtime because the callback's call chain was not instrumented.

**Files:** `crates/fork-instrument/src/call_graph.rs` plus a possible
`instrument::analyze_callback_registrations` pass.

### Commit baseline test results keyed on what each suite reads

Batch PRs classify every failure against main by rebuilding main in a second checkout and rerunning the full suites there, which takes hours and was thrown away each time. Main's known Vitest and Playwright failures lived only in run logs. Commit a small per-suite record of every result other than a plain pass (failure, expected failure, timeout, error, skip, intermittent, each with a one-line reason), plus totals and provenance. Key it not on the commit but on a digest of what the suite actually consumes: the built artifacts it used, the source paths it was measured to read, and the browser and Node versions. A README change then leaves every baseline current, and a reviewer sees a PR's change in results as a diff. A baseline records reality: it never turns a failing run green, and a stale one is never used for classification.

**Files:** new `tests/baselines/`, an xtask command to record, check and classify, `docs/agent-guidance/validation.md`
