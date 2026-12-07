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
end-of-range check); the page entry's rights and a nonzero frame; for a store,
an atomic read-modify-write, a wait or a notify, a clear copy-on-write bit
(PTE bit 2), so such an access to a page `fork()` left shared takes the
outlined path and its kernel break; and, for atomics, natural alignment. The page count it compares with is the instance's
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
inline path; removing its extent, rights, copy-on-write or single-page check
fails it.

The inline path removes calls, not checks: an access still costs two global
reads (root and page count), the entry load and their compares. Engines inline
the small wrappers where their budgets allow. The per-access acquire load of
the root's page count, which this copy replaced, was about half of translated
time on SpiderMonkey, where translated loads and stores ran 2-2.5 times slower
than on V8 with it. `translator_microbenchmark` (ignored by default) times C
kernels ordinary and translated.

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
