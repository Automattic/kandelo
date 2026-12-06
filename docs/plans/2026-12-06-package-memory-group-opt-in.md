# Package memory-group opt-in implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A package can opt a forking program into memory-group execution. The opted-in program then runs grouped with no embedder or launch configuration. At exec or `posix_spawn` the kernel puts it in its grouped parent's group, or creates a new group for it, so its forks share pages copy-on-write.

**Architecture:** The opt-in is a package output flag that the image composer turns into an installed marker beside the existing grouped alternative. At exec and spawn, the Rust kernel reads the marker by the target's source digest and decides one of three things: run ordinary, join the parent's group, or create a group. The host carries out that decision with the grouped launch machinery that already exists. The kernel gains the transitions this needs: creating and removing groups, an ordinary process exec'ing into a group, and a grouped process exec'ing an ordinary program. Hosts grant a default group budget, so nothing needs configuring for the common case.

**Tech stack:** Rust (`runtime-core` memory groups, exec targets, process table; `crates/kernel` exports), TypeScript hosts (`kernel-worker.ts`, `grouped-session-runtime.ts`, Node and browser kernel-worker entries), xtask package manifests, image composer scripts, the PHP package.

**Stacked on:** branch `group-fork-copy-on-write` (PR #1895) at `7b287a1a7a`. Line numbers come from that commit. Re-find each anchor by name before editing.

**Spec:** this plan's Decisions section, which records the maintainer's direction from the planning conversation on 2026-12-06.

## Background

PR #1895 makes grouped `fork()` copy-on-write. Only grouped processes benefit, and today nothing groups a program unless the embedder enables `experimentalMemoryGroup` and the launch selects the memory-group backend. Only the desktop profiles and Activities do that. php-fpm, the motivating workload, therefore never forks grouped.

Two research passes mapped the gaps:

- The host creates at most one group per machine, lazily, in `GroupedSessionRuntime.ensureGroup()` (`host/src/grouped-session-runtime.ts:93-110`). Rust `MemoryGroups::configure` is called with a one-group budget. The group is never removed while the machine runs.
- A grouped parent's fork and `posix_spawn` children join its group (`kernel-worker.ts:25736`, `process_table.rs:952-956`).
- An ordinary process cannot exec into a group. The host refuses to make a running ordinary pid grouped (`kernel-worker.ts:10078-10080`), and Rust exec control assumes a grouped source (`exec_control.rs:65-123`, `grouped_exec.rs:89-146`).
- A grouped process cannot exec an ordinary program (`grouped_exec.rs:44-66`, test `grouped_preflight_refuses_incompatible_or_ordinary_targets_without_committing`). A grouped shell that forks and execs a program with no grouped build fails with `ENOEXEC`.
- Grouped alternatives are built by `[[outputs]] shared_memory_from` and installed at `/usr/libexec/kandelo/memory-group/<source-sha256>/program.wasm` by `installSharedMemoryOutputs` (`images/vfs/scripts/shared-memory-outputs.ts:41-62`). Only the shell image calls it.
- php-fpm in the WordPress, LAMP and nginx-php images loads no PHP `.so`, so grouped `dlopen` does not block it. Grouped Workers drop the `vm_interrupt_timer` message (`grouped-session-runtime.ts:123-128`), so PHP's `max_execution_time` would silently stop working grouped.
- On JavaScriptCore every group's full backing is allocated at creation (`browser-kernel-worker-entry.ts:1338-1347`, workaround `JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`). The cost of creating a group therefore differs by engine.

## Decisions

- **The package opts in, per output.** `[[outputs]]` entries with `shared_memory_from` gain `memory_group = "default"`. Without it, the alternative stays available only to explicit grouped launches, as today. The manifest validator accepts the key only beside `shared_memory_from`.
- **Installed marker.** The composer writes an empty file `default` beside the alternative: `/usr/libexec/kandelo/memory-group/<source-sha256>/default`. The kernel reads it through its own VFS. Image metadata and URLs still cannot grant capacity; the marker only selects within the budget the host granted.
- **The kernel decides, at exec and spawn.** Rust computes the target's source digest, which it already does to bind an alternative, and returns one of `Ordinary`, `Join(group)` or `Create`. Fork never changes membership; it inherits, as today.
  - The caller is grouped and the target is opted in: `Join` the caller's group.
  - The caller is ordinary and the target is opted in: `Create`.
  - The caller is grouped and the target has no alternative or is not opted in: `Ordinary`. The process leaves the group (new transition).
  - The caller is grouped and the target has a non-default alternative: `Join`, as today.
- **Hosts grant a default budget.** Node and browser hosts enable groups by default with a machine budget: a total page reservation, a maximum group count and a default per-group page ceiling. Embedders can still lower or disable it. Defaults, to be revisited after measurement: Node 65,536 pages in total, 8 groups, 8,192 pages per group. Browser 16,384 pages in total, 4 groups, 4,096 pages per group. On JavaScriptCore, where creation allocates the whole group, 2 groups.
- **Out of budget is a visible failure.** If `Create` finds no budget, the exec or spawn fails with `ENOMEM`. It does not quietly run ordinary. The program was opted in, and running it ordinary would hide the boundary.
- **An automatic group ends with its last member.** When its last image retires, the kernel seals the group, drops its storage and removes it, returning its budget. Groups created by an explicit embedder launch keep today's lifetime.
- **Trust.** Joining stays limited to a grouped caller's own descendants, as now. A group never spans two process trees that did not fork from one another.
- **php-fpm is the first consumer.** The php package opts in `php-fpm` only. The WordPress, LAMP and nginx-php images install the alternatives and their markers. nginx and dinit stay ordinary, which means php-fpm creates its group when dinit starts it.
- **WebKit status.** Re-run the WebKit desktop qualification. If it passes, propose removing "experimental" from `docs/browser-support.md` and `docs/shared-memory-groups.md` in this PR, with the evidence.

## Global Constraints

- Program `ABI_VERSION` stays 56 unless a task changes a program-visible contract. Every new kernel export or host-kernel message bumps `HOST_ADAPTER_VERSION` once and regenerates `abi/snapshot.json`.
- Policy lives in Rust (`crates/runtime-core`). TypeScript transports decisions and owns `WebAssembly.Memory` and Worker objects only.
- Node and browser hosts change together. Every behavior test runs on both.
- An unsupported transition fails before the process image is replaced, never after.
- Never define `__linux__`. Never patch php-src for this. Platform layers only.

## Review Focus

1. **A grouped shell execs an ordinary tool** (`sh -c ls` where `ls` has no default alternative). Expect `ls` to run ordinary and the shell to stay grouped. Today this is `ENOEXEC`. Task 4 tests it.
2. **An ordinary parent spawns an opted-in program while the budget is full.** Expect `posix_spawn` to return `ENOMEM` and the parent to keep running. Task 2 tests it.
3. **The last member of an automatic group exits while a sibling is mid-fork.** Expect the group to stay until the fork resolves, then be removed with its budget returned. Task 2 tests it.
4. **An opted-in program execs itself** (php-fpm re-exec on reload). Expect it to stay in its group (`Join`) and not create a second group. Task 5 tests it.
5. **php-fpm `max_execution_time` in a grouped worker.** Expect the script to stop at the limit, as it does ordinary. Task 6 tests it.

---

### Task 1: Kernel-owned group creation and removal, with a machine budget

**Files:**
- Modify: `crates/runtime-core/src/memory_group.rs` (`configure`, `create`, `remove_empty`, retirement), `crates/runtime-core/src/memory_group/backing.rs` (`create_storage`, `drop_storage`)
- Modify: `crates/kernel/src/wasm_api.rs` (configure export signature, new group-created and group-removed host notifications)
- Modify: `host/src/grouped-session-runtime.ts` (several groups instead of one), `host/src/kernel-worker.ts` (`createMemoryGroupBacking` becomes adoption of storage Rust created), `host/src/node-kernel-worker-entry.ts`, `host/src/browser-kernel-worker-entry.ts`
- Test: `crates/runtime-core/src/memory_group/tests.rs`, `host/test/group-memory-kernel.test.ts`

**Interfaces:**
- Produces: `MemoryGroups::configure_budget(budget: GroupBudget) -> Result<(), Errno>`, where `GroupBudget { maximum_reserved_pages: u32, maximum_groups: u32, default_group_pages: u32 }`.
- Produces: `MemoryGroups::create_automatic(&mut self, host: &mut dyn HostIO) -> Result<MemoryGroupId, Errno>`. It creates the group and its storage in one call, charges the budget, and calls the new host import `host_group_created(group, resource)`.
- Produces: `MemoryGroups::retire_if_automatic_and_empty(group, host) -> Result<bool, Errno>`, called from image retirement. It seals, drops storage, removes the group and calls `host_group_removed(group, resource)`.
- Produces, in TypeScript: `GroupedSessionRuntime` keeps a `Map<number, GroupState>` keyed by group id. `onGroupCreated(group, resource)` and `onGroupRemoved(group, resource)` create and close the `GroupMemoryTransport`.

- [ ] **Step 1:** Write the Rust tests. `automatic_groups_charge_and_return_the_budget`: create two groups under a 2-group budget, refuse a third with `ENOMEM`, retire one group's only image, and assert the group is removed and a third can now be created. `an_explicit_group_is_not_removed_when_empty`: an explicitly created group stays after its last image retires.
- [ ] **Step 2:** Run `cargo test -p runtime-core --target aarch64-apple-darwin --lib memory_group::` and confirm the new tests fail.
- [ ] **Step 3:** Implement the budget, `create_automatic`, the removal path and the two host imports. Keep `configure(pages, 1)` working for embedders that pass an explicit option.
- [ ] **Step 4:** Make `GroupedSessionRuntime` hold several groups. Apply JavaScriptCore's full-backing allocation per group. Wire the two host imports on Node and browser.
- [ ] **Step 5:** Run the Rust tests, `host/test/group-memory-kernel.test.ts`, and every grouped SDK probe one at a time on Node. All must pass.
- [ ] **Step 6:** Bump `HOST_ADAPTER_VERSION`, regenerate `abi/snapshot.json`, run `scripts/check-abi-version.sh`, and commit.

### Task 2: Ordinary parent spawns a grouped child in a new group

**Files:**
- Modify: `crates/runtime-core/src/process_table.rs` (`admit_initial_group_exec_target`, near lines 935-966)
- Modify: `host/src/kernel-worker.ts` (`#launchPreparedSpawn`, near line 25736)
- Test: `crates/runtime-core/src/process_table.rs` tests, `host/test/grouped-sdk-execution.test.ts` (new probe)
- Create: `host/test/fixtures/grouped-sdk-ordinary-spawn.c`

**Interfaces:**
- Consumes: `MemoryGroups::create_automatic` (Task 1).
- Produces: `ProcessTable::spawn_group_choice(parent: u32, target: &RetainedExecTarget) -> Result<GroupChoice, Errno>`, where `enum GroupChoice { Ordinary, Join(MemoryGroupId), Create }`. Task 2 needs only `Create` from an ordinary parent; Task 5 adds the marker lookup.
- Produces: an admission path that accepts a spawn child of an ordinary parent into a group the kernel created for that child.

- [ ] **Step 1:** Write the probe. An ordinary C parent `posix_spawn`s a grouped child. The child forks, writes to a private page, and checks the parent of that fork still sees the original value. The parent `waitpid`s and checks exit 0. A second case fills the budget first and expects `posix_spawn` to return `ENOMEM`, with the parent still running. A third case exits the spawned child's last process while its forked sibling is mid-fork, and checks the group is removed once that fork resolves.
- [ ] **Step 2:** Run it on Node. Expect failure with `EPERM` from the parent-group check.
- [ ] **Step 3:** Implement `spawn_group_choice` returning `Create` for an explicit test hook, and admission into the created group. In the host, select the group from the kernel's answer, not only from the parent's registration.
- [ ] **Step 4:** Run the probe on Node and in the three browsers, plus every existing grouped probe on Node. All must pass. Commit.

### Task 3: Ordinary process execs into a group

**Files:**
- Modify: `crates/runtime-core/src/exec_control.rs`, `crates/runtime-core/src/grouped_exec.rs` (`commit_exec_target`, near lines 287-350)
- Modify: `host/src/kernel-worker.ts` (`#launchPreparedExec`, near lines 25799-25845; lift the refusal near 10078-10080), `host/src/grouped-session-runtime.ts`
- Modify: `host/src/node-kernel-worker-entry.ts`, `host/src/browser-kernel-worker-entry.ts` (exec routing near `groupedSession.has(pid) ? … : handleExec`)
- Create: `host/test/fixtures/grouped-sdk-ordinary-exec.c`

**Interfaces:**
- Consumes: `GroupChoice` (Task 2).
- Produces: an exec controller whose source is an ordinary image and whose replacement is a grouped image at generation + 1, in a joined or created group. POSIX identity, descriptors, credentials, signal dispositions and the pending-signal set carry over as on an ordinary exec.

- [ ] **Step 1:** Write the probe. An ordinary process opens a pipe, sets a signal disposition to ignore, then execs a grouped program. That program checks the inherited descriptor and disposition, forks, and checks copy-on-write isolation. Include a case where the grouped image's admission fails after preflight, which must return the error to the still-ordinary caller.
- [ ] **Step 2:** Run it on Node. Expect `ENOEXEC`.
- [ ] **Step 3:** Implement the Rust controller and the host effects. Retire the ordinary Memory and Worker the way `handleExec` retires a superseded generation, then run a grouped root launch with `preserveProcessState`.
- [ ] **Step 4:** Run the probe on Node and the three browsers, the grouped probes on Node, and the Open POSIX exec tests on Node. All must pass. Commit.

### Task 4: Grouped process execs an ordinary program

**Files:**
- Modify: `crates/runtime-core/src/grouped_exec.rs` (`admit_exec_target`, near lines 44-66; update the test `grouped_preflight_refuses_incompatible_or_ordinary_targets_without_committing`)
- Modify: `host/src/kernel-worker.ts`, `host/src/grouped-session-runtime.ts`
- Create: `host/test/fixtures/grouped-sdk-exec-ordinary.c`

**Interfaces:**
- Produces: a grouped exec whose replacement is ordinary. The old image retires with exit-style alias accounting: its copy-on-write shares drop, as on exit. The process then becomes an ordinary registration.

- [ ] **Step 1:** Write the probe. A grouped parent forks, and the child execs an ordinary program. That program writes to stdout and exits 7. The parent checks the output and the status, then checks its own private pages are intact. Add the case from Review Focus 1: the grouped shell runs `sh -c ls`, and `ls` runs ordinary while the shell stays grouped.
- [ ] **Step 2:** Run it on Node. Expect `ENOEXEC`.
- [ ] **Step 3:** Implement it. Rust admits an ordinary target for a grouped caller. Commit retires the old grouped image with exit-style accounting. The host starts an ordinary Worker that preserves process state.
- [ ] **Step 4:** Run the probe on Node and the three browsers, plus all grouped probes. All must pass. Commit.

### Task 5: Package opt-in, installed marker and the kernel's choice

**Files:**
- Modify: `tools/xtask/src/pkg_manifest.rs` (`shared_memory_from` validation, near lines 2141-2156) and its tests
- Modify: `images/vfs/scripts/shared-memory-outputs.ts` (write `default` beside `program.wasm`)
- Modify: `crates/runtime-core/src/process_table.rs` (`spawn_group_choice` and a new `exec_group_choice` reading the marker)
- Modify: `docs/package-management.md` (the Shared-memory outputs section)

**Interfaces:**
- Produces: `memory_group = "default"` in `[[outputs]]`.
- Produces: `ProcessTable::exec_group_choice(pid: u32, target: &RetainedExecTarget) -> Result<GroupChoice, Errno>`, using the Decisions table. The marker path is `/usr/libexec/kandelo/memory-group/<source-sha256>/default`.

- [ ] **Step 1:** Write the xtask tests: `memory_group = "default"` is accepted beside `shared_memory_from` and refused without it. Write a Rust test for each row of the Decisions table, using a VFS with and without the marker. Include Review Focus 4: an opted-in program that execs itself gets `Join`, not `Create`.
- [ ] **Step 2:** Run them and confirm they fail.
- [ ] **Step 3:** Implement the validator, the composer marker, and both choice functions. Remove Task 2's test hook; the marker now drives `Create`.
- [ ] **Step 4:** Opt in the probe fixtures from Tasks 2-4 through a test package or partial image, and run them launched with no `executionBackend` and no embedder option. They must run grouped on Node and in the three browsers. Commit.

### Task 6: Hosts grant a default budget, and grouped Workers keep the VM-interrupt timer

**Files:**
- Modify: `host/src/node-kernel-host.ts`, `host/src/browser-kernel-host.ts` (default budget when `experimentalMemoryGroup` is absent), `host/src/runtime-memory-profile.ts` (count group reservations in `declaredMachineReservationBytes`)
- Modify: `host/src/grouped-session-runtime.ts` (forward `vm_interrupt_timer`), `host/src/vm-interrupt-timer.ts` (translate guest flag addresses for a grouped image)
- Create: `host/test/fixtures/grouped-sdk-vm-interrupt.c`

**Interfaces:**
- Produces: the default budgets in the Decisions section, selected per engine. An embedder option overrides them, and `{ maximumPages: 0 }` disables groups.

- [ ] **Step 1:** Write tests. A Node host with no options runs an opted-in program grouped. A host with groups disabled fails the opted-in exec with `ENOMEM`. A grouped program that arms the VM-interrupt timer is interrupted at its deadline, on Node and in Chromium.
- [ ] **Step 2:** Run them and confirm they fail.
- [ ] **Step 3:** Implement the defaults, the memory-profile accounting and the timer forwarding with address translation.
- [ ] **Step 4:** Run the tests, `./run.sh test browser-memory`, and the grouped probes. All must pass. Commit.

### Task 7: php-fpm opts in

**Files:**
- Modify: `packages/registry/php/package.toml` (add output `php-fpm-shared`: `wasm = "php-fpm-shared.zip"`, `shared_memory_from = "php-fpm"`, `fork_instrumentation = "disabled"`, `memory_group = "default"`)
- Modify: `images/vfs/scripts/build-wp-vfs-image.ts` and the LAMP and nginx-php image scripts (call `installSharedMemoryOutputs`)
- Modify: `images/vfs/products/browser-wordpress.toml`, `browser-lamp.toml`, `browser-nginx-php.toml`, `test-php.toml` (remove the stale `opcache` output request)

- [ ] **Step 1:** Build with `./run.sh partial` for the WordPress image with the php package, announcing the image and packages first. Check the image contains `/usr/libexec/kandelo/memory-group/<sha>/program.wasm` and `default` for php-fpm.
- [ ] **Step 2:** Boot WordPress on Node and in the three browsers. Check `/proc/<pid>` or the group usage API shows the php-fpm master and workers in one group, and that WordPress serves the front page and admin login. Include Review Focus 5: a PHP script that sleeps past `max_execution_time` must be stopped.
- [ ] **Step 3:** Run the WordPress Playwright tests and the PHP package tests. All must pass. Commit.

### Task 8: Measure, re-qualify WebKit and document

**Files:**
- Create: `benchmarks/suites/grouped-fork.ts`, which measures fork time and group allocated pages for a grouped program with a large heap forking N children, with copy-on-write on and off. Off is a local, uncommitted kernel switch.
- Modify: `docs/shared-memory-groups.md`, `docs/browser-support.md`, `docs/architecture.md`, `docs/sdk-guide.md`
- Create: `docs/measurements/2026-12-<day>-php-fpm-memory-group.md`

- [ ] **Step 1:** Run `grouped-fork` with copy-on-write on and off on Node and in Chromium. Record fork time and allocated pages per child.
- [ ] **Step 2:** Measure LAMP (6 php-fpm workers) grouped against ordinary on Node and in Chromium:
  - resident memory of the php-fpm process family, from `/proc/<pid>/status` and group usage;
  - worker fork time;
  - request latency for the WordPress front page, using alternating pairs as in PR #1895.
- [ ] **Step 3:** Run all benchmark suites before and after on both hosts. The syscall hot path changed in Tasks 3-4, so the performance contract requires it.
- [ ] **Step 4:** Run `playwright.canonical-shared-desktop.config.ts`, including `shared-desktop-lifecycle.check.ts`, five times in WebKit. If every run passes, update the WebKit status in `docs/browser-support.md` and `docs/shared-memory-groups.md` with the evidence. If any fails, keep the status and record the failure.
- [ ] **Step 5:** Update the docs:
  - the opt-in contract;
  - the default budgets;
  - automatic group lifetime;
  - the new exec transitions;
  - the php-fpm consumer.

  Remove "PHP-FPM sources, images, configuration and defaults are outside this feature's integration scope" from `docs/shared-memory-groups.md` and "Ordinary programs, including PHP-FPM, keep their existing build and launch" from `docs/sdk-guide.md`. Commit.
