# Chromium Node Worker settle delay

Status: suspected.

## Defect

The browser Node demo previously trapped with an out-of-bounds Wasm access
when launched after a Worker Threads smoke check. The original report did
not isolate whether browser Worker shutdown or Kandelo lifetime handling
caused the trap.

## Workaround and its cost

Commit `538caa863b5` added a two-second browser delay after Node guest
Worker termination. Until the delay is over no other program starts
(`startDelay` in the browser's kernel Worker). The fallback applies when main or thread retirement
is unproven. Exact retirement releases the delay. The independent memory
ownership proof still governs retirement of every process backing.

## Evidence

In Chromium 153.0.8010.12 on macOS, the prior unconditional delay accounts
for about 1.97 seconds in four repeated missing-command forks after the
first launch. The child memory copies take 10–16 milliseconds. The test
uses the normal guest launch path and provides evidence about Kandelo's
teardown queue. The historical trap has no standalone reproduction.

## Removal criteria

Reproduce the historical launch trap with a minimized browser-only case
or identify a Kandelo lifetime failure that explains it. Remove the
unproven-retirement delay after the underlying cause is resolved and
the rapid relaunch check passes on the affected browser.
