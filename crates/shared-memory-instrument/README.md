# Trusted memory-group translator

This crate extracts the checked, outlined baseline from the desktop experiment
into the Cargo workspace and normal SDK post-link path. Compatible artifacts
run through the explicit Node/browser memory-group backend; ordinary launch
still refuses the required extension. See
[the SDK contract](../../docs/sdk-guide.md#experimental-memory-group-translation).

Build and test through `scripts/dev-shell.sh`; the integration tests compile C
with the declared LLVM/WABT tools and execute it in a dedicated Node Worker.
The `tests/fixtures/runner.mjs` module is also usable inside disposable browser
Workers; it returns copied result metadata only. No persistent browser realm
receives guest memory.

The generated C header emits a constant-returning Wasm marker for each layout
declaration. The normal translator validates marker names, signatures and exact
bodies against Rust before rewriting. Stale compiled helper layouts fail before
output publication. This is a layout guard, not an implementation-correctness or
security proof; the real C/Worker mechanism cases remain necessary.

The earlier optimization survey remains a research input. The one fast path
below is part of every translation, not an option. The physical bitmap permits reuse after exact
retirement. Version 3 adds per-replica controls and reversible source-function/
loop barriers. Queued waits retain their original timeout/FIFO position and
physical pin until the returning helper recycles their node. Targeted stop
preserves same-word peers.

Outlined access wrappers share code across constant offsets, receiving the
original u32 offset as a private argument. Operation, alignment and lane still
select distinct wrappers. Each wrapper first tries an inline single-page path:
the access's bytes stay in one 64 KiB virtual page. That path makes the
checked helper's checks for such an access, in effect: a bound root; base plus
offset without unsigned wrap (the helper's 64-bit width and overflow checks);
the page index below the page count (within one page this equals the helper's
end-of-range check); the page entry's rights and a nonzero frame; and, for
atomics, natural alignment. The page count it compares with is the instance's
private copy (a module global that is not exported), not the root's word: the
outlined path and the safe-point poll's checkpoint call re-read the root's
count with an acquire load into it, and every instance starts it at 0, so the
first access of a thread, fork child, exec image or side module takes the
outlined path. Within one root the count grows; a copy read with an acquire
load is then at most the current count, and every entry below it was
published before the load, which is what an acquire load at each access
gave. Only a mapping rollback lowers the count, under an acknowledged image
pause, after restoring the rolled-back entries; the runtime keeps every entry
at or beyond the extent clear (growth refuses a set one with `EIO`), so a
copy above a lowered count admits nothing: such an entry has no frame and the
access goes to the helper, which reads the root's count. It then computes the same physical address and performs the
operation directly, so a store needs no `vm_write_commit`. Any other access (a
page-crossing span, scratch staging, any failed check) calls a separate
outlined path that is the previous wrapper body: the checked helper, which
traps where it must, with split-store permission preflight unchanged. That
path calls `vm_write_commit` only when the helper chose scratch, the one case
in which the commit does anything. The helpers check an access's effective
range once before finding its span. Source function entries and loop headers
call one safe-point poll that reads what `vm_checkpoint` reads, in the same
order, and calls it unless the replica runs with no request pending. The
queue, stop and checkpoint semantics are unchanged; the public extension and
layout stay at version 3. `tests/translation.rs`
(`inline_single_page_path_keeps_every_helper_check`) pins each boundary of the
inline path; removing its extent, rights or single-page check fails it.

The inline path removes calls, not checks: an access still costs two global
reads (root and page count), the entry load and their compares. Engines inline
the small wrappers where their budgets allow. The per-access acquire load of
the root's page count, which this copy replaced, was about half of translated
time on SpiderMonkey, where translated loads and stores ran 2-2.5 times slower
than on V8 with it. `translator_microbenchmark` (ignored by default) times C
kernels ordinary and translated.

## Function-local page cache

Inside loops that make no calls, plain loads and stores skip the wrapper
when they stay in a page the function translated earlier
(`src/page_cache.rs`). A *region* is a maximal nest of source loops with no
call of any kind (`call`, `call_indirect`, `call_ref`, `return_call*`), no
atomic memory operation (including wait and notify), no `atomic.fence` and
no `memory.grow`. Each function has at most eight slots, each a tag (the
virtual page base, zero-extended to i64) and a delta (frame minus page
base). Slots are keyed by the local an address expression starts from and
by direction. That key only decides sharing; every hit is checked on its
own. A cached access with base `a`, constant offset `o` and width `n` hits
when `a - tag <= PAGE - n - o` as unsigned 64-bit values. That holds exactly
when `[a + o, a + o + n)` lies in the slot's page, with no 32-bit wrap since
`tag + PAGE <= 2^32`. The access then runs at `a + delta`. A miss calls a
fill function (one per direction and width; it returns one i64, so engines
inline it). The fill makes exactly the wrapper's inline-path checks: a
bound root, no unsigned wrap, one page, the page below the instance's
extent copy, and the entry's rights and a nonzero frame. When the fill
refuses, the access goes through the ordinary wrapper, which traps where it
must. So a slot only holds a translation the wrapper itself would have used.
A read slot was filled with read rights and a write slot with write rights.

The rewrite empties every slot immediately before each region's outermost
`loop`. Structured control flow reaches the rest of a region only through
that loop or from inside it. A `catch` that names a label inside a region
belongs to a `try_table` inside it, where only `throw` instructions can
raise. The safe-point poll returns 1 when it entered `vm_checkpoint`, and
loop headers inside a region then empty the slots. Function-entry and
loop-header polls are unchanged otherwise: every one reads the run and
request words.

Why a slot stays valid until it is emptied:

1. The kernel changes or clears a nonzero page entry below the page count
   only in `publish_mapping` and `rollback_mapping`
   (`crates/runtime-core/src/memory_group/storage/mapping.rs`). Both first
   require every replica of the image to have acknowledged the current pause
   epoch (`Storage::image_pause_acknowledged`). Growth writes only at or
   beyond the old count and publishes the count last. Fork and exec build new
   roots; they never rewrite a live one.
2. A replica's acknowledgement is written only by `vm_checkpoint`, by the
   wait helpers or the kernel's wait queue for a parked waiter, or by the
   fork replay gate. The first is reached in a region only from a loop-header
   poll, which then reports it. The others need an atomic wait or a call,
   which a region excludes. Host imports, whose guard checkpoints around
   every call, are calls too. `memory.copy`, `memory.fill` and passive data
   initialization in a region use helpers that check liveness
   (`vm_copy_poll`) but never acknowledge a pause.
3. So between a fill and a later hit in the same region visit, the entry it
   read cannot change.

Resumed code (a fork child's frames, or a guest continuation) continues
just after a saved call, with the source's locals restored and the
translator's locals at zero. A call is never inside a region, so resumed
code reaches a cached access only through a region's head, which empties
the slots first. The resume map records each source instruction's output
offset before the code emitted for it, so resuming at a head includes that
emptying. Threads, fork children, exec images and side modules each have
their own instances and locals. Anything that weakens point 1 or 2 must
revisit this cache: for example, a mapping change without an acknowledged
pause, a new path that acknowledges a pause and then runs translated code
without a poll, or a resume point inside a region.

`tests/translation.rs` (`page_cache_keeps_every_translation_rule`) checks
each rule. Its cases cover:

- accesses at and across page ends, with offsets and widths 1, 4 and 8;
- each check the fill makes;
- re-entering a region after an import remaps a page, both when the import
  returns and when it throws;
- a loop that calls;
- a second replica paused, remapped and resumed inside a cached loop.

Each case fails when the translator is changed to break its rule. The test's
doc comment lists those changes. The fill's root check cannot be reached
from a region, since the entry poll traps on an unbound root first. It
mirrors the wrapper's check.

The integrated host backend binds those mechanisms to syscall import return,
fork/exec, pthread and backing retirement. These are separate runtime contracts;
the translator's mechanism tests alone do not establish their correctness.
JavaScriptCore provisions the admitted physical extent before participants
launch, rather than relying on growth after a peer retires. The normal
SDK/package/image path provides Cage and Sway (including SFWBar), Foot,
Freeciv and static ScummVM through the normal shell image and application.
Chromium and Firefox are the supported preview targets; WebKit remains
experimental for sustained lifecycle workloads. Shared-object growth/truncation,
persistent writable sharing and mixed graphical clients remain deferred. See
[the current contract and validation limits](../../docs/shared-memory-groups.md)
and [the scanner measurements](../../docs/measurements/2026-11-25-shared-memory-scanner.md).

Changing the layout,
thread attachment, stop or wait contract needs a new version and matching host
admission rather than accepting incompatible artifacts under the same name.
