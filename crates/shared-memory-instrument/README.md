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
the page index below the current page count, read with an acquire load as the
helper reads it (within one page this equals the helper's end-of-range check);
the page entry's rights and a nonzero frame; and, for atomics, natural
alignment. It then computes the same physical address and performs the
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

The inline path removes calls, not checks: an access still costs a global
read, two loads (page count and entry) and their compares. Engines inline the
small wrappers where their budgets allow. `translator_microbenchmark`
(ignored by default) times C kernels ordinary and translated; see
[the fast-path measurements](../../docs/measurements/2026-12-05-grouped-translator-fast-path.md).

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
