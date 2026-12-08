# JSC-OMG-CCMP-DROPS-OR-OPERANDS

Status: confirmed on Playwright WebKit 26.6 (`webkit-2359`, JavaScriptCore
626.1.6+), macOS 27.2.1 on arm64. Playwright WebKit 27.2 (`webkit-2388`)
and the released system JavaScriptCore of macOS 27.2.1 (22625.2.8.11.9)
both returned the expected values in the standalone probe.

## Defect

JavaScriptCore's optimizing WebAssembly tier (OMG, B3 then Air) on ARM64
miscompiles a branch whose condition is

    (x | y | (c != k1) | (d != k2)) == 0  &&  e == 0

where `x` and `y` are plain i32 values and the other two OR operands are
comparisons. It lowers the condition to a chain of conditional compares
(`cmp`, `ccmp`, `ccmp`, `b.eq`) that tests `c`, `d` and `e` but never reads
`x` or `y`. The branch is therefore taken whenever `c == k1`, `d == k2` and
`e == 0`, even when `x | y` is not zero.

The WebAssembly core specification defines `i32.or`, `i32.ne`, `i32.eqz`,
`i32.and` and `if` exactly, with no implementation latitude, so the
function in `repro/repro.wat` must return 1 for `f(d, 1, 0, 1, 0)` with any
`d`:

    f(d, a, b, c, e) = !( !(a | b | (c != 1) | (d != 0)) & (e == 0) )

On the affected build, once OMG has compiled `f` (after roughly 40,000 to
100,000 calls), `f(0, 1, 0, 1, 0)` returns 0.

The shape is narrow. Single changes to the 71-byte module, tested on
Playwright WebKit 26.6 at 400,000 calls each (`.context/d-wk1/reduce/hand/`
in the producing worktree):

| Variant | Result |
|---|---|
| As in `repro.wat` | wrong for every `d = 0` call after tier-up |
| The ORs re-associated as `a \| (b \| ((c != 1) \| (d != 0)))` | wrong |
| The same condition in an `if`/`else` without the outer `i32.eqz` | wrong |
| The operands loaded from memory (shared or not) instead of parameters | wrong |
| `c != 1` replaced by `i32.eqz` of a value that is 1 | wrong |
| The condition returned as a value (`local.set $r (cond)`), no branch | correct |
| The condition as an `if (result i32)` that yields 1 or 0 | correct |
| Only three OR leaves (`b` or `c != 1` removed, or `c != 1` replaced by a second `d != 0`) | correct |
| `a` and `b` turned into comparisons (`a != 0`, `b != 0`) | correct |
| `a \| b` turned into one comparison (`(a \| b) != 0`) | correct |
| `c != 1` replaced by a plain value | correct |
| `e == 0` replaced by a constant 1 | correct |

So the trigger is a branch on `i32.eqz` of an OR tree that holds both an OR
of two plain values and two comparisons, combined by `i32.and` with one
more comparison.

## Why Kandelo is affected

The kgpu OpenGL ES driver's `glClear` (Rust, `kandelo-gl`) runs
`State::sync_clear_state` inline. That function compares the wanted clear
state (color mask, scissor test, scissor box and so on) with the copy last
sent, field by field. Compiled, the comparison is one OR of `!=` results
and plain byte values, and a `br_if` skips encoding a `SetState` when the
OR is zero. In `deqp-gles2.wasm`, once `glClear` reaches OMG on WebKit,
that `br_if` tests only some of the fields. A changed color mask or
scissor is treated as unchanged, so the `SetState` is never sent. Seven
dEQP `functional.color_clear` cases then fail on WebKit only:
`masked_rgb`, `masked_rgba`, `masked_scissored_rgb`,
`masked_scissored_rgba`, `scissored_rgb`, `scissored_rgba` and
`short_scissored_rgb` (see
[kgpu conformance](../../docs/graphics/kgpu-conformance.md)).

The shape is ordinary compiler output: any guest program, and any
JavaScriptCore-compiled WebAssembly, can produce it. Other WebKit-only
misbehavior in guest code that appears only after a long run may have the
same cause.

## Workaround and its cost

None. No code in the tree works around this defect, so it has no tagged
sites; the two documents that disclose it are listed in
`sites_without_tags`. WebKit stayed at 12 Pass, 7 Fail on
`functional.color_clear` through slice 4b Task 6c.
In the slice 4b Task 7 run (WebKit at `18bff107bb`) all 19 passed: that
build did not hit the defect, and why was not examined. The compiler defect
can still affect other guest code running on the affected engine.

The maintainer chose option 1 below on 2026-11-29: no workaround, wait for
a WebKit fix, and revisit if the defect reaches a Safari release. The
other options are kept for that review. None is implemented.

1. **Wait for a WebKit fix.** No cost in code. The released JavaScriptCore
   does not have the defect, so it appears to be a regression on WebKit's
   development branch. If it reaches a Safari release unfixed, Safari users
   get the wrong behavior too.
2. **A post-link rewrite in the toolchain** (for example a Binaryen pass in
   the SDK's post-link `wasm-opt` step or next to the fork instrumenter)
   that turns each plain operand of an OR tree under a branch `i32.eqz`
   into a comparison (`x` into `x != 0`). The variants above show that this
   shape compiles correctly. Costs: a new pass on every guest module, more
   code in hot comparisons, and a rebuild of every binary. It covers only
   modules built through the Kandelo SDK, not user-supplied wasm. It is
   also a guess about B3's pattern matching: B3 may fold `x != 0` under an
   OR back into the failing shape in other contexts, and only this one
   shape has been tested.
3. **A source change in `sync_clear_state`**, such as always sending the
   whole clear state, or computing the "changed" flag as a stored value
   rather than a branch condition. This fixes `glClear` only, and it would
   hide the defect in the one place it was found while leaving every other
   guest exposed. Its cost is small, one extra `SetState` per clear in the
   first option.
4. **Changing the fork instrumentation's wrapper.** Earlier, removing the
   `try_table`/`loop` wrapper made the extracted `glClear` pass. The reduced
   module has no exception handling, loop or call at all, so the wrapper is
   not part of the defect. It only affected whether B3 formed this shape
   in that one function. Changing the wrapper costs a fork-instrumentation
   redesign and would not fix the class of defect.

## Evidence

The original runs used macOS 27.2.1 (arm64) and Playwright 1.63.0.
Their evidence is in `.context/d-wk1/` of the producing worktree.

**Playwright WebKit 27.2, 2026-12-08.** Both the full registry run and a
targeted rerun on Playwright 1.65.2 (`webkit-2388`, macOS 27.2.1 arm64)
reported `not-reproduced`. Each run made two attempts with 2,000,000 calls
per attempt. Every call returned the expected value.

**The original failure.** The kgpu stream on WebKit lacked the `SetState`
records that Chromium's had. The driver's in-memory state showed
`color_mask` changed while `sent_clear_state.color_mask` did not
(`.context/d-wk1/state-webkit-vs-chromium.txt`).

**The extracted `glClear`.** This is `glClear` taken out of
`deqp-gles2.wasm`, with stubs for its callees and a loop that sets a new
wanted mask before each call (`.context/d-wk1/repro/glclear.wasm`, 2,189
bytes):

| Engine | Calls | Result |
|---|---:|---|
| Playwright WebKit 26.6 | 300,000 | wrong from call 38,148, then every call wrong |
| Playwright WebKit's own `jsc` shell | 400,000 | wrong from call 36,485 |
| Same `jsc`, `--useOMGJIT=false` | 400,000 | correct |
| Chromium 153.0.8010.12 | 300,000 | correct |
| Firefox 155.0 | 300,000 | correct |

The Playwright build ships its own shell at
`webkit-2359/JavaScriptCore.framework/Helpers/jsc`. It runs in place with
`DYLD_FRAMEWORK_PATH` set to the `webkit-2359` directory.
`--dumpOMGDisassembly=true` on the extracted `glClear` (5,000,000 calls,
wrong from call 71,126) shows the "unchanged" `br_if` at wasm offset
0x443:

    b3 Int32 b@532 = BitOr(b@523, b@527)        ; OR of b@699, b@706, b@1661,
                                                 ;   b@709, b@717, b@1628, b@1657
    b3 Int32 b@722 = Equal(b@532, $0)            ; I32Eqz @0x43c
    b3 Int32 b@725 = Equal(b@1599, b@1618)       ; I32Eq  @0x441
    b3 Int32 b@726 = BitAnd(b@722, b@725)        ; I32And @0x442
    b3 Void  b@727 = Branch(b@726)               ; BrIf   @0x443
    asm  cmp  w6, w27                            ; b@699
    asm  ccmp w5, w6, #0, eq                     ; b@706
    asm  ccmp w6, w7, #0, eq                     ; b@725
    asm  b.eq ...

The OR has seven operands, but the emitted chain tests two of them and the
`i32.eq`. Excerpt: `.context/d-wk1/reduce/omg-dump-glclear-excerpt.txt`.

**Reduction.** Binaryen 133's `wasm-reduce` ran on the extracted module
for 28 minutes (about 1,900 tests). A test counted as interesting when
WebKit gave a wrong answer after at least 1,000 correct calls and Chromium
answered correctly for 200,000 calls. The result was a 136-byte module
with one function, no exception handling, no loop and no calls
(`.context/d-wk1/reduce/reduced136.wat`). From it, the module in
`repro/repro.wat` was written by hand and then reduced one change at a
time (the table above). The page embeds the module as hand-encoded bytes;
`wasm-as repro.wat` produces the same 71 bytes.

**Tiers of the minimal module**, Playwright `webkit-2359` `jsc`, with
`repro-jsc.js` (the draft report has the script):

| Options | Result |
|---|---|
| default | wrong from call 36,920 (100,956 in another run) |
| `--thresholdForOMGOptimizeAfterWarmUp=10 --thresholdForOMGOptimizeSoon=10` | wrong from call 5,576 |
| `--useWasmIPInt=false` | wrong from call 37,776 |
| `--useOMGJIT=false` | correct for 2,000,000 calls |
| `--useBBQJIT=false` | correct for 2,000,000 calls |

OMG output for the minimal module on the affected build:

    Air CompareOnFlags32 %x3, $1                          ; c == 1
    Air CompareConditionallyOnFlags32 %x0, $0, $0, Equal  ; d == 0
    Air CompareConditionallyOnFlags32 %x4, $0, $0, Equal  ; e == 0
    Air BranchOnFlags Equal                               ; -> return 0

The same function on macOS 27.2.1's system `jsc`
(`/System/Library/Frameworks/JavaScriptCore.framework/Versions/A/Helpers/jsc`,
JavaScriptCore 22625.2.8.11.9, the same build number as Safari 27.2) also
reaches OMG, and computes the whole OR before comparing:

    Air Compare32 NotEqual, %x3, $1, %x3
    Air Compare32 NotEqual, %x0, $0, %x0
    Air Or32 %x1, %x2, %x1                                ; a | b
    Air Or32 %x3, %x0, %x0
    Air Or32 %x0, %x1, %x0
    Air CompareOnFlags32 %x0, $0
    Air CompareConditionallyOnFlags32 %x4, $0, $0, Equal
    Air BranchOnFlags Equal

It answers correctly for 2,000,000 calls, including with the lowered OMG
thresholds. Full dumps: `.context/d-wk1/reduce/omg-dump-playwright-jsc.txt`
and `omg-dump-system-jsc.txt`.

**`repro/repro.html` through `driver.mjs`** (2026-11-28, 3 attempts each):

| Target | Version | Verdict |
|---|---|---|
| webkit (`webkit-2359`) | 26.6 | reproduced 3 of 3; first wrong call 55,880 in one attempt |
| chromium (`chromium-1243`, `chromium` channel) | 153.0.8010.12 | not-reproduced 3 of 3 (2,000,000 calls each) |
| firefox (`firefox-1543`) | 155.0 | not-reproduced 3 of 3 (2,000,000 calls each) |

Not tested: x86_64 (Linux WebKit), Safari itself (the system shell above
uses the same framework, but Safari was not run), Safari Technology
Preview, iOS, and whether B3's JavaScript tier (FTL) has the same defect.

## Why this is not a Kandelo defect

The reproduction is a hand-written 71-byte module. It has five parameters
and one local, and no memory, imports, tables or calls. The page contains
no Kandelo code and needs no Kandelo build. Its expected result follows
from the core specification alone. The page checks each result against the
same expression computed in JavaScript. It first probes four inputs, which
show the function returns both 0 and 1 correctly before any tier-up. The
same bytes are correct on Chromium, on Firefox, on the affected
JavaScriptCore with OMG disabled, and on the released JavaScriptCore. The
affected build's own disassembly shows the operand missing from the
emitted branch.

## Draft upstream report

Not filed. The maintainer is holding this draft for now (2026-11-29).

- **Title:** [JSC][ARM64] Wasm OMG drops OR operands when lowering a branch
  on eqz(or-tree) to a ccmp chain
- **Product / component:** WebKit / JavaScriptCore
- **Summary:** On ARM64, OMG compiles `if (!( !(a | b | (c != 1) |
  (d != 0)) & (e == 0) ))` so that the branch never reads `a | b`. The
  function returns 0 for `f(0, 1, 0, 1, 0)` after tier-up; the correct
  result is 1. Air shows `CompareOnFlags32` on `c` and
  `CompareConditionallyOnFlags32` on `d` and `e`, and no `Or32` of `a` and
  `b`. The released JavaScriptCore 22625.2.8.11.9 (macOS 27.2.1) computes
  the OR first and is correct, so this looks like a regression in the
  conditional-compare lowering.
- **Steps:** open `repro.html` from the attached `repro/` directory (any
  static server). It calls `f` up to 2,000,000 times and prints
  `reproduced` or `not-reproduced`. Or run this in the `jsc` shell:

  ```js
  const bytes = new Uint8Array([
    0x00,0x61,0x73,0x6d,0x01,0x00,0x00,0x00,0x01,0x0a,0x01,0x60,0x05,0x7f,
    0x7f,0x7f,0x7f,0x7f,0x01,0x7f,0x03,0x02,0x01,0x00,0x07,0x05,0x01,0x01,
    0x66,0x00,0x00,0x0a,0x26,0x01,0x24,0x01,0x01,0x7f,0x20,0x01,0x20,0x02,
    0x72,0x20,0x03,0x41,0x01,0x47,0x20,0x00,0x41,0x00,0x47,0x72,0x72,0x45,
    0x20,0x04,0x45,0x71,0x45,0x04,0x40,0x41,0x01,0x21,0x05,0x0b,0x20,0x05,
    0x0b]);
  const f = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f;
  let first = -1;
  for (let i = 0; i < 2000000 && first < 0; i++)
    if (f(i & 3, 1, 0, 1, 0) !== 1) first = i;
  print(first < 0 ? 'PASS' : `FAIL at call ${first}`);
  ```

  Add `--dumpOMGDisassembly=true` to see the branch.
- **Expected:** `f(d, 1, 0, 1, 0)` is 1 for every `d`.
- **Actual:** after about 40,000 to 100,000 calls, `f(0, 1, 0, 1, 0)`
  returns 0 for every call.
- **Versions:** reproduces on Playwright WebKit 26.6 (`webkit-2359`,
  JavaScriptCore 626.1.6+), macOS 27.2.1 arm64, in the page and in that
  build's `jsc` shell. Does not reproduce on macOS 27.2.1's system
  JavaScriptCore 22625.2.8.11.9, Chromium 153 or Firefox 155.

## Removal criteria

There is no workaround to remove. When a WebKit build no longer
reproduces, record the observation. If it is a released Safari, set the
status to `fixed-upstream`, then rerun
`scripts/run-graphics-cts.sh gles2 webkit functional.color_clear`
and remove the WebKit `color_clear` known gap from
`docs/graphics/kgpu-conformance.md` and `docs/architecture.md`. If a
mitigation from the list above is adopted, tag its sites with this ID.
