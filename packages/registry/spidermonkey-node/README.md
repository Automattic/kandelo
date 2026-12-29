# Upstream Node.js on SpiderMonkey

This port builds pinned Node.js 26.13.0 with SpiderMonkey 153.7 ESR through Node's
original configure/GYP build, startup, Environment, loaders and native policy.
The default runtime is installed as `/usr/bin/spidermonkey-node`;
`/usr/bin/node` is a relative symlink. Bundled npm remains upstream.
See the [package security notes](SECURITY.md) for the OpenSSL secure-heap limitation.

## Source and package ownership

`node-core-source` declares the upstream archive URL and SHA-256. The normal
resolver downloads/verifies it; recipes stage private copies below their work
roots. No upstream Node checkout or generated execution reports are vendored.

- `spidermonkey-core`: the standalone engine and reviewed engine patches.
- `bridge/`: the engine adapter, Node compatibility policy, source preparation
  tools, and native lifetime interfaces. The diagnostic policy header defines
  message text, category, and argument count in standard C++. The SpiderMonkey
  adapter maps native report categories and converts actual diagnostic values
  before reporting them.
- This package: Node's original build, target/engine patches, provider setup and
  the approved native Amaro/Undici bindings.
- `node-browser-bundle`: installed names, unchanged npm and lazy archive.
- `node-native-lifetime-tests`: maintained native GC/callback/cleanup controls.

Dependencies use the pinned isolated Node builds. See [maintenance](MAINTENANCE.md)
for source boundaries, dependency owners and upgrade procedure. Native Amaro and
Undici are temporary alternatives to their upstream Wasm helpers; migrate back
once general guest Wasm support has been designed and qualified.

The JITless Node embedding supplies the typed-array constructor's RangeError
text for rejected primitive lengths. SpiderMonkey performs index conversion and
enforces the target byte limit. Node's diagnostic includes the original value,
including whitespace in a numeric string.

## Build and test

The adapter builds against the shared SpiderMonkey package. Node's compiler
sees the bridge interface and the portable SDK headers. The private Node
sysroot carries the SpiderMonkey archives for linking.

Run through `scripts/dev-shell.sh`. A focused package/image build is:

```sh
./run.sh partial shell node-browser-bundle
```

The normal canonical build is `./run.sh local-build`. This recipe builds one
complete standard `node.wasm`, installed as `spidermonkey-node` with the `node`
symlink. Experimental QUIC/DTLS are not enabled in this standard build; their
implementation and qualification remain required later compatibility work.
There is no automatic second executable or user profile selector.

The Inspector-disabled build registers its empty Inspector binding initializer
with the native callback signature. The upstream built-in inventory can
load the internal Inspector helper through this path. Full Inspector
protocol support remains open.

Node realms expose lazy stacks on captured Error objects. The bridge removes
SpiderMonkey's inherited Error stack accessor during realm setup so upstream
serialization can omit a stack whose formatter throws.

Node realms materialize backing buffers for fixed-length typed arrays larger
than 64 bytes, matching the pinned native Node release. Passing
`--js-immutable-arraybuffer` enables the immutable ArrayBuffer operations in
Node realms. The option is off by default.

Six of Node's bundled libraries are built by their own packages from the
same Node source and GYP targets: [`node-openssl`](../node-openssl/README.md),
[`node-icu`](../node-icu/README.md), [`node-cares`](../node-cares/README.md),
[`node-brotli`](../node-brotli/README.md), [`node-nghttp2`](../node-nghttp2/README.md)
and [`node-simdjson`](../node-simdjson/README.md).
Node links them through its `--shared-*` and `--with-intl=system-icu`
options, so about 1,700 of their compile units, plus ICU's host data tools,
stay cached when the engine or bridge changes. As in Linux distribution
builds, `process.config` reports them as shared, and Node's tests take their shared-OpenSSL branches. SQLite,
Ada, zstd and zlib stay inside this recipe: Node's options for sharing them
would skip upstream tests, stop tracking zstd memory, or change
`process.versions.zlib` (Node's bundled header adds a commit suffix that
`zlibVersion()` lacks).

Node's bundled OpenSSL uses `no-secure-memory`, like the
[standalone OpenSSL package](../openssl/README.md#no-secure-heap). WebAssembly
linear memory cannot enforce the secure heap's guard pages. Node reports the
secure heap as unavailable and still builds its OpenSSL crypto and TLS provider.
With `--secure-heap`, Node reports initialization failure on stderr. The
`total` in `crypto.secureHeapUsed()` reflects the requested capacity while
`used` remains zero after key generation.
The engine link uses Kandelo's opt-in `mprotect()` library for buffer commits.
Requests to restrict memory access return `ENOTSUP`.

Node's embedded llhttp static target uses hidden symbol visibility. Its native
parser remains unchanged and uses Node's original callback settings. The
separate standalone Wasm embedding helpers are not executable exports: exporting
them would require host callbacks that Node's native parser does not use.
`Date::ValueOf` reads SpiderMonkey's internal date slot through the bridge,
using the same pinned private `DateObject` interface as serialization; it never
calls an overridable JavaScript method. Check that interface on engine upgrades.

On Kandelo WebAssembly, the public `NODE_MODULE`, `NODE_MODULE_CONTEXT_AWARE` and `NODE_MODULE_INIT` macros register a callback with the loader's declared signature and forward arguments according to the addon initializer's type. An initializer may take any leading part of the arguments, as Node documents, and one with the exact signature is registered directly. Build the addon with the matching Kandelo SDK and this package's Node header.

Node's headers declare every N-API function in the `napi` Wasm import module, so an addon built with them imports `napi.*`, not `env.*`. The `node` executable is linked with `-Wl,--kandelo-provide-import-module=napi`, which records `napi` in its dynamic symbol index; the loader binds an addon's `napi.*` imports only from a loaded module that declares it. See [side module mapping version 2](../../../docs/program-extensions.md#side-module-mapping-version-2).

Addons written before Node-API use V8's C++ interface, which the bridge declares over SpiderMonkey. It covers what Node's own legacy addon tests use, including `v8::Persistent`, `String::Utf8Value`, `Context::Enter` and `Exit`, and `cppgc/heap.h`.

Moving an isolate between threads is a limitation Kandelo currently accepts. V8 lets a thread hand its isolate to another with `v8::Unlocker`; a SpiderMonkey context stays with the thread that made it. The bridge does not declare `v8::Unlocker`, so an addon that needs it fails to compile instead of failing while it runs. Node's own `test/addons/new-isolate-addon` is one: its two tests fail.

Some of these addons cast a one-argument callback to `uv_after_work_cb`, which takes two. Native systems ignore the extra argument, and a WebAssembly call through the wrong type traps, so libuv is built to drop arguments a callback does not take ([`extra-arguments`](../../../docs/sdk-workarounds.md#extra-arguments)). A callback that expects more arguments than libuv passes, or other types, still stops the program.

One difference remains for such addons. An object from `cppgc::MakeGarbageCollected` that is never wrapped with `node::SetCppgcReference` keeps its memory until its isolate ends, because SpiderMonkey cannot scan a WebAssembly stack for pointers to it.

Private field reads keep SpiderMonkey's receiver checks. The Node realm error
reporter uses the declared field name to format invalid receiver errors.

[Maintained npm regressions](../node-browser-bundle/test/README.md) run offline
and controlled-registry installation, lifecycle execution, CJS/ESM package use,
lockfiles, cache-only installation, executable links and process/thread/session
retirement separately on Node, Chromium, Firefox and WebKit. They also verify
both installed command names and the real symlink. Native lifetime controls are
owned by [node-native-lifetime-tests](../node-native-lifetime-tests/README.md).

## Current scope

The last qualified first iteration passed separate four-host CLI55, original
path/filesystem/timers11, CJS7, ESM9, VM18, controlled HTTP/HTTPS Fetch8, native
lifetime20, parser lifetime5, Worker retirement1 and npm10 cases per host.
Normal-app JS/default TypeScript, REPL/await, Fetch and npm checks passed on all
three browser engines. Exact artifacts and full receipts remain in the preserved
local shipping checkpoint; these are bounded results, not module conformance.

The broader Node consolidation is not a qualified suite. Prior results are not
results for this source update. Historical research, probes and reports remain
preserved locally. The older frontend is absent from the port.

All 19 core families remain required and unfinished. The B6 complete catalog and
roadmap review still gates later activation. `process.memoryUsage.rss()` and
`process.memoryUsage().rss` both call `uv_resident_set_memory`. That reads the
calling process's `VmRSS` line. A live ordinary process reports `VmRSS: 0 kB`,
so both return 0. That zero is no resident guest frames, not the linear
reservation. A grouped launch can return the page-table measurement in bytes.
The literal `unavailable` still makes `uv_resident_set_memory` return
`UV_ENOSYS`. Peak RSS stays on `uv_getrusage` and is not this value. On the
previous kernel, partial shell image
`a980339211bb40375fc5d7e8cd52da7e77dc917e0e4ec60b3dc5fa8623b15027`
(733128 bytes) and kernel
`e34e630ecb28f7fff27f4c411c9852ef1e51ae3046c4ef8bc03d3e3afee1fe80`
(3759278 bytes), ordinary installed Node 26.13.0 read `VmRSS: unavailable`
and both RSS APIs returned `UV_ENOSYS` for `uv_resident_set_memory`. A grouped
process returned 94502912 bytes from both `process.memoryUsage.rss()` and
`process.memoryUsage().rss`, matching `VmRSS: 92288 kB`. `process.resourceUsage()`
stayed `UV_ENOSYS` for `uv_getrusage`. That grouped process imported TypeScript
through native Amaro and fetched `undici-ok` through native Undici. Unchanged
upstream `parallel/test-stream-readable-to-web` passed through `tools/test.py`
with `--timeout=40` (`ARCH_GUESS=arm`, release scale 3). Inspector, native addons, diagnostic reports, startup heap snapshots and
general guest Wasm retain their agreed follow-up work. Public browser networking
uses Kandelo's existing Internet bridge; controlled guest TLS has separate
coverage. Native Safari and broad upstream core/POSIX suites remain unrun.
Existing saved computer filesystems are not automatically migrated.
