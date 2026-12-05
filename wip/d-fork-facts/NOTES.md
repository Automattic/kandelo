# D compiler facts for fork instrumentation: work in progress

This directory preserves unfinished work. It is not product code. Remove
`wip/` before opening a pull request from this branch.

Contents:

- The two `WIP:` commits on this branch, rebased onto `develop`
  (2026-12-05):
  - **Fork instrumenter.** The facts analysis gets an opaque function type
    `?` (`crates/fork-instrument/src/facts/calls.rs`): a function whose
    type conversions reach `?` is matched by Wasm signature, and a call
    site whose type a `?` value reaches falls back to signature matching.
    Tests are in `tests/facts.rs` and fail without the rule.
  - **Local continuations.** Guest-local continuation lowering now keeps
    compiler facts that matched the linked code and rebinds them to the
    lowered code hash (`streaming/emit.rs` `preserve_facts`,
    `streaming/local_continuation.rs`). Before, programs linking
    `libkandelo-continuation` never used facts, not even musl's C facts.
    Every D program linked it at the time; check whether that is still
    true now that D fibers are off by default.
  - **`sdk/src/plugin/KandeloCallTypes.cpp`** builds against the D
    compiler's LLVM as well as clang's.
- `ldc-1.43.0-facts.wip.patch`: an LDC 1.43.0 patch (paths relative to the
  LDC source root). Its base is LDC 1.43.0 with the repository's
  `sdk/d/ldc-1.43.0-*.patch` applied as of 2026-11-24, when the D compiler
  still used LLVM 21. It may need refreshing for the current patches and
  LLVM 22.
- `scripts/`: the scratch build scripts used for measurement, with
  machine-specific paths replaced by variables.

## What the LDC patch does

- **Linking the facts pass.** It links the LLVM half of the SDK's
  `KandeloCallTypes` pass statically into LDC
  (`gen/kandelo_calltypes.cpp`). It includes
  `gen/kandelo/KandeloCallTypes.inc`, which is a copy of
  `sdk/src/plugin/KandeloCallTypes.cpp`. That copy step was done by hand
  in scratch builds and was never added to `sdk/d/build.sh`.
- **Type ids.** D functions get `!type` ids: `_D.kandelo.f` for plain
  functions and `_D.kandelo.d` for functions taking a context pointer.
  Delegate and function-pointer calls get `llvm.type.test`.
- **Virtual calls.** D class and interface vtables get a `!type` per base,
  and virtual calls test the vtable.
- **Conversions.** Casts, paints, unions and direct address-takes record
  Q/W/Z conversions. Functions without ids, and addresses stored in
  non-vtable data, are `?`.
- **Opt-out flag.** `-kandelo-no-calltypes` turns it off. Without that
  flag, an LDC built without zlib aborts with "requires zlib support for
  large compiler-facts chunks" on large modules.
- **Unchanged code generation.** Generated code was identical with and
  without facts for a visitor probe and 197 of 198 druntime objects.
  `parseoptions.o` differed only in stack offsets; that was never
  explained.

## Why D programs were (and may still be) over-instrumented

This was measured on a small D probe: a visitor with `build`,
`Leaf.accept` and `Sum.visit`. Without facts, 1,287 functions were
instrumented, including all the user code.

- **Chain to fork.** A user function makes an indirect call that matches
  a GC method by signature. That leads to `Gcx.fullcollect`, then
  `Gcx.markFork`, then `_Fork`, then `kernel_fork`.
- **Why `markFork` is not a sink.** Its child runs `child_mark(); _Exit(0)`,
  but `child_mark`'s indirect calls (resolved by signature only) may throw
  D exceptions. After fork, libc syscalls also deliver signals, and the
  handler candidates are every escaping `(i32)->()` function. D's
  `void method()` lowers to that type, and those may throw or fork.
- **Root causes:** S1, D has no compiler facts, so indirect calls resolve
  by signature only. S2, signal delivery at each syscall picks handler
  candidates by signature.

Since then, #1787 turned off the fork-based GC (`COLLECT_FORK`) and D
fibers on Kandelo by default. The guest D compiler now has no fork paths
at all. Facts therefore matter for D programs that really fork, or that
use fibers (the opt-in `KandeloFibers` version), not for ldc2 itself.
Re-measure before assuming the 1,287 figure still holds.

## Result so far, and the remaining precision barriers

With the patch and the instrumenter commits, facts applied on the probe
(source facts, 1,817 of 4,094 bound), but the instrumented set did not
shrink yet. There are two barriers:

1. **Untyped-pointer pooling is type-level** (`Z t *` / `Z * t`). Precision
   needs a per-slot model for D like clang's (the `KandeloFnCasts`
   SlotVisitor: SE/SO/SF/SD/FT/NR). This was estimated as the multi-week
   part.
2. **Local continuation lowering is itself signature-based.** It
   instruments everything that reaches `suspend` by Wasm signature and
   rewrites indirect calls into generated thunks with no facts. The fork
   analysis then matches those thunks by signature (for example
   `Leaf.accept`, then a generated thunk, ..., `_Fork`). It needs
   facts-aware reachability and typed thunks. This matters only where
   fibers are linked.

## Validation still owed

The instrumenter commits are ABI surface (fork instrumentation). Nothing
here has had full validation:
- fork-instrument crate tests on the rebased commits (the run on
  2026-12-05 stopped when the disk filled);
- the ABI check;
- the libc, POSIX and Sortix suites with re-instrumented programs;
- D fixtures (`sdk/d/test`);
- the DUB demo on Node and in browsers.

## Building the D SDK

See `sdk/d/README.md`. The supported D SDK build runs on ARM64 Linux,
because of the CTFE binary128 precision check. macOS builds are for
development and measurement only. A combined Phobos runner needed more
than 8 GiB in Binaryen.
