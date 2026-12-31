# Agent Guidance Reference

These files contain detailed operating guidance for agents working in Kandelo.
`CLAUDE.md` is the loaded contract router; use it first, then read the focused
guide for the contract your change touches.

| Contract | Read when touching |
|---|---|
| [Codex feedback](codex-feedback.md) | Describing the scope of a task and reporting a possible cybersecurity false positive |
| `validation.md` | Test selection, evidence, completion claims |
| `campaigns.md` | Long-campaign dispatch, phase checkpoints, context reminders and handoffs |
| `debugging-and-posix.md` | Root-cause debugging, syscall/process/VFS/device behavior |
| `abi.md` | ABI surface, snapshot policy, package/VFS ABI consequences |
| `host-runtime.md` | Node/browser parity, worker protocols, host runtime failures |
| `packages-and-builds.md` | Package recipes, build scripts, resolver/cache behavior |
| `browser-and-user.md` | Browser demos, `ActiveComputer`, sharing, VFS image metadata |
| `images.md` | Filesystem hierarchy, image builders and installed guest paths |
| `performance.md` | Benchmark claims, performance evidence, hot-path restrictions |
| `build-docs-and-prs.md` | Dev shell, build commands, documentation, PR/final report scope |
| `spacefast-deployment.md` | Optional Spacefast builds, explicit targets, publication and reusable deployment examples |

Keep `CLAUDE.md` concise. Put detailed, contract-specific operating rules here
unless an invariant must be visible to every agent on every turn.

For reviewed patch integration and evidence bookkeeping, see the
[integration CLI](../agent-integration.md). Its versioned manifest, durable
ledger and compact handoff work before project binaries are built. It
imports reviewed results and leaves validation execution to its owner;
using it does not broaden evidence scope or close compatibility findings.

[Architecture reflections](../architecture-reflections.md) explain the
reusable design lessons behind these rules. They cover temporary memory
ownership, comparisons with the merge target, filesystem migrations and
tests that observe actual completion and policy.
