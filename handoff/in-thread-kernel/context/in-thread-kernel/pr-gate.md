## Purpose

Every channel system call passes through the kernel Worker's entry gate, which keeps host code from re-entering Rust while it holds kernel state, revokes a call's authority once the call ends, and fails the kernel generation after a trap. On Node, each `getpid` left about 23.9 KB of short-lived JavaScript objects in the kernel Worker; about a third came from the gate's per-call capability objects. That garbage costs collection time on every syscall and raises the kernel Worker's heap peak. This PR cuts it by about a fifth, with the same guarantees.

## Approach

All in `host/src/kernel-entry-gate.ts` and `host/src/kernel-worker.ts`:

- Each void ingress issues one frozen object that is both its token and its scope. Its state lives in private fields, read only by functions assigned from `KernelEntryGate`'s static block, so code holding a scope cannot forge, inspect or change it, and no replaceable method sits on the authority path. This replaces a token, a scope, a WeakMap record and two closures per ingress.
- Export wrappers pass their argument array straight to the gate instead of building an operation closure and a `Reflect.apply` argument list per call. The per-ingress wrapper cache is two small arrays instead of a dictionary object. The cache itself stays, because callers rely on one wrapper per export within an ingress.
- Export presence checks read the raw export namespace instead of building a scoped wrapper (two of the six lookups per syscall only checked presence), and the handwritten process-address checks are methods instead of closures allocated on every syscall.
- `KANDELO_HEAP_PROFILE=<file>` makes the Node kernel Worker write a V8 sampling heap profile (counting collected objects) at shutdown; `docs/profiling.md` explains how to read it.

Two tests are new: lookalike and prototype-built scopes are rejected, and one ingress's scope, facade and effect registrar fail inside the next ingress. The second is the only test that fails if the gate's active-scope check is removed; the older stale-scope tests run outside any ingress, where another check also rejects them.

## Validation

On `develop` at 89068a4dec, Node 24, macOS, with existing artifacts:

- Heap profile of a 50,000-iteration `getpid` loop (255,000 calls): 23.9 KB allocated per syscall before, 18.5 KB after (−22.6%).
- Full Node benchmark suite (`benchmarks/run.ts --rounds=3`), baseline and change alternated twice. `syscall-io/syscall_latency_us` improved in both rounds (35.4 → 34.0 µs, 36.2 → 34.7 µs). Every other difference was inconsistent between rounds: each row flagged in one round (MariaDB bootstrap, WordPress first response, stdin throughput) moved the other way in the other round.
- On the branch rebased onto `develop` at cb894dfcf0: the host type-check and package build pass, and 619 tests in 11 files pass (entry gate, context audit, retry, kernel-scratch contract, scratch regions and transfer boundaries, public scratch, pointer width, clone TID authority, process address space, host-adapter manifest).

- Browsers: the syscall round-trip harness (`benchmarks/syscall-round-trip/round-trip.spec.ts`), which runs a guest program's `getpid` and `pread` through the real browser kernel Worker and its entry gate, passed in Chromium 159, Firefox 159 and WebKit 27.2 with and without this change. Median microseconds per call, ordinary process, 3 rounds of 5 samples:

| Engine | Call | `develop` | This PR |
|---|---|---:|---:|
| Chromium | `getpid` | 23.5 | 21.1 |
| Chromium | `pread` | 26.5 | 24.0 |
| Firefox | `getpid` | 30.8 | 24.2 |
| Firefox | `pread` | 37.0 | 28.3 |
| WebKit | `getpid` | 29.3 / 33.6 / 31.8 | 33.1 / 30.3 / 30.9 |
| WebKit | `pread` | 30.2 / 37.3 / 33.9 | 36.3 / 33.1 / 33.6 |

  WebKit's first pair showed this PR slower; two more alternating pairs did not reproduce it, so WebKit is unchanged within noise.

Not run: the browser application benchmark suites (WordPress, MariaDB). Their images need a large package rebuild that was not done for this change.
