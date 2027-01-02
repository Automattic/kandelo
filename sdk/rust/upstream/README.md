# Upstreaming the Kandelo target (tier-3 prep)

The changes the `wasm32-unknown-kandelo` target makes to upstream Rust live
in the files the SDK builds from. There is no separate copy here, because
one would go stale unnoticed.

- **libc** (`rust-lang/libc`): `../libc-kandelo.patch`, applied to the
  `sdk/rust/libc-upstream` submodule. It holds the `kandelo` dispatch arms
  and the wasm32 arch leaf reconciled to Kandelo's `wasm32-kandelo` ABI; the
  bulk is the syscall-number table.
- **std, unwind and test** (`rust-lang/rust`, `library/`): the files in
  `../std-overlay/`, each a whole copy of an upstream file or a new one, and
  `../std-kandelo.patch`.
- **backtrace** (`rust-lang/backtrace-rs`, which `rust-lang/rust` includes as
  the `library/backtrace` submodule): `../std-overlay/backtrace/` and the
  `backtrace/` part of `../std-kandelo.patch`.
- **rustc**: the target itself, described in
  [rustc-target-registration.md](rustc-target-registration.md).

To get one diff for a submission, copy the pinned toolchain's
`$(rustc --print sysroot)/lib/rustlib/src/rust/library/`, apply both sources
to the copy, and compare the two trees with new files included (`diff -ruN`).
Regenerate the libc patch with `git -C sdk/rust/libc-upstream diff` after
editing the submodule tree.
