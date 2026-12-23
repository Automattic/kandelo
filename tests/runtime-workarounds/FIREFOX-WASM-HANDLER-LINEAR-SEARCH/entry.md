# FIREFOX-WASM-HANDLER-LINEAR-SEARCH

Status: confirmed on released Firefox 161.0.1 and Playwright Firefox 162.0
(`firefox-1586`), macOS 27.3.1 on an Apple M5 Max. Not tested on Linux or
Windows, or on other CPUs. Mozilla already tracks the cause as
[bug 1966536](https://bugzilla.mozilla.org/show_bug.cgi?id=1966536).

## Defect

This is a performance defect. Firefox delivers the exception to the right
handler, and no specification sets a time limit.

When a WebAssembly exception is thrown, SpiderMonkey looks for a handler in
each Wasm frame the exception passes. `CodeBlock::lookupTryNote`
(`js/src/wasm/WasmCode.cpp`) does that by walking the code block's list of
handlers ("try notes") from the start until one covers the frame's address.
A frame with no handler walks the whole list. The baseline compiler puts
the whole module in one code block, so each frame costs time proportional
to the number of handlers in the module, including handlers in functions
that never run.

A function that the optimizing compiler recompiles later gets a small block
of its own, and its search becomes short. A program therefore sees slow
throws first and faster ones after it warms up.

## Why Kandelo is affected

Kandelo's fork instrumentation gives each function that can reach `fork` an
exception handler, and it saves a program's stack by throwing through every
frame. Large programs therefore have many handlers: after
[#2208](https://github.com/Automattic/kandelo/pull/2208), about 18,000 in
Ruby and 2,000 in bash. Ruby's fibers and exceptions both throw.

A user sees programs that throw often start slowly in Firefox. Creating
60,000 Ruby fibers takes about 26 s there, and the first fibers take longer
(0.51 ms each) than later ones (about 0.4 ms). This entry's defect is one
part of that time; its exact share is not measured.

## Workaround and its cost

None. #2208 stopped the instrumenter from emitting handlers that did
nothing, which halved the count in Ruby (35,861 to 17,999) and bash (3,922
to 1,995). It was prompted by this defect, but it removes waste on every
engine, so it is not a workaround and carries no tag. The same reason is
given in `docs/fork-instrumentation.md` and in a comment in
`crates/fork-instrument/src/streaming/activation/capture.rs`.

## Evidence

`repro/repro.html` throws 50 times per batch through 11 functions that have
no handler, to a catch in the function above them. Each module also has
100,000 small functions that never run. Only the number of those that
contain a `try_table` changes. The others have a plain block of the same
shape, so the number of functions is the same. The page checks that every throw
was caught, and judges the median of the first three batches.

Microseconds per throw, 2026-12-23, other builds running on the machine:

| Handlers in functions that never run | 0 | 25,000 | 50,000 | 100,000 |
|---|---|---|---|---|
| Firefox 162.0 (Playwright `firefox-1586`) | 23 | 110 | 180 | 311 |
| Firefox 161.0.1 (released), run 1 | 25 | 115 | 212 | 414 |
| Firefox 161.0.1 (released), run 2 | 35 | 146 | 248 | 479 |
| Firefox 161.0.1 (released), run 3 | 22 | 121 | 214 | 454 |
| Chromium 160.0.8195.19 (control) | 0.4 | 0.2 | 0.2 | 0.2 |
| WebKit 27.2 (control) | 0.8 | 0.8 | 0.8 | 0.4 |

The growth is about 0.3 to 0.4 ns per handler per frame. The controls'
values are near the timer's resolution; they show no growth, not an exact
cost.

The released Firefox ran headless with a new profile. The page was served
with the headers the driver uses, plus a script that sent the verdict back.

Effect of halving the handlers in Ruby (#2208, Playwright `firefox-1586`):

| Ruby on Firefox | Before | After |
|---|---|---|
| Create 60,000 fibers, total | 32 s | 26 s |
| Each of the first fibers | 0.81 ms | 0.51 ms |

Firefox also spends about 20 µs per throw with no other handlers in the
module, against less than 1 µs in the other engines. That is a separate
cost. [Bug 2104694](https://bugzilla.mozilla.org/show_bug.cgi?id=2104694)
describes about 10 µs for each throw that leaves its function, which fits,
but we have not shown that it is the same cost.

## Why this is not a Kandelo defect

The reproduction contains no Kandelo code or build output: the page
generates its own modules. The code that runs is identical in all of them.
Chromium and WebKit show no growth on the same page, and the linear search
is visible in SpiderMonkey's source.

## Draft upstream report

Not filed. Mozilla already has this bug, so a new report would be a
duplicate. Post this as a comment on
[bug 1966536](https://bugzilla.mozilla.org/show_bug.cgi?id=1966536)
("Optimize try note searching", Core / JavaScript: WebAssembly) and attach
`repro/repro.html`. As of 2026-12-23 it was open, with a work-in-progress
patch from 2026-12-11 that uses a binary search. Check its state first: if
the patch has landed, test a Nightly that contains it and report the result.

> We see this in practice and have a small test page for it (attached).
>
> The page throws through 11 functions with no handler. The module also has
> 100,000 functions that never run, and only the number of those containing
> a `try_table` changes. Time per throw on Firefox 161.0.1, macOS, Apple M5
> Max:
>
> - 0 handlers: 22 to 35 µs
> - 25,000 handlers: 115 to 146 µs
> - 50,000 handlers: 212 to 248 µs
> - 100,000 handlers: 414 to 479 µs
>
> Chromium 160 and Playwright WebKit 27.2 stay under 1 µs at every size.
>
> To run it, open `repro.html` from any static server. It prints
> `reproduced` or `not-reproduced` and the timings.
>
> We found this through Ruby compiled to WebAssembly, which had about 36,000
> handlers in one module. Halving that number cut the time to create 60,000
> Ruby fibers in Firefox from 32 s to 26 s. The cost is highest before
> functions are recompiled by the optimizing tier, because baseline code
> shares one list of try notes for the whole module.

The fixed cost of 20 to 35 µs with no handlers belongs in bug 2104694, not
in this comment.

## Removal criteria

There is no workaround to remove. When a Firefox build no longer
reproduces, record the observation. If it is a released Firefox
(`firefox-stable`), set the status to `fixed-upstream`, measure Ruby fiber
creation on it again, and update the Firefox section in
`docs/browser-support.md` and the sentence about SpiderMonkey in
`docs/fork-instrumentation.md`. Keep the instrumenter's one-handler rule.
