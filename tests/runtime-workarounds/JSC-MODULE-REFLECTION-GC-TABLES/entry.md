# JSC-MODULE-REFLECTION-GC-TABLES

Status: confirmed on Playwright WebKit 26.5 (`webkit-2336`) in a page and
on macOS 27.2.1's system JavaScriptCore 22625.2.8.11.9 (the framework
Safari 27.2 loads) in its `jsc` shell. Playwright WebKit 26.6 and 27.2, and
macOS 27.3's system JavaScriptCore 22626.1.17.11.6 (Safari 27.3), do not
reproduce it. The probe has not been run in a Safari page. On 2026-12-17,
a user's Safari 27.2 (22625.2.8.11.9) on macOS 27.2.1 (26B131) reported
this exact TypeError when starting `sh` on kandelo.space.fast.

## Defect

JavaScriptCore compiles a module that imports a table whose element type is
`anyref` (0x6e) or `exnref` (0x69), and then
`WebAssembly.Module.imports(module)` throws:

    TypeError: WebAssembly.Module.imports unable to produce import descriptors for the given module

`WebAssembly.Module.exports(module)` throws the matching TypeError
("unable to produce export descriptors") for a module that exports such a
table. Tables of `funcref` and `externref`, and tag imports, reflect
correctly.

The WebAssembly JS API defines `imports()` and `exports()` for every
compiled module: each returns one descriptor per import or export, carrying
`module` (imports only), `name` and `kind`. The element type of a table is
not part of that answer, so a module the engine has compiled must reflect.

The affected builds add a `type` member to each descriptor (from the JS API
type-reflection proposal), for example
`{"module":"env","name":"x","kind":"table","type":{"minimum":1,"element":"funcref"}}`.
The builds that do not throw return no `type` member at all. WebKit's
current source matches: `createTypeReflectionObject` in
`Source/JavaScriptCore/wasm/js/WebAssemblyModuleConstructor.cpp` builds
that member and throws this TypeError when `Wasm::typeToJSAPIString`
cannot name a table's element type or a function signature's parameter or
result type.

## Why Kandelo is affected

The host reads the imports of every program and library to build its import
object. Until program ABI 57, every program that can fork, `bash` for example,
imported a table of `anyref`, so on an affected engine none could start.

Since then no program imports such a table. Those that can fork export two
tables of `exnref` (`__kandelo_fork_resume_table_2` and `_3`), but the host does not
ask for a program's exports. Two cases are left:

- A library that uses fibers imports functions that take an `anyref` or an
  `exnref` (`kandelo.continuation-library.v1`). By the source above, an
  affected engine cannot name these types either. Not tried.
- The module that Kandelo generates to resume a fork can import the tables of
  `exnref`. `host/src/program/fork-on-demand-resume.ts` asks the engine for its
  imports, because nothing reads that module. Not tried on an affected engine.

## Workaround and its cost

`host/src/program/wasm-module-reflection.ts` keeps a `WeakMap` from each
`WebAssembly.Module` Kandelo compiles to import and export descriptors that
the kernel's reader of Wasm files (`crates/wasm-artifact`) took from the exact
bytes it compiled. `wasmModuleImports` and `wasmModuleExports` answer from that
map and fall back to the native API only for a module that is not in it. Introduced in 8bc2046b88
("Host: Reflect ABI 43 modules from admitted bytes"); the kernel worker's
compile cache now registers its modules too.

Tagged sites:

- `host/src/program/wasm-module-reflection.ts`: the registry and its readers.
- `host/src/program/program-facts.ts`: registers each program.
- `host/src/program/dylink.ts`: side modules register their descriptors. Two checks of
  a program's imports there were added in #1884 with direct
  `WebAssembly.Module.imports()` calls. On an affected Safari, every
  fork-instrumented program then failed to start with this TypeError, which
  is how the 2026-12-17 user report arose. Rust makes these checks now
  (`crates/wasm-artifact/src/loading.rs`).

Cost: a small descriptor array per live module. The reader is run in any case.
A module an embedder compiles without registering descriptors still uses the
native API, so on an affected engine reflecting it throws as before.

## Evidence

All runs on 2026-12-07, macOS 27.2.1 (26B131), arm64.

**`repro/repro.html` through `driver.mjs`.** The older Playwright releases
were run with an unmodified copy of this tree's `driver.mjs` whose
`apps/browser-demos/node_modules` resolved to another local install of that
Playwright release.

| Target | Playwright | Build | Version | Verdict |
|---|---|---|---|---|
| webkit | 1.62.1 | `webkit-2336` | 26.5 | reproduced, 3 of 3 |
| webkit | 1.63.0 | `webkit-2359` | 26.6 | not-reproduced, 1 of 1 |
| webkit | 1.65.2 | `webkit-2388` | 27.2 | not-reproduced, 1 of 1 |
| chromium (control) | 1.65.2 | `chromium` channel | 159.0.8154.6 | not-reproduced, 1 of 1 |
| firefox (control) | 1.65.2 | | 159.0 | not-reproduced, 1 of 1 |

**`repro/probe.js` in JavaScript shells.**

| Shell | Verdict |
|---|---|
| macOS 27.2.1 system `jsc` (`/System/Library/Frameworks/JavaScriptCore.framework/Versions/Current/Helpers/jsc`, JavaScriptCore 22625.2.8.11.9) | reproduced |
| `jsc` of Playwright `webkit-2311` (26.5) | reproduced |
| `jsc` of Playwright `webkit-2336` (26.5) | reproduced |
| `jsc` of Playwright `webkit-2359` (26.6) | not-reproduced |
| `jsc` of Playwright `webkit-2388` (27.2) | not-reproduced |
| Bun 1.4.4 (JavaScriptCore, WebKit `d6375c72`) | not-reproduced |
| Node.js 24.22.1 (control) | not-reproduced |

The Playwright shells run in place with `DYLD_FRAMEWORK_PATH` set to the
build directory. Safari 27.2 reports bundle version 22625.2.8.11.9, the
same as the system framework, which is why the system shell result is
recorded as `safari` 27.2. Safari itself, Safari Technology Preview and iOS
were not run.

Earlier, in Kandelo: 8bc2046b88 recorded that WebKit compiled fork
artifacts while `WebAssembly.Module.imports()` failed on them. Its
Playwright test (`apps/browser-demos/test/wasm-module-reflection.spec.ts`, since
removed: every browser test of `fork` needs the workaround)
captured the native error but asserted only the registered reflection. A
first probe on the system `jsc` showed the same throw for a fork-instrumented
`bash.wasm`, and none for a module whose only import is a tag.

## Why this is not a Kandelo defect

The reproduction is four pairs of hand-encoded modules of at most 21 bytes,
each with one table import or one table export and nothing else. The page
contains no Kandelo code and needs no Kandelo build. Every module compiles
on every engine tested, and the funcref and externref controls reflect on
every engine, so the probe reaches the reflection call. The expected
answer follows from the JS API alone, and Chromium, Firefox, Node.js, Bun
and the newer WebKit builds give it.

## Draft upstream report

Not filed; reporting is human-only.

- **Title:** WebAssembly.Module.imports()/exports() throw for a module with
  an anyref or exnref table
- **Product / component:** WebKit / JavaScriptCore
- **Summary:** A module that imports a table of `anyref` or `exnref`
  compiles, but `WebAssembly.Module.imports()` throws "TypeError:
  WebAssembly.Module.imports unable to produce import descriptors for the
  given module". Exporting such a table makes `WebAssembly.Module.exports()`
  throw the matching error. Tables of funcref and externref reflect, with a
  `type` member. The JS API requires one descriptor per import or export.
- **Steps:** open `repro.html` from the attached `repro/` directory (any
  static server), or run `jsc probe.js`. It prints each module's result
  and `reproduced` or `not-reproduced`. Minimal case:

  ```js
  const bytes = new Uint8Array([0x00,0x61,0x73,0x6d,0x01,0x00,0x00,0x00,
    0x02,0x0b,0x01,0x03,0x65,0x6e,0x76,0x01,0x78,0x01,0x6e,0x00,0x01]);
  // (module (import "env" "x" (table 1 anyref)))
  WebAssembly.Module.imports(new WebAssembly.Module(bytes));
  ```

- **Expected:** `[{module: "env", name: "x", kind: "table", ...}]`.
- **Actual:** TypeError.
- **Versions:** reproduces on macOS 27.2.1's system JavaScriptCore
  22625.2.8.11.9 (the Safari 27.2 framework) and Playwright WebKit 26.5
  (`webkit-2311`, `webkit-2336`). Does not reproduce on Playwright WebKit
  26.6 (`webkit-2359`) or 27.2 (`webkit-2388`), or on macOS 27.3's system
  JavaScriptCore 22626.1.17.11.6 (Safari 27.3). Safari 27.3 has the change,
  so a report is likely unnecessary unless an older supported release
  receives no fix.

## Removal criteria

The exit condition is that Safari's system JavaScriptCore stops throwing:
`jsc probe.js` with the system shell, and `repro.html` in Safari, report
`not-reproduced` on every Safari and iOS Safari release Kandelo supports.
Record that as a `safari` observation with `reproduced = false` and set the
status to `fixed-upstream`.

Then the registry in `host/src/program/wasm-module-reflection.ts` has no recorded
reason to exist: `wasmModuleImports` and `wasmModuleExports` can call the
native API directly, and the `registerDecodedWasmModuleReflection` calls at the
tagged sites can go. The registry also gives every engine the same
descriptor order from the same parser; keeping it for that reason is the
maintainer's decision, and if kept, its comments must give that reason and
drop this tag.
