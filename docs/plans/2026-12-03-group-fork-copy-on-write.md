# Group fork copy-on-write implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A grouped `fork()` shares each unobserved private frame between parent and child until one of them writes it. A shared-object frame is never marked copy-on-write.

**Architecture:** Copy-on-write is page state inside the existing kernel group page tables, not a second address space. `prepare_private_fork` keeps the parent's physical frame, sets PTE bit 2 in both images, and moves the frame into kernel copy-on-write custody with a share count. The first write calls `Storage::break_copy_on_write`. It either gives the writer a private frame or returns `ENOMEM` and changes nothing. Guest writes reach it through a new program extension served like private `memory.grow`. Loads do not break the alias. Atomic wait and notify do.

**Tech stack:** Rust (`runtime-core` memory groups, `shared-memory-instrument` helpers, `program-abi` extensions, `wasm-artifact` admission), TypeScript host imports, the grouped extension-request channel.

**Written against:** `origin/develop` at `3f08916dca`. Line numbers below are from that commit. Re-find each anchor by name before editing.

## Starting the work

This plan is the first commit on the local branch `group-fork-copy-on-write`, based on `origin/develop`. The branch is in the shared repository, so it survives deleting the worktree the plan was written in. Nothing else on that worktree is needed.

1. In the main checkout, `git fetch origin develop main`.
2. Create a worktree on the existing branch: `git worktree add <path> group-fork-copy-on-write`. If `origin/develop` has moved, rebase the branch onto it first. If it has moved past the anchors below, re-verify the anchors before Task 1.
3. Follow `CLAUDE.md` task-start steps: refresh hooks, run `./run.sh setup`, and use `./run.sh partial <image> <pkg>...` for anything needing built programs. Announce the image and packages before building.
4. Keep or drop this plan commit when opening the PR. `docs/plans/` is where current plans live, so keeping it is fine.

## Background

This section records the decisions from the planning conversation, so the plan can be used without it.

**Question asked:** do Kandelo's shared memory groups already have page tables, and are they per process? Yes. Each group image (one per process; threads share it) has a kernel-owned page table in group memory. Each PTE is `frame << 16 | rights`, with read in bit 0 and write in bit 1. Bits 2–15 are reserved and rejected today. Guest code translates every access through that table in `crates/shared-memory-instrument/helpers/helpers.c`. The kernel owns allocation, mapping changes, fork and exit in `crates/runtime-core/src/memory_group/storage/`. Today `prepare_private_fork` copies every private frame into the child at fork time. Shared-object frames keep one physical identity.

**PR 1761** (`wasm-memory-instrumentation`, head `0a2d6e492fc939b606d55f91f257f791a48400b6`, author Yannick Decat, GitHub `mho22`) adds copy-on-write fork, but it does so by building a second, host-owned page-table stack. That stack is `crates/memory-instrument`, `ForkShareAddressSpace`, `forkMemory: "share"`, and a `memory_instrumentation` package key. Kernel memory groups already own page tables, so that would be a second page-table owner. That conflicts with the Rust-first host-runtime contract. This plan keeps his design ideas and puts them in the kernel's existing tables:

- alias until the first store
- a failed copy must roll back
- an exited child must drop its pages

None of his nine commits can be cherry-picked. Every one builds the host stack.

**Why fork only:** fork is the only Kandelo operation that makes two images name one private frame. `vfork` borrows the parent until `exec` and must not use this. `MAP_PRIVATE` file mappings are filled into the caller's own frames at `mmap` time. Kandelo has no shared page cache for copy-on-write to protect. `MAP_SHARED` mappings are the opposite: a write must stay visible to everyone. Anonymous deduplication and non-fork snapshots are not goals.

**Motivating workload:** grouped `php-fpm` with an in-memory opcache. Workers fork from a master and touch little of their private memory, so copying every page at fork is the cost to remove. Task 7 measures it.

## Decisions

- Branch `group-fork-copy-on-write` from `origin/develop`. Do not branch from PR 1761. Do not import `crates/memory-instrument`, `ForkShareAddressSpace`, `forkMemory: "share"`, or the `memory_instrumentation` package key.
- **PTE bit 2 (`0x4`) means copy-on-write.** Bits 0–1 stay the access rights. The frame stays in `pte >> 16`. Every validator that rejects `pte & 0xfffc != 0` rejects `pte & 0xfff8 != 0` instead. Every validator that requires `entry & 0xffff == 3` keeps requiring that, so those paths still refuse a copy-on-write page unless a task below changes it on purpose. Bit 3 and above stay illegal.
- **Custody.** Today a private frame is owned by exactly one image's `payload`, and exit refuses a private frame that a peer image also names (`release_stopped_image`, `retirement.rs`). At fork, an aliased frame leaves the parent's `payload` and enters kernel custody: `Storage.cow_shares`, an `IoBuffer<u32>` indexed by physical page, of length `maximum_pages`. The value is the number of images whose table names the frame with bit 2 set. `0` means not copy-on-write. Custody, not any one image, owns the frame. So the parent can exit first, and the parent can be the writer, without stranding or double-freeing the frame.
- **Counting is per image, not per PTE.** One image may name a private frame from several virtual pages (private aliases; see `fork_copies_private_aliases_once_and_preserves_holes_and_prot_none`). Each image contributes 1 to the count, however many of its PTEs name the frame. A break rewrites every PTE in the writer's image that names that frame, so aliases inside one process never diverge.
- **Break rule.** If the count is greater than 1: charge a new frame from the same pool fork uses, copy the page, rewrite the writer's PTEs to the new frame with bit 2 clear, add the new frame to the writer's `payload`, and decrement the count. If the count is 1: clear bit 2 on the writer's PTEs, move the frame from custody into the writer's `payload`, and set the count to 0. In both cases, if the count is now 1, the sole remaining sharer still has bit 2 set. It takes ownership on its own next write without allocating. The kernel does not rewrite another running image's table to clear bit 2.
- **Failure changes nothing.** A failed break returns `ENOMEM` (or the existing errno), changes no PTE and no count, and copies no bytes. Every frame charged before the failure is returned. It leaves no busy bit and parks no sibling thread.
- **Observed pages are copied at fork, as today.** Some parent pages are watched through their physical address. Aliasing them would let a later break leave the observer on the old frame:
  - each parent task's completion channel
  - the forking task's channel, which becomes the child's mailbox
  - every page holding a native wait pin or a guest wait-queue node
  
  Those pages are copied eagerly into the child, and the parent keeps its frame with bit 2 clear. Then completion delivery (`completion.rs`), `initialize_fork_channel` and pinned waits never see a copy-on-write page, and the kernel completion path never has to allocate. Those paths keep rejecting bit 2. A violation is a kernel bug and returns `EIO`.
- **Shared objects stay shared.** A frame owned by a `SharedObject` never gains bit 2 and never enters `cow_shares`. A write to it stays visible to every image that maps it. Bit 2 set on a shared-object frame is corruption: `break_copy_on_write` returns `EIO`.
- **Guest writes break through a new program extension.** It is `kandelo.memory-group-cow.v1` / `__kandelo_memory_group_break_cow_v1`, `(i32 virtual address) -> i32`. A non-negative result is the physical address to use. `-1` means allocation was refused, and the helper traps through `fail()`. It follows the growth precedent exactly:
  - module and import defined in `crates/program-abi/src/program_extensions.rs`
  - recorded in `abi/program-extensions.json`
  - served as kernel-host extension request `MEMORY_GROUP_BREAK_COW_V1 = 603`, next to `MEMORY_GROUP_GROW_V1 = 601` in `crates/shared/src/lib.rs`
  - announced by translator metadata `"kernelCopyOnWrite": 1`
- **ABI handling.** Adding request 603 changes the `extension_requests` section of `abi/snapshot.json`, which is a kernel-host surface. Bump `shared::abi::HOST_ADAPTER_VERSION` (46 on the anchor commit). Regenerate and commit the snapshot. Add a dated entry to `docs/abi-versioning.md` like the "Kernel-owned SDK private growth" entry. Document the import in `docs/program-extensions.md`. Program `ABI_VERSION` 56, the base syscall table and `abi/supported-program-baseline.json` must not change. If `cargo xtask check-program-baseline` fails, stop and report.
- **Old grouped artifacts are refused, not shimmed.** A grouped artifact without `kernelCopyOnWrite: 1` and the import cannot break an alias. Admission (`crates/wasm-artifact/src/grouped_memory.rs`, `host/src/grouped-worker-runtime.ts`) refuses it, the way artifacts without `kernelGrowth` were refused. They are rebuilt through the normal translator. There is no eager-copy fallback mode.
- **Atomic wait and notify break the alias** when bit 2 is set, whatever the page's rights. A waiter must sleep on the frame its own image will write. Breaking a read-only private page is allowed: the copy keeps the page's rights.
- **Exit, exec, unmap and replacement drop shares.** Each image that stops naming a copy-on-write frame decrements its count once. Paths: containment, cancelling an unpublished image, `release_stopped_image`, exec replacement, `munmap`, `MAP_FIXED` replacement, `mremap` away from the frame, and thread-stack release. A count that reaches 0 returns the frame to the pool. Protection changes keep bit 2: `mprotect` changes bits 0–1 only. Today `mapping.rs` rebuilds the PTE as `frame | prot & 3`, which would silently drop the bit.
- `vfork`, non-grouped fork, and `experimentalMemoryGroup` being opt-in are unchanged. The PHP package default `opcache.file_cache_only=1` stays until Task 7 says otherwise.
- **Co-authorship.** Tasks 2, 3 and 5 carry Yannick Decat's design (alias until the first store, roll back a failed copy, drop pages on exit). Those three commits, and only those, end with this trailer:

  ```text
  Co-authored-by: Yannick Decat <yannick@capsules.codes>
  ```

  GitHub attributes that email to `mho22`, so he is listed as a co-author on those commits and on the PR. Keep the trailer through any rebase or squash. If the branch is squashed, the squashed commit keeps it. Do not use `git commit --author` to make him the author of code he did not write. Do not add the trailer to Tasks 1, 4, 6 or 7.

## Global constraints

- Kandelo pages are 65536 bytes. A PTE's frame is `pte & 0xffff0000`.
- `page()` in `helpers.c` already masks the frame with `-PAGE`, which ignores bit 2. Reads must keep doing that.
- No implicit compatibility shims. A stale artifact fails admission loudly.
- Node.js and browser hosts both bind the new import. There is no platform boundary here.
- Never run two vitest runs, or vitest alongside `local-build` / `prepare-browser`, in one worktree at once.
- Rust unit tests: `scripts/dev-shell.sh bash -c 'cargo test -p runtime-core --target "$(rustc -vV | sed -n "s/^host: //p")" --lib <filter>'`. The target is computed inside the dev shell, because `rustc` comes from Nix.

## Review focus

- A break that cannot allocate leaves both images on the old bytes with bit 2 set and the count unchanged (Task 3).
- The parent writes first. The parent gets a private frame, and the child keeps the old one. Then the parent exits while the child still aliases a frame. The child's bytes survive, and the frame is freed exactly once (Tasks 3, 5).
- Two virtual aliases of one private frame inside the child both see the child's write after a break (Task 3).
- A second fork of a still-shared page makes the count 3. One writer's break leaves the other two on the old frame (Task 3).
- `mprotect` on a copy-on-write page keeps bit 2. A later write still breaks (Task 1).
- Completion delivery, the child mailbox, and a pre-fork futex waiter in the parent never touch a copy-on-write page (Task 2).
- A futex wait in the child on a copy-on-write page breaks first. A sibling thread's later store and notify reach the waiter (Task 4).
- An old grouped artifact without `kernelCopyOnWrite` is refused at admission (Task 4).
- Shared-object frames: no bit, no count, writes visible to the sibling, no allocation (Task 2).
- PTE bit 3 still fails every validator (Task 1).

---

### Task 1: Admit PTE bit 2 and preserve it across protection changes

**Files:**
- Modify: `crates/runtime-core/src/memory_group/storage/fork.rs` (`execution_word_address` line 19; the walk in `prepare_private_fork` line 154)
- Modify: `crates/runtime-core/src/memory_group/storage/mapping.rs` (validator line 138; PTE rebuild in `apply`, line 532)
- Modify: `crates/runtime-core/src/memory_group/storage/progress.rs` (line 89), `retirement.rs` (line 47), `resident.rs` (line 84), `reclaim.rs` (line 357)
- Modify: `crates/shared/src/group_access.rs` (`entry`, line 74): accept bit 2 on reads; a write-rights request on a bit-2 entry returns the existing fault until Task 4 wires the break
- Leave unchanged: the `entry & 0xffff != 3` checks in `completion.rs` (line 60), `thread.rs` (line 173) and `initialize_fork_channel` (`fork.rs` line 83). They must keep rejecting bit 2 (see Decisions).
- Test: `fork.rs`, `mapping.rs`

**Produces:** `pub(super) const COPY_ON_WRITE: u32 = 4;` in `storage.rs`, used by every later task. A PTE is structurally legal when `pte & 0xfff8 == 0`.

- [ ] **Step 1: Write the failing tests.**
  - `execution_word_accepts_the_copy_on_write_bit_and_rejects_the_next_bit` (`fork.rs`, using `lifecycle_tests::running()`): OR `4` into the parent's page-0 PTE, and `execution_word` returns the same word. OR `8` instead, and it returns `Err(Errno::EFAULT)`.
  - `protection_change_preserves_the_copy_on_write_bit` (`mapping.rs`, next to `protection_and_remap_preserve_physical_identity_and_private_contents`): set bit 2 on a private PTE, run an `mprotect`-style change to read-only and back, and bit 2 is still set.
- [ ] **Step 2: Run them and see them fail** (`--lib execution_word_accepts_the_copy_on_write_bit`, `--lib protection_change_preserves_the_copy_on_write_bit`).
- [ ] **Step 3: Implement.** Replace each `0xfffc` reserved-bit test with `0xfff8`. In `apply`, rebuild as `before & (0xffff0000 | COPY_ON_WRITE) | prot & 3`. Define `COPY_ON_WRITE` once.
- [ ] **Step 4: Run the new tests and the module's existing tests.** `--lib memory_group` passes. That includes `fork_copies_private_aliases_once_and_preserves_holes_and_prot_none` and `child_mailbox_initialization_preserves_parent_and_continuation_bytes`, unchanged.
- [ ] **Step 5: Commit** `Kernel: Allow a copy-on-write bit on group page-table entries`. No trailer.

### Task 2: Alias unobserved private frames at fork

**Files:**
- Modify: `crates/runtime-core/src/memory_group/storage.rs` (`Storage` struct and constructor: add `cow_shares`)
- Modify: `crates/runtime-core/src/memory_group/storage/fork.rs` (`prepare_private_fork`; the `copies[]` selection and the child PTE map)
- Modify: the unpublished-child cancel and `contain_image` path (`lifecycle.rs` line 263), so a cancelled fork drops the counts it added
- Test: `fork.rs`

**Consumes:** `COPY_ON_WRITE`.
**Produces:** after a successful private fork:
- each unobserved private frame is named by both images with bit 2 set and the original rights in bits 0–1
- the frame has left the parent's `payload`, and `cow_shares[frame]` equals the number of images naming it
- observed pages are copied as today
- shared-object frames are untouched

- [ ] **Step 1: Write the failing tests.**
  - Rewrite `fork_copies_private_aliases_once_and_preserves_holes_and_prot_none` as `fork_aliases_private_frames_and_preserves_holes_and_prot_none`. The child's page-0 frame equals the parent's. Bit 2 is set in both. Rights match. A hole stays a zero PTE. Two virtual aliases in the parent map to one frame in the child with count 2, not 3. `allocated_pages` grows only by the child's control, scratch and observed-page copies. Cancelling the unpublished child returns `allocated_pages` to `before`, clears bit 2 in the parent, and returns the frame to the parent's `payload`. A cancelled fork must leave the parent exactly as it was. This is the one place where a sole survivor's bit is cleared, and it is safe because the parent is still paused.
  - `fork_copies_observed_pages`: the pages holding parent task channels, the forking task's mailbox, and a native wait pin are distinct frames in the child, with bit 2 clear in both images.
  - `fork_does_not_mark_a_shared_object_copy_on_write`, next to `inherited_shared_storage_keeps_one_physical_identity_and_exact_image_holds`: the shared frame's PTEs have bit 2 clear, and its count is 0.
  - `second_fork_counts_three_sharers`: fork child A, then fork child B from the parent before anyone writes. The count is 3, and the frame is in no `payload`.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement.**
  - Allocate `cow_shares` (`IoBuffer::try_filled(maximum_pages, 0)`) in the `Storage` constructor.
  - In `prepare_private_fork`, classify each private frame as observed or unobserved before allocating. "Observed" comes from the parent's replicas' channel addresses, `self.pins`, and `wait_queue::visit_pins`. Only observed frames get a slot in `copies[]`.
  - For each unobserved frame, the child PTE is `frame * PAGE | entry & 3 | COPY_ON_WRITE`. Set the same bit on every parent PTE naming it. On the first fork of a frame, move it out of the parent's `payload` and set its count to 2. If the frame is already copy-on-write, add 1.
  - Do every table and count update after the last fallible allocation, or undo it on the error path. An `EAGAIN` or `ENOMEM` fork must leave the parent's table, `payload` and counts exactly as before.
- [ ] **Step 4: Run** `--lib memory_group`. Everything passes.
- [ ] **Step 5: Commit** `Kernel: Alias private group frames until the first store`, with the Yannick trailer.

### Task 3: Break the alias in the kernel

**Files:**
- Modify: `crates/runtime-core/src/memory_group/storage/fork.rs`
- Modify: callers of `write_execution_word` / `compare_exchange_execution_word`, which now take `&mut self`: `crates/runtime-core/src/group_operation/clone.rs` (lines 96, 130) and `group_operation/fork_launch.rs` (line 673)
- Test: `fork.rs`

**Produces:** `Storage::break_copy_on_write(&mut self, memory: &mut impl PhysicalMemory, admission: GroupAdmission, address: u32) -> Result<u32, Errno>`. It returns the physical address of `address` after the break.
- If bit 2 is clear, it returns the current translation and allocates nothing.
- If the frame is a shared-object frame with bit 2 set, it returns `EIO`.
- It requires the page to be readable, so `PROT_NONE` gets `EFAULT`.

`write_execution_word` and `compare_exchange_execution_word` call it before storing.

- [ ] **Step 1: Write the failing tests.**
  - `child_write_gets_a_private_frame`: after an aliasing fork, `write_execution_word` on the child's page 0 leaves the parent reading the old bytes. The child's PTE has bit 2 clear and a new frame in its `payload`. The parent still has bit 2, and the count is 1.
  - `sole_sharer_takes_the_frame_without_allocating`: continuing from the previous test, the parent's next write changes no `allocated_pages`, clears bit 2, and returns the frame to the parent's `payload`. The count is 0.
  - `parent_write_first_leaves_the_child_on_the_old_frame`: the parent writes first. The parent gets the new frame, the child keeps the old one, and custody still holds it (count 1).
  - `break_rewrites_every_alias_in_the_writer`: the child has two virtual aliases of one frame. A write through one alias is visible through the other.
  - `break_with_three_sharers_leaves_two_on_the_old_frame`.
  - `break_alloc_failure_changes_nothing`: exhaust the pool the way the existing fork `EAGAIN` test does. `break_copy_on_write` returns `Err(Errno::ENOMEM)`. Both PTEs keep bit 2, the count is unchanged, both images read the old bytes, and `allocated_pages` is unchanged.
- [ ] **Step 2: Run them and see them fail** to compile (method missing).
- [ ] **Step 3: Implement** the break rule from Decisions. Charge before copying. Copy before storing any PTE. Free the new frame on any later failure. Hold the image's `ROOT_GROW_LOCK` while rewriting its PTEs, the way `prepare_private_fork` does.
- [ ] **Step 4: Run** `--lib memory_group` and `--lib group_operation`. Everything passes.
- [ ] **Step 5: Commit** `Kernel: Copy a shared private frame on the first write`, with the Yannick trailer.

### Task 4: Guest writes, atomics and the SDK break through the kernel

**Files:**
- Modify: `crates/program-abi/src/program_extensions.rs` (add `memory_group_cow_v1` next to `memory_group_growth_v1`, line 333)
- Modify: `crates/shared/src/lib.rs` (`extension_requests::MEMORY_GROUP_BREAK_COW_V1 = 603`; `abi::HOST_ADAPTER_VERSION` +1)
- Modify: `tools/xtask/src/dump_abi.rs` (emit the constant next to `MEMORY_GROUP_GROW_V1`, lines 4016 and 6995), `tools/xtask/src/program_extensions.rs` (generated module/import names)
- Modify: `crates/runtime-core/src/group_completion.rs` (a new arm beside the `MEMORY_GROUP_GROW_V1` arm, line 841)
- Modify: `crates/shared-memory-instrument/helpers/group-layout.h`, `helpers/helpers.c` (`page()`, wait/notify translation), `helpers/vm-wait-queue.h` (line 86 translates waits with read rights only), `src/lib.rs` (metadata `kernelCopyOnWrite`, line 1142)
- Modify: `crates/shared/src/group_access.rs` (the Rust SDK path: a write-rights `entry` on a bit-2 page breaks through the import)
- Modify: `crates/wasm-artifact/src/grouped_memory.rs` (required import and metadata), `crates/runtime-core/src/grouped_exec.rs` (test fixture metadata and imports, lines 457–470)
- Modify: `host/src/worker-channel-ipc.ts` (`breakCopyOnWrite`, beside `growPrivate`), `host/src/grouped-worker-runtime.ts` (`imports()` and the metadata check, line 101), `host/src/dylink.ts` (line 2143), `host/src/worker-main.ts` (line 2244)
- Regenerate: `abi/snapshot.json`, `abi/program-extensions.json`, `host/src/generated/abi.ts`, `host/src/generated/program-extensions.ts`
- Docs: `docs/abi-versioning.md`, `docs/program-extensions.md`
- Test: `crates/shared-memory-instrument/tests/translation.rs` and its fixtures (`runner.mjs`, `data-init-runner.mjs` and `offsets-node.mjs` supply import objects), `crates/wasm-artifact/src/grouped_memory.rs` tests, `host/test/grouped-worker-initialization.test.ts`

**Produces:** the extension as described in Decisions. The helper calls the import only when bit 2 is set and the access is a write, an atomic read-modify-write, a wait, or a notify. Plain loads never call it. `vm_write_commit`, `vm_fill` and `vm_copy` already store through `page()` / `vm_span` with write rights, so split and bulk writes break each page.

- [ ] **Step 1: Write the failing tests.**
  - In `translation.rs`: a module with one `i32.store` to a bit-2 page calls the import once, and then stores to the returned frame. A module with only `i32.load` on that page never calls it. `memory.atomic.wait32` on a bit-2 page calls it before waiting. Fixture runners supply the import.
  - In `grouped_memory.rs`: an artifact missing the import, or with `kernelCopyOnWrite` absent or wrong, is refused. The wrong-namespace, wrong-name and wrong-kind cases mirror the growth tests at lines 279–282.
  - In `grouped-worker-initialization.test.ts`: a grouped module importing `__kandelo_memory_group_break_cow_v1` from `kandelo.memory-group-cow.v1` as `(param i32) (result i32)` instantiates, and an extra unknown name in that module is refused.
  - In `group_completion.rs` tests: request 603 on a copy-on-write page returns the new physical address. On pool exhaustion it returns `-1` with `ENOMEM`, the same way growth reports refusal.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement.**
  - Add the constant, the program extension and the completion arm. The arm calls `break_copy_on_write`.
  - Regenerate with `scripts/dev-shell.sh cargo xtask dump-abi`, then run `cargo xtask check-program-baseline`. The program surface and baseline must not change. If they do, stop.
  - Bump `HOST_ADAPTER_VERSION`.
  - Write the `docs/abi-versioning.md` entry: host-adapter version, request 603, the import's contract, and that existing grouped artifacts must be rebuilt.
- [ ] **Step 4: Run** `cargo test -p shared-memory-instrument --test translation`, the `wasm-artifact` tests, the grouped-worker vitest file, and `bash scripts/check-abi-version.sh`. Everything passes.
- [ ] **Step 5: Commit** `Memory groups: Break copy-on-write from guest writes`. No trailer: this is import wiring, not his host rewriter.

### Task 5: Drop a sharer when an image stops naming the frame

**Files:**
- Modify: `crates/runtime-core/src/memory_group/storage/lifecycle.rs` (`contain_image`), `retirement.rs` (`image_pages`, `release_stopped_image`: the peer-overlap check must skip frames in copy-on-write custody), `reclaim.rs` (`reclaim_removed_pages`: a removed bit-2 PTE drops a share instead of returning the frame), `mapping.rs` (`munmap`, `MAP_FIXED` replacement, `mremap`), `thread.rs` (thread-stack release over bit-2 pages), the exec replacement path, `resident.rs` (counts a bit-2 frame once per image naming it, as Linux RSS does)
- Test: `fork.rs`, `retirement.rs`, `reclaim.rs`, `mapping.rs`

**Produces:** one shared helper, `Storage::drop_copy_on_write_shares(&mut self, memory, image: ImageKey, frames: impl Iterator<Item = u32>)`. Each distinct bit-2 frame an image stops naming decrements its count once. A count that reaches 0 returns the frame to the pool. No path rewrites another running image's table.

- [ ] **Step 1: Write the failing tests.**
  - `exited_child_drops_its_share`: fork, nobody writes, the child exits through `release_stopped_image`. The count drops to 1. The parent's next write allocates nothing and takes the frame.
  - `parent_exits_first_and_child_keeps_its_bytes`: fork, the parent exits. Retirement does not return `EIO` for the overlap. The child reads the old bytes. The child's exit then frees the frame exactly once, and `allocated_pages` returns to its pre-fork value minus the parent's pages.
  - `munmap_drops_a_share`, `map_fixed_over_a_copy_on_write_page_drops_a_share`, and `exec_drops_every_share`.
  - `thread_stack_release_over_copy_on_write_pages`: a parent thread's stack pages are aliased at fork, the thread exits, and the release drops shares instead of returning `EIO`.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement** the helper and call it from every path above. Use the image's page table to find its bit-2 frames. Do not keep a second per-image list.
- [ ] **Step 4: Run** `--lib memory_group` and `--lib group_operation`. Everything passes.
- [ ] **Step 5: Commit** `Kernel: Release copy-on-write shares when a grouped image drops its pages`, with the Yannick trailer.

### Task 6: Documentation and end-to-end validation

**Files:**
- Modify: `docs/shared-memory-groups.md`. It currently says fork copies private pages, in the paragraph starting "Rust combines adjacent frames" (around line 75) and the one starting "Fork within a group preserves virtual pointer values" (around line 218). Describe copy-on-write, the observed-page exception, custody, and failure behavior.
- Modify: `docs/architecture.md`, wherever it describes grouped fork.
- Modify: `docs/posix-status.md` only if it states fork memory cost or behavior for groups.

- [ ] **Step 1: Update the docs.** State why: removing per-fork copying. Also state what stays as before: vfork, non-grouped fork, and shared mappings.
- [ ] **Step 2: Validate**, matching evidence to claims (`docs/agent-guidance/validation.md`):
  - `cargo test --workspace --exclude xtask --target <host-target>`
  - `cargo test -p xtask --target <host-target>`, because `tools/xtask` changed
  - the grouped host vitest files under `host/test/` that cover fork, exit and exec
  - a grouped fork-heavy program on Node and in the browser, through `./run.sh partial`
  - `./run.sh test browser-memory`, because memory and lifecycle changed
  - the POSIX fork and `mmap` conformance subsets that run under memory groups
  
  Use `scripts/agent-job` for anything over 10 minutes.
- [ ] **Step 3: Commit** `Docs: Describe grouped fork copy-on-write`. No trailer.

### Task 7: Measure grouped PHP (a second PR on this branch)

Start only after Tasks 1–6 are committed and reviewed. This task does not change the package default.

**Files:**
- An experiment launch for `php-fpm` only. Do not change `packages/registry/php/package.toml`'s default `opcache.file_cache_only=1`.

**Consumes:** Tasks 1–6. Grouped fork already preserves anonymous inherited `MAP_SHARED`. `packages/registry/php/build-php.sh` already selects the mmap-anonymous opcache backend.

- [ ] **Step 1: Build one grouped php-fpm.** Translate it with the new translator. An old translation is now refused. Launch it under `experimentalMemoryGroup`, and leave `curl.so` and `phar.so` out of the pool.
- [ ] **Step 2: Time the same short request mix under three configurations:**
  - (a) today's ungrouped file-cache worker
  - (b) grouped, in-memory opcache, with copy-on-write disabled for the measurement only. Use a local, uncommitted switch that copies every unobserved frame, or the parent commit of Task 2.
  - (c) grouped, with the shared opcache mapping and copy-on-write

  Run (c) is the decision. Run (b) says whether group translation alone costs more than the cache saves. Flip the package default only if (c) is faster, and a two-worker check shows one compiled script and one lock visible to both workers. Record the numbers in the PR body with machine, host, and run count.
- [ ] **Step 3: Commit only an experiment harness, if one was added.** No default change. No trailer: Yannick's fixtures drive `forkMemory: "share"` and are not reused.

## Self-review

- Every Decisions bullet maps to a task:
  - bit and mprotect: Task 1
  - custody, observed pages and shared objects: Task 2
  - break rule, failure and aliases: Task 3
  - extension, ABI, admission and atomics: Task 4
  - drop paths: Task 5
  - docs: Task 6
  - PHP: Task 7
- Names are consistent: `COPY_ON_WRITE`, `cow_shares`, `break_copy_on_write`, `drop_copy_on_write_shares`, `MEMORY_GROUP_BREAK_COW_V1 = 603`, `kandelo.memory-group-cow.v1`, `kernelCopyOnWrite`.
- Every write path into a private frame that existed at the anchor commit is assigned:
  - guest `page()` / `vm_span`, `vm_fill`, `vm_copy` and `vm_write_commit`: Task 4
  - guest atomics, wait and notify: Task 4
  - Rust SDK `group_access`: Task 4
  - kernel execution words: Task 3
  - completions, mailbox and pins: Task 2, by never aliasing them
  - mapping population: only writes fresh unpublished frames, so unaffected
- Co-authorship: Tasks 2, 3 and 5 only, using the trailer above.
