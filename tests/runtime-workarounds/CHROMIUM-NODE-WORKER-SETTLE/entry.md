# Chromium Node Worker settle delay

**Retired: the delay is gone.** Host adapter 87 removed it, together with a
shorter one for programs with threads. The cause of the original trap was
never isolated, so no engine defect is claimed.

Status when retired: suspected.

## Defect

The browser Node demo once trapped with an out-of-bounds Wasm access when
Node was launched after a Worker Threads smoke check. The original report did
not isolate whether browser Worker shutdown or Kandelo lifetime handling
caused the trap.

## Workaround and its cost

Commit `538caa863b5` (2026-06-08) added a two-second delay after a Node
guest's Worker was terminated, and later launches waited for it. At first it
applied to every such exit, later only where a Worker had not proved that it
no longer used its memory.

## Why it is gone

The delay stood in for an ownership rule. When it was added, the host gave a
terminated Worker's memory and thread slots to the next program at once, so a
Worker that still ran could write into them. That would explain the trap, but
nobody has shown that it was the cause.

Kandelo now reuses a memory or a thread slot only once every Worker that
could reach it has proved that it no longer does. Without that proof they are
never reused, however long ago the Worker was terminated, so a wait protects
nothing.

## Evidence

- This entry used to ask for the cause of the trap before removing the delay.
  No case that reproduces the trap is known, so the removal rests on the rule
  above and on the check below.
- Rapid relaunch, 2026-12-26, macOS, without the delay: a guest Node starts
  Node with `spawnSync` right after one that ran a Worker thread and shared
  memory with it, and right after one that was killed in an endless loop. All
  launches succeeded: 33 in Chromium, 22 in Firefox and 22 in WebKit.

If the trap comes back, look for a memory or slot that is reused without
proof. Do not bring the delay back.
