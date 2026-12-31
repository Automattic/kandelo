import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { NodeComputer } from "../../../../host/src/owner/node/computer";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";

const __dirname = dirname(fileURLToPath(import.meta.url));
const packageBuild = join(__dirname, "../bin/node.wasm");
const nodeWasm =
  tryResolveBinary("programs/spidermonkey-node/spidermonkey-node.wasm") ??
  (existsSync(packageBuild) ? packageBuild : null);
const nodeVersion = readFileSync(join(__dirname, "../../node-core-source/package.toml"), "utf8")
  .match(/^version = "([^"]+)"/m)![1];

const DEFAULT_TIMEOUT = process.env.CI ? 120_000 : 20_000;
const DEFAULT_TEST_TIMEOUT = DEFAULT_TIMEOUT + 30_000;
const LONG_TIMEOUT = process.env.CI ? 180_000 : 30_000;
const LONG_TEST_TIMEOUT = LONG_TIMEOUT + 60_000;
const CI_PROGRESS_INTERVAL = 15_000;

function loadWasm(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

async function runNode(
  source: string,
  timeout = DEFAULT_TIMEOUT,
  nodeOptions: string[] = [],
) {
  const label =
    expect.getState().currentTestName ?? "spidermonkey node program";
  return withCiProgress(
    label,
    runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", ...nodeOptions, "-e", source],
      timeout,
    }),
  );
}

async function withCiProgress<T>(label: string, promise: Promise<T>): Promise<T> {
  if (!process.env.CI) {
    return promise;
  }

  const start = Date.now();
  const elapsedSeconds = () => Math.round((Date.now() - start) / 1000);
  console.info(`[spidermonkey-node] ${label} started`);
  const interval = setInterval(() => {
    console.info(
      `[spidermonkey-node] ${label} still running after ${elapsedSeconds()}s`,
    );
  }, CI_PROGRESS_INTERVAL);

  try {
    return await promise;
  } finally {
    clearInterval(interval);
    console.info(
      `[spidermonkey-node] ${label} finished after ${elapsedSeconds()}s`,
    );
  }
}

describe.skipIf(!nodeWasm)("SpiderMonkey Node compatibility runtime", () => {
  it("evaluates Node-style -e scripts with process and console globals", async () => {
    const result = await runNode(
      "console.log('hello', process.arch, process.platform, process.version)",
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe(`hello wasm32 kandelo v${nodeVersion}`);
  }, DEFAULT_TEST_TIMEOUT);

  it("prints the Node compatibility version", async () => {
    const result = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", "--version"],
    });

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe(`v${nodeVersion}`);
  }, DEFAULT_TEST_TIMEOUT);

  // Diagnostic reports are not available here, so report triggers are
  // refused at startup. Node validates --report-on-process-timeout against
  // --process-timeout first, and a misused flag gets Node's own error:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-process-timeout-options.js#L42-L48
  it("validates --report-on-process-timeout before refusing the report", async () => {
    const deferred = "Node.js diagnostic report triggers are deferred in this runtime";
    const run = (...options: string[]) =>
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", ...options, "-e", ""],
      });

    const misused = await run("--report-on-process-timeout");
    expect(misused.exitCode).toBe(9);
    expect(misused.stderr.trim()).toMatch(
      /: --report-on-process-timeout must be used with --process-timeout$/,
    );
    expect(misused.stderr).not.toContain(deferred);

    const valid = await run("--process-timeout=1s", "--report-on-process-timeout");
    expect(valid.exitCode).toBe(9);
    expect(valid.stderr.trim()).toMatch(new RegExp(`: ${deferred}$`));

    const fatal = await run("--report-on-fatalerror");
    expect(fatal.exitCode).toBe(9);
    expect(fatal.stderr.trim()).toMatch(new RegExp(`: ${deferred}$`));
  }, DEFAULT_TEST_TIMEOUT);

  // SpiderMonkey cannot serialize a startup heap, so building a snapshot is
  // refused before the script runs. Node still reports a missing entry point
  // first: https://github.com/nodejs/node/blob/v26.13.0/src/node.cc#L1710-L1720
  it("refuses --build-snapshot at startup", async () => {
    const run = (...args: string[]) =>
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", "--build-snapshot", ...args],
      });

    const misused = await run();
    expect(misused.exitCode).toBe(9);
    expect(misused.stderr).toContain(
      "--build-snapshot must be used with an entry point script.",
    );

    const valid = await run("/entry.js");
    expect(valid.exitCode).toBe(9);
    expect(valid.stdout).toBe("");
    expect(valid.stderr).toBe(
      "node: --build-snapshot is not available: startup snapshots are deferred in this runtime\n",
    );
  }, DEFAULT_TEST_TIMEOUT);

  it("carries the complete fork instrumentation required by package policy", async () => {
    const exportNames = new Set(
      WebAssembly.Module.exports(await WebAssembly.compile(loadWasm(nodeWasm!))).map((entry) => entry.name),
    );

    expect(exportNames.has("kandelo_fork_state")).toBe(true);
  });

  it("provides Buffer, path, util, assert, and node: builtins", async () => {
    const result = await runNode(
      [
        "const assert = require('node:assert')",
        "const path = require('path')",
        "const util = require('util')",
        "const b = Buffer.from('hello')",
        "assert.strictEqual(Buffer.isBuffer(b), true)",
        "assert.strictEqual(b.toString('hex'), '68656c6c6f')",
        "assert.strictEqual(path.join('/usr', 'bin', 'node'), '/usr/bin/node')",
        "console.log(util.format('%s:%d', path.basename('/usr/bin/node'), b.length))",
      ].join(";"),
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("node:5");
  }, DEFAULT_TEST_TIMEOUT);

  // Kandelo's counterpart to the long-linked-list case in Node's
  // test/parallel/test-util-inspect.js:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-util-inspect.js#L2092-L2109
  // Node asserts 500 < depth < 10,000, a ceiling sized to V8's native
  // stack. JIT-less SpiderMonkey keeps interpreter frames on its own heap
  // stack and reaches about 16,400 levels, so the upstream test fails its
  // ceiling; that failure is an accepted platform difference. This test
  // keeps the behavior the upstream test protects (inspection is cut short
  // instead of throwing) and replaces the ceiling with a floor: the guest
  // must recurse at least as deep as V8's ceiling allows, so a smaller
  // engine frame budget fails here.
  it("inspects a 100k linked list at least 10,000 levels deep without throwing", async () => {
    const result = await runNode(
      [
        "const util = require('util')",
        "const list = {}",
        "let head = list",
        "for (let i = 0; i < 100000; i++) head = head.next = {}",
        "const text = util.inspect(list, { depth: Infinity })",
        "console.log(JSON.stringify({",
        "  depth: text.match(/next/g).length,",
        "  interrupted: text.includes('[Object: Inspection interrupted prematurely. Maximum call stack size exceeded.]'),",
        "}))",
      ].join("\n"),
      LONG_TIMEOUT,
    );

    expect(result.exitCode).toBe(0);
    const { depth, interrupted } = JSON.parse(result.stdout.trim());
    expect(interrupted).toBe(true);
    expect(depth).toBeGreaterThanOrEqual(10_000);
  }, LONG_TEST_TIMEOUT);

  it("resolves events.once for streams that replay cached events from on()", async () => {
    const result = await runNode(
      [
        "const { EventEmitter, once } = require('events')",
        "class ReplayEmitter extends EventEmitter {",
        "  constructor() { super(); this._seen = new Map() }",
        "  on(event, handler) {",
        "    if (this._seen.has(event)) return handler(...this._seen.get(event))",
        "    return super.on(event, handler)",
        "  }",
        "  emit(event, ...args) { this._seen.set(event, args); return super.emit(event, ...args) }",
        "}",
        "const emitter = new ReplayEmitter()",
        "emitter.emit('integrity', 'sha512-test')",
        "once(emitter, 'integrity').then(([value]) => console.log(value))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("sha512-test");
  }, DEFAULT_TEST_TIMEOUT);

  it("maps EMFILE to Node's canonical errno code for graceful-fs retry queues", async () => {
    const result = await runNode(
      [
        "const fs = require('fs')",
        "fs.writeFileSync('/tmp/emfile-target', 'x')",
        "const fds = []",
        "let code = 'missing'",
        "try {",
        "  for (let i = 0; i < 8192; i++) fds.push(fs.openSync('/tmp/emfile-target', 'r'))",
        "} catch (err) {",
        "  code = err.code",
        "} finally {",
        "  for (const fd of fds) fs.closeSync(fd)",
        "}",
        "console.log(code)",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("EMFILE");
  }, DEFAULT_TEST_TIMEOUT);

  it("supports Node fs sync and promise APIs", async () => {
    const result = await runNode(
      [
        "const fs = require('fs')",
        "const fsp = require('node:fs/promises')",
        "fs.mkdirSync('/tmp/sm-node-test', { recursive: true })",
        "fs.writeFileSync('/tmp/sm-node-test/file.txt', 'hello fs')",
        "fs.appendFileSync('/tmp/sm-node-test/file.txt', '!')",
        "fsp.readFile('/tmp/sm-node-test/file.txt', 'utf8').then((s) => {",
        "  console.log(s, fs.statSync('/tmp/sm-node-test/file.txt').isFile())",
        "  return fsp.open('/tmp/sm-node-test/file.txt', 'r')",
        "}).then((fh) => {",
        "  const buf = Buffer.alloc(5)",
        "  return fh.read(buf, 0, buf.length, 0).then(({ bytesRead, buffer }) =>",
        "    fh.chmod(0o755).then(() => fh.close()).then(() => console.log(bytesRead, buffer.toString())))",
        "}).then(() => new Promise((resolve, reject) => {",
        "  fs.chmod('/tmp/sm-node-test/file.txt', 0o644, (err) => err ? reject(err) : resolve())",
        "})).then(() => {",
        "  fs.rmSync('/tmp/sm-node-test', { recursive: true, force: true })",
        "  console.log(fs.existsSync('/tmp/sm-node-test'))",
        "})",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual([
      "hello fs! true",
      "5 hello",
      "false",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 gives every context its own console object, so script in a vm
  // context can call console methods. Without an inspector they report
  // nothing. Node's upstream test logs from a vm context:
  // https://github.com/nodejs/node/blob/v26.13.0/test/sequential/test-vm-break-on-sigint.js
  // The expected shape and errors are those V8 reports for the same program.
  it("gives a vm context V8's console object", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "console.log(JSON.stringify(vm.runInNewContext(`(() => {",
        "  const err = (f) => { try { f(); return 'no throw' } catch (e) { return e.name + ': ' + e.message } }",
        "  const global = Object.getOwnPropertyDescriptor(globalThis, 'console')",
        "  const tag = Object.getOwnPropertyDescriptor(console, Symbol.toStringTag)",
        "  const task = console.createTask('task')",
        "  return [",
        "    [global.writable, global.enumerable, global.configurable],",
        "    Reflect.ownKeys(console).map(String).join(),",
        "    [tag.value, tag.writable, tag.enumerable, tag.configurable],",
        "    Reflect.ownKeys(Object.getPrototypeOf(console)).length,",
        "    [console.log(1), console.assert(false), String(console.log), 'prototype' in console.log, console.context.length],",
        "    Reflect.ownKeys(console.context('n')).join(),",
        "    [task.run === console.createTask('other').run, task.run(function () { return arguments.length })],",
        "    [err(() => console.createTask('')), err(() => task.run(1)), err(() => task.run.call({}, () => 1)), err(() => new console.log())],",
        "  ]",
        "})()`)))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([
      [true, false, true],
      "debug,error,info,log,warn,dir,dirxml,table,trace,group,groupCollapsed,groupEnd,clear,count,countReset,assert,profile,profileEnd,time,timeLog,timeEnd,timeStamp,context,createTask,Symbol(Symbol.toStringTag)",
      ["console", false, false, true],
      0,
      [null, null, "function log() { [native code] }", false, 1],
      "dir,dirXml,table,groupEnd,clear,count,countReset,profile,profileEnd,debug,error,info,log,warn,trace,group,groupCollapsed,assert,time,timeLog,timeEnd,timeStamp",
      [true, 0],
      [
        "Error: First argument must be a non-empty string.",
        "Error: First argument must be a function.",
        "Error: 'run' called with illegal receiver.",
        "TypeError: console.log is not a constructor",
      ],
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 defines no InternalError global, and Node's tests compare a vm
  // context's own names with V8's intrinsics:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-global-property-enumerator.js
  // A stack overflow, which SpiderMonkey raises as an InternalError, still
  // reaches script as V8's RangeError.
  it("leaves SpiderMonkey's InternalError off every global", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const inner = vm.runInNewContext(\"[typeof InternalError, Object.getOwnPropertyNames(globalThis).includes('InternalError')]\")",
        "const recurse = () => recurse()",
        "let overflow; try { recurse() } catch (e) { overflow = [e.constructor === RangeError, e.message] }",
        "console.log(JSON.stringify([typeof InternalError, 'InternalError' in globalThis, inner, overflow]))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([
      "undefined",
      false,
      ["undefined", false],
      [true, "Maximum call stack size exceeded"],
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 removed Atomics.wake, the pre-ES2019 name of Atomics.notify, and
  // Node's test checks that it is gone:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-atomics-wake.js
  it("leaves the legacy Atomics.wake off every global", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const inner = vm.runInNewContext(\"[typeof Atomics.wake, typeof Atomics.notify]\")",
        "console.log(JSON.stringify([typeof Atomics.wake, Object.hasOwn(Atomics, 'wake'), typeof Atomics.notify, inner]))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([
      "undefined",
      false,
      "function",
      ["undefined", "function"],
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 accepts any signed 32-bit line and column offset and reports positions
  // in 32-bit arithmetic. Node's upstream test compiles at both limits:
  // https://github.com/nodejs/node/blob/v26.13.0/test/es-module/test-vm-compile-function-lineoffset.js
  // The expected positions are those V8 reports for the same calls: a
  // position below 1 is null from getLineNumber and getColumnNumber, and
  // toString leaves out only a zero line or column.
  it("maps signed compilation offsets to V8's reported positions", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const report = (label, run) => {",
        "  Error.prepareStackTrace = (e, frames) => frames.filter((f) => f.getFileName() === label)",
        "    .map((f) => [f.getLineNumber(), f.getColumnNumber(), String(f)])",
        "  try { run(label) } catch (e) { console.log(JSON.stringify([label, ...e.stack])) }",
        "}",
        "const fn = (lineOffset, columnOffset) => (filename) =>",
        "  vm.compileFunction('throw new Error()', [], { filename, lineOffset, columnOffset })()",
        "report('negative-line', fn(-2, 0))",
        "report('negative-column', fn(0, -2))",
        "report('zero-column', fn(0, -7))",
        "report('minimum', fn(-2147483648, -2147483648))",
        "report('maximum', fn(2147483647, 2147483647))",
        "report('script', (filename) => new vm.Script('\\n  throw new Error()', { filename, lineOffset: -2 }).runInThisContext())",
        "Error.prepareStackTrace = undefined",
        "try { vm.compileFunction('const = 1', [], { filename: 'syntax.js', lineOffset: -2 }) }",
        "catch (e) { console.log(JSON.stringify(e.stack.split('\\n')[0])) }",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n").map((line) => JSON.parse(line))).toEqual([
      ["negative-line", [null, 7, "negative-line:-1:7"]],
      ["negative-column", [1, 5, "negative-column:1:5"]],
      ["zero-column", [1, null, "zero-column:1"]],
      ["minimum", [null, null, "minimum:-2147483647:-2147483641"]],
      ["maximum", [null, null, "maximum:-2147483648:-2147483642"]],
      ["script", [null, 9, "script"]],
      "syntax.js:-1",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8's CallSite reports where each frame's function starts, and an explicit
  // class constructor starts at its constructor member. Node's source-mapped
  // stack traces name frames through these methods:
  // https://github.com/nodejs/node/blob/v26.13.0/lib/internal/source_map/prepare_stack_trace.js#L105-L109
  // The program also covers a quoted constructor member, comments between
  // the member and its parameters, a class named `constructor` and a
  // synthesized constructor, which V8 places at the class. The expected
  // positions are those V8 reports for the same program; the cached script
  // must report the same positions as the fresh one.
  it("reports enclosing function positions on CallSites as V8 does", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const filename = 'enclosing.js'",
        "const source = ['function ordinary', '() { return capture() }', 'class Explicit {', '  /*\ud83d\ude00*/ constructor', '  () { this.frames = capture() }', '}', 'async function resumed', '() { return await leaf() }', 'async function leaf() { await 0; return capture() }', 'class Quoted { x = \"//\"; \\'constructor\\' /* ( */ () { this.frames = capture() } }', 'class Commented { static y = 1; constructor // ) note', '  /* */ () { this.frames = capture() } }', 'class constructor { method() { return capture() } }', 'class Derived extends Explicit {}', 'Promise.all([ordinary(), new Explicit().frames, resumed(), new Quoted().frames, new Commented().frames, new constructor().method(), new Derived().frames])'].join('\\r\\n')",
        "function capture() { const error = {}; Error.captureStackTrace(error, capture); return error.stack }",
        "Error.prepareStackTrace = (error, frames) => frames.filter((f) => f.getFileName() === filename).map((f) => [f.getFunctionName(), f.getEnclosingLineNumber(), f.getEnclosingColumnNumber(), f.isConstructor()])",
        "const options = { filename, lineOffset: 11, columnOffset: 4 }",
        "const fresh = new vm.Script(source, options)",
        "const cached = new vm.Script(source, { ...options, cachedData: fresh.createCachedData() })",
        "fresh.runInContext(vm.createContext({ capture })).then((frames) => { console.log(JSON.stringify(frames)); return cached.runInContext(vm.createContext({ capture })) }).then((frames) => console.log(JSON.stringify([cached.cachedDataRejected, frames])))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    const frames = [
      [["ordinary", 12, 5, false], [null, 12, 5, false]],
      [["Explicit", 15, 10, true], [null, 12, 5, false]],
      [["leaf", 20, 1, false], ["resumed", 18, 1, false]],
      [["Quoted", 21, 26, true], [null, 12, 5, false]],
      [["Commented", 22, 33, true], [null, 12, 5, false]],
      [["method", 24, 21, false], [null, 12, 5, false]],
      [["Explicit", 15, 10, true], ["Derived", 25, 1, true], [null, 12, 5, false]],
    ];
    expect(result.stdout.trim().split("\n").map((line) => JSON.parse(line))).toEqual([
      frames,
      [false, frames],
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Packages such as depd, which Express loads, ask a CallSite for its
  // receiver and for what compiled it. The expected values are those host Node
  // 26.5 prints for the same program.
  it("describes the code of each frame on CallSites as V8 does", async () => {
    const source = String.raw`const name = (v) => v === globalThis ? 'global' : typeof v === 'function' ? 'function ' + v.name : v === null || typeof v !== 'object' ? String(v) : v.constructor.name;
globalThis.site = (n = 1) => { const p = Error.prepareStackTrace; Error.prepareStackTrace = (e, s) => s; const s = new Error().stack[n]; Error.prepareStackTrace = p; return s; };
globalThis.show = (s) => console.log(String(s), '|', name(s.getThis()), '|', name(s.getFunction()), '|', s.isToplevel(), s.isEval(), s.isNative(), '|', s.getFileName(), '|', s.getEvalOrigin());
function sloppy() { show(site()); } sloppy(); sloppy.call(5);
function strict() { 'use strict'; show(site()); } strict.call({});
const o = { m() { show(site()); } }; o.m();
class C { constructor() { show(site()); } } new C();
eval('show(site())'); (0, eval)('show(site())');
(function f() { eval('(() => show(site()))()'); eval('(function q() { show(site()); })()'); eval('eval("show(site())")'); })();
o.k = function () { eval('show(site())'); }; o.k();
new Function('show(site())')(); new Function('a', 'return function r() { show(site()); }')()();
eval('show(site())\n//# sourceURL=webpack://x/y.js');`;
    const result = await runNode(
      `require('node:vm').runInThisContext(${JSON.stringify(source)}, { filename: '/app.js' })`,
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual([
      "sloppy (/app.js:4:26) | global | function sloppy | true false false | /app.js | undefined",
      "Number.sloppy (/app.js:4:26) | Number | function sloppy | false false false | /app.js | undefined",
      "Object.strict (/app.js:5:40) | undefined | undefined | false false false | /app.js | undefined",
      "Object.m (/app.js:6:24) | Object | function m | false false false | /app.js | undefined",
      "new C (/app.js:7:32) | undefined | undefined | false false false | /app.js | undefined",
      "eval (eval at <anonymous> (/app.js:8:1), <anonymous>:1:6) | global | undefined | true true false | undefined | eval at <anonymous> (/app.js:8:1)",
      "eval (eval at <anonymous> (/app.js:8:32), <anonymous>:1:6) | global | undefined | true true false | undefined | eval at <anonymous> (/app.js:8:32)",
      "eval (eval at f (/app.js:9:17), <anonymous>:1:13) | global | function  | true true false | undefined | eval at f (/app.js:9:17)",
      "q (eval at f (/app.js:9:49), <anonymous>:1:22) | global | function q | true true false | undefined | eval at f (/app.js:9:49)",
      "eval (eval at <anonymous> (eval at f (/app.js:9:93)), <anonymous>:1:6) | global | undefined | true true false | undefined | eval at <anonymous> (eval at f (/app.js:9:93))",
      "eval (eval at o.k (/app.js:10:21), <anonymous>:1:6) | global | undefined | true true false | undefined | eval at o.k (/app.js:10:21)",
      "eval (eval at <anonymous> (/app.js:11:1), <anonymous>:3:6) | global | function anonymous | true true false | undefined | eval at <anonymous> (/app.js:11:1)",
      "r (eval at <anonymous> (/app.js:11:33), <anonymous>:3:28) | global | function r | true true false | undefined | eval at <anonymous> (/app.js:11:33)",
      "eval (webpack://x/y.js:1:6) | global | undefined | true true false | undefined | webpack://x/y.js",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Stack traces name a function without a name of its own after what it is
  // assigned to. The expected names are those host Node 26.5 prints for the
  // same program.
  it("names functions after their assignment as V8 does", async () => {
    const source = String.raw`const names = [];
const name = () => { const p = Error.prepareStackTrace; Error.prepareStackTrace = (e, s) => s[1].getFunctionName(); names.push(new Error().stack); Error.prepareStackTrace = p; };
function Router() { this.use = function () { name(); }; const local = {}; local.f = function () { name(); }; this.use(); local.f(); }
function lower() { this.use = function () { name(); }; this.use(); }
Router.prototype.handle = function () { name(); }; Router.create = function () { name(); };
new Router().handle(); new lower(); Router.create();
const key = 'k', o = { a: {} };
o['x-y'] = function () { name(); }; o['x-y'](); o[key] = function () { name(); }; o.k(); o.a.b = () => { name(); }; o.a.b();
o.async = async function () { await null; name(); };
[1].forEach(function () { name(); }); (function () { name(); })();
o.async().then(() => console.log(names.map(String).join('\n')));`;
    const result = await runNode(
      `require('node:vm').runInThisContext(${JSON.stringify(source)}, { filename: '/app.js' })`,
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual([
      "Router.use",
      "Router.local.f",
      "Router.handle",
      "use",
      "Router.create",
      "o.x-y",
      "o.<computed>",
      "o.a.b",
      "null",
      "null",
      "o.async",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // The engine places these at the operand it evaluated last unless the bridge
  // asks for the operation's own position. Host Node 24 prints the expected
  // values.
  it("places property reads, calls and throws at their own operation", async () => {
    const cases = [
      ["o[key()].a.b", "1:12"],
      ["o[key()][key()].b", "1:17"],
      ["o?.k.a.b", "1:7"],
      ["o?.k[key()].b", "1:12"],
      ["o[key()].a[key()]", "1:11"],
      ["o['mark']()", "1:10"],
      ["o?.mark()", "1:4"],
      ["mark?.()", "1:7"],
      ["(mark)()", "1:7"],
      ["[1, mark(key())][1]", "1:5"],
      ["o.mark(key())", "1:3"],
    ];
    const result = await runNode(`
      const place = (stack) => /app\\.js:(\\d+:\\d+)/.exec(stack)[1];
      globalThis.key = () => 'k';
      globalThis.mark = function mark() { return new Error('x').stack; };
      globalThis.o = { k: {}, mark };
      const run = (source) => require('node:vm').runInThisContext(source, { filename: 'app.js' });
      for (const source of ${JSON.stringify(cases.map(([source]) => source))}) {
        try { console.log(place(run(source))); } catch (error) { console.log(place(error.stack)); }
      }
      run("const make = () => new Error('x');\\nthrow (\\n  make());");
    `);

    expect(result.stdout.trim().split("\n")).toEqual(cases.map(([, position]) => position));
    // Node prints the line of the throw, not that of the error it throws.
    expect(result.stderr.trim().split("\n").slice(0, 3)).toEqual(["app.js:2", "throw (", "^"]);
    expect(result.exitCode).toBe(1);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 places an async caller at its `await`, wherever the operand ended. The
  // expected frames are those host Node 26.5 prints for the same program.
  it("places awaiting callers at their await expression", async () => {
    const source = String.raw`const o = { async leaf() { await 0; return new Error('x').stack; } };
async function direct() { return await o.leaf(1); }
async function nested() { return [1, (await
  o.leaf(await 2))][1]; }
Promise.all([direct(), nested()]).then((s) => console.log(s.map((t) => t.split('\n')[2].trim()).join('\n')));`;
    const result = await runNode(
      `require('node:vm').runInThisContext(${JSON.stringify(source)}, { filename: '/app.js' })`,
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual([
      "at async direct (/app.js:2:34)",
      "at async nested (/app.js:3:39)",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // A resumed async function has real callers too: the code that runs the
  // promise jobs. V8 lists them before the functions that await it, as the
  // snapshot of async_error_nexttick_main.js has it. Host Node 26.5 prints the
  // expected values:
  // https://github.com/nodejs/node/blob/v26.13.0/test/fixtures/errors/async_error_nexttick_main.snapshot
  it("lists the real callers of a resumed async function before its awaiting callers", async () => {
    const result = await runNode(`
      const show = (label, stack) => console.log(label + ":" + stack.split("\\n").slice(1).map((line) => line.trim().replace(/ \\(.*/, "")).join("|"));
      async function leaf() { await 0; show("await", new Error("x").stack); }
      async function caller() { await leaf(); }
      async function hidden() { await 0; const e = {}; Error.captureStackTrace(e, hidden); show("captured", e.stack); }
      async function outer() { await hidden(); }
      process.nextTick(() => {
        caller();
        outer();
        Promise.resolve().then(function callback() { show("then", new Error("x").stack); });
      });
    `);
    expect(result.stderr).toBe("");
    expect(result.stdout.trim().split("\n")).toEqual([
      "await:at leaf|at process.processTicksAndRejections|at async caller",
      "captured:at process.processTicksAndRejections|at async outer",
      "then:at callback|at process.processTicksAndRejections",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 captures a new Error's stack as Error.captureStackTrace(error, new.target)
  // would: frames through the newest new.target frame are left out, so Error
  // subclass constructors never appear, and no frames remain when new.target
  // is not running. Other constructors keep their frames. The expected frames
  // are those V8 reports for the same program.
  it("omits Error subclass constructor frames as V8 does", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const filename = 'subclass.js'",
        `const source = ${JSON.stringify([
          "class Field extends Error { status = 'ok' }",
          "class Default extends Error {}",
          "class Nested extends Field {}",
          "class Explicit extends TypeError { constructor(m) { super(m) } }",
          "class Holder { constructor() { this.error = new Error('held') } }",
          "class Derived extends Holder {}",
          "function Elsewhere() {}",
          "function Present() { return Reflect.construct(Error, ['present'], Present) }",
          "function make(kind) { switch (kind) { case 0: return new Field('a'); case 1: return new Default('b'); case 2: return new Nested('c'); case 3: return new Explicit('d'); case 4: return new Derived().error; case 5: return Reflect.construct(Error, ['absent'], Elsewhere); case 6: return Present(); case 7: return Error('call') } }",
          "[0, 1, 2, 3, 4, 5, 6, 7].map((kind) => make(kind).stack)",
        ].join("\n"))}`,
        "Error.prepareStackTrace = (error, frames) => frames.filter((f) => f.getFileName() === filename).map((f) => [f.getFunctionName(), f.getLineNumber(), f.isConstructor()])",
        "console.log(JSON.stringify(new vm.Script(source, { filename }).runInThisContext()))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    const caller = [["make", 9, false], [null, 10, false], [null, 10, false]];
    expect(JSON.parse(result.stdout.trim())).toEqual([
      caller,
      caller,
      caller,
      caller,
      [["Holder", 5, true], ["Derived", 6, true], ...caller],
      [],
      caller,
      caller,
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  it("prints an uncaught error whose stack getter throws as V8 does", async () => {
    // Node's fatal report reads error.stack through a JavaScript enhancer,
    // then prints the value and, with --trace-uncaught, the frames it was
    // thrown at (test-throw-error-with-getter-throw-traced).
    // V8 runs each message listener inside a TryCatch, so the getter's
    // failure must not stay pending and blank everything printed after it.
    const result = await withCiProgress(
      "reports a throw with a throwing stack getter",
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: [
          "node",
          "--trace-uncaught",
          "-e",
          "throw { get stack() { throw new Error('weird') } }",
        ],
        timeout: DEFAULT_TIMEOUT,
      }),
    );
    expect(result.exitCode).toBe(1);
    expect(result.stdout).toBe("");
    // Host Node 24.22.1 prints exactly these lines first.
    expect(result.stderr).toMatch(/^\[object Object\]\nThrown at:\n {4}at \[eval\]:1:1\n/);
  }, DEFAULT_TEST_TIMEOUT);

  it("removes or guards __proto__ with --disable-proto as Node does", async () => {
    // Node applies --disable-proto to each new context after leaving the
    // scope it initialized the context in, so it reads the global with no
    // context entered (test-disable-proto-delete, test-disable-proto-throw).
    const script = [
      "const vm = require('vm');",
      "const ctx = vm.createContext();",
      "const own = (o) => Object.hasOwn(o, '__proto__');",
      "const code = (f) => { try { f(); return 'none'; } catch (e) { return e.code; } };",
      "console.log(own(Object.prototype), own(vm.runInContext('Object.prototype', ctx)),",
      "  code(() => ({}).__proto__), code(() => vm.runInContext('({}).__proto__', ctx)));",
    ].join(" ");
    const run = (mode: string) =>
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", `--disable-proto=${mode}`, "-e", script],
        timeout: DEFAULT_TIMEOUT,
      });
    const removed = await withCiProgress("applies --disable-proto=delete", run("delete"));
    const guarded = await withCiProgress("applies --disable-proto=throw", run("throw"));
    for (const result of [removed, guarded]) {
      expect(result.stderr).toBe("");
      expect(result.exitCode).toBe(0);
    }
    expect(removed.stdout.trim()).toBe("false false none none");
    expect(guarded.stdout.trim()).toBe("true true ERR_PROTO_ACCESS ERR_PROTO_ACCESS");
  }, DEFAULT_TEST_TIMEOUT);

  // A vm timeout stops a module with an uncatchable error. V8 then returns
  // no result from Module::Evaluate, and Node turns that into
  // ERR_SCRIPT_EXECUTION_TIMEOUT. Node's upstream tests stop the module body
  // and a microtask drained after it:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-timeout-escape-promise-module.js
  // https://github.com/nodejs/node/blob/v26.13.0/test/sequential/test-vm-timeout-escape-promise-module-2.js
  // The timeout leaves time for the module body to finish first, so the
  // second module stops in the microtask drain on any engine. The expected
  // results are those Node reports for the same program.
  it("stops a vm module at its timeout as V8 does", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const hrtime = process.hrtime.bigint",
        "function loop() { const start = hrtime(); while ((hrtime() - start) / 1000000n < 2000n); throw new Error('escaped timeout') }",
        "const run = async (source) => {",
        "  const context = vm.createContext({ loop }, { microtaskMode: 'afterEvaluate' })",
        "  const module = new vm.SourceTextModule(source, { context })",
        "  await module.link(() => { throw new Error('no imports') })",
        "  try { await module.evaluate({ timeout: 500 }); return ['resolved', module.status] }",
        "  catch (e) { return [e.code, e.message, module.status] }",
        "}",
        ";(async () => {",
        "  console.log(JSON.stringify(await run('loop()')))",
        "  console.log(JSON.stringify(await run('Promise.resolve().then(() => loop())')))",
        "})()",
      ].join("\n"),
      DEFAULT_TIMEOUT,
      ["--experimental-vm-modules", "--no-warnings"],
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n").map((line) => JSON.parse(line))).toEqual([
      ["ERR_SCRIPT_EXECUTION_TIMEOUT", "Script execution timed out after 500ms", "errored"],
      ["ERR_SCRIPT_EXECUTION_TIMEOUT", "Script execution timed out after 500ms", "evaluated"],
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 refuses a synthetic module export that the module did not declare
  // with a ReferenceError, and Node's setExport passes it to the caller.
  // Node's upstream test checks the error name:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-module-synthetic.js
  // The expected messages are those Node reports for the same program.
  it("refuses an undeclared synthetic module export as V8 does", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const report = (label, run) => { try { run(); console.log(JSON.stringify([label, 'ok'])) } catch (e) { console.log(JSON.stringify([label, e.name, e.message])) } }",
        ";(async () => {",
        "  const m = new vm.SyntheticModule(['x'], function () { report('evaluate', () => this.setExport('y', 1)) })",
        "  await m.link(() => {})",
        "  report('linked', () => m.setExport('y', 1))",
        "  report('declared', () => m.setExport('x', 1))",
        "  await m.evaluate()",
        "  console.log(JSON.stringify(['value', m.namespace.x]))",
        "})()",
      ].join("\n"),
      DEFAULT_TIMEOUT,
      ["--experimental-vm-modules", "--no-warnings"],
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n").map((line) => JSON.parse(line))).toEqual([
      ["linked", "ReferenceError", "Export 'y' is not defined in module"],
      ["declared", "ok"],
      ["evaluate", "ReferenceError", "Export 'y' is not defined in module"],
      ["value", 1],
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  it("loads CommonJS files with relative require, JSON, and package main resolution", async () => {
    const tempDir = mkdtempSync(join(tmpdir(), "sm-node-cjs-"));
    writeFileSync(join(tempDir, "data.json"), JSON.stringify({ value: 41 }));
    writeFileSync(
      join(tempDir, "helper.js"),
      "const data = require('./data.json'); exports.value = data.value + 1;\n",
    );
    const pkgDir = join(tempDir, "node_modules", "pkg");
    mkdirSync(pkgDir, { recursive: true });
    writeFileSync(join(pkgDir, "package.json"), JSON.stringify({ main: "main.js" }));
    writeFileSync(join(pkgDir, "main.js"), "module.exports = 'pkg-main';\n");
    const script = join(tempDir, "entry.js");
    writeFileSync(
      script,
      [
        "const helper = require('./helper')",
        "const pkg = require('pkg')",
        "console.log(__filename + '|' + __dirname)",
        "console.log(helper.value + ':' + pkg + ':' + process.argv.slice(2).join(','))",
      ].join("\n"),
    );

    let stdout = "";
    let stderr = "";
    const host = new NodeComputer({
      maxWorkers: 4,
      extraMounts: [{ mountPoint: "/mnt", hostPath: tempDir, readonly: true }],
      onStdout: (_pid, data) => {
        stdout += new TextDecoder().decode(data);
      },
      onStderr: (_pid, data) => {
        stderr += new TextDecoder().decode(data);
      },
    });

    try {
      await host.start({ from: "default" });
      const exitCode = await (await host.spawn(
        loadWasm(nodeWasm!),
        ["node", "/mnt/entry.js", "alpha", "beta"],
        {},
      )).exit;

      expect(exitCode).toBe(0);
      expect(stderr).toBe("");
      const lines = stdout.trim().split("\n");
      expect(lines[0]).toBe("/mnt/entry.js|/mnt");
      expect(lines[1]).toBe("42:pkg-main:alpha,beta");
    } finally {
      await host.destroy().catch(() => {});
      rmSync(tempDir, { recursive: true, force: true });
    }
  }, DEFAULT_TEST_TIMEOUT);

  it("runs symlinked package bin entries from their real module directory", async () => {
    const tempDir = mkdtempSync(join(tmpdir(), "sm-node-bin-"));
    const pkgDir = join(tempDir, "pkg");
    const binDir = join(tempDir, ".bin");
    mkdirSync(pkgDir, { recursive: true });
    mkdirSync(binDir, { recursive: true });
    writeFileSync(join(pkgDir, "index.js"), "module.exports = 'real-bin';\n");
    writeFileSync(
      join(pkgDir, "cli.js"),
      [
        "console.log(__filename)",
        "console.log(__dirname)",
        "console.log(require('./index'))",
      ].join("\n"),
    );
    symlinkSync("../pkg/cli.js", join(binDir, "tool"));

    let stdout = "";
    let stderr = "";
    const host = new NodeComputer({
      maxWorkers: 4,
      extraMounts: [{ mountPoint: "/mnt", hostPath: tempDir, readonly: true }],
      onStdout: (_pid, data) => {
        stdout += new TextDecoder().decode(data);
      },
      onStderr: (_pid, data) => {
        stderr += new TextDecoder().decode(data);
      },
    });

    try {
      await host.start({ from: "default" });
      const exitCode = await (await host.spawn(
        loadWasm(nodeWasm!),
        ["node", "/mnt/.bin/tool"],
        {},
      )).exit;

      expect(exitCode).toBe(0);
      expect(stderr).toBe("");
      expect(stdout.trim().split("\n")).toEqual([
        "/mnt/pkg/cli.js",
        "/mnt/pkg",
        "real-bin",
      ]);
    } finally {
      await host.destroy().catch(() => {});
      rmSync(tempDir, { recursive: true, force: true });
    }
  }, DEFAULT_TEST_TIMEOUT);

  it("runs shebang CommonJS main scripts through the Node loader", async () => {
    const tempDir = mkdtempSync(join(tmpdir(), "sm-node-shebang-cjs-"));
    writeFileSync(
      join(tempDir, "tool.js"),
      [
        "#!/usr/bin/env node",
        "const path = require('path')",
        "console.log(path.basename(__filename), __dirname, process.argv.slice(2).join(','))",
      ].join("\n"),
      { mode: 0o755 },
    );

    let stdout = "";
    let stderr = "";
    const host = new NodeComputer({
      maxWorkers: 4,
      extraMounts: [{ mountPoint: "/mnt", hostPath: tempDir, readonly: true }],
      onStdout: (_pid, data) => {
        stdout += new TextDecoder().decode(data);
      },
      onStderr: (_pid, data) => {
        stderr += new TextDecoder().decode(data);
      },
    });

    try {
      await host.start({ from: "default" });
      const exitCode = await (await host.spawn(
        loadWasm(nodeWasm!),
        ["node", "/mnt/tool.js", "alpha", "beta"],
        {},
      )).exit;

      expect(exitCode).toBe(0);
      expect(stderr).toBe("");
      expect(stdout.trim()).toBe("tool.js /mnt alpha,beta");
    } finally {
      await host.destroy().catch(() => {});
      rmSync(tempDir, { recursive: true, force: true });
    }
  }, DEFAULT_TEST_TIMEOUT);

  it("runs type=module shebang bins with static imports and top-level await", async () => {
    const tempDir = mkdtempSync(join(tmpdir(), "sm-node-shebang-esm-"));
    const pkgDir = join(tempDir, "pkg");
    const binDir = join(pkgDir, "bin");
    mkdirSync(binDir, { recursive: true });
    writeFileSync(join(pkgDir, "package.json"), JSON.stringify({ name: "esm-bin", type: "module" }));
    writeFileSync(
      join(binDir, "tool.js"),
      [
        "#!/usr/bin/env node",
        "import path from 'path'",
        "import { createRequire } from 'module'",
        "import { fileURLToPath } from 'url'",
        "const require = createRequire(import.meta.url)",
        "const __filename = fileURLToPath(import.meta.url)",
        "await Promise.resolve()",
        "console.log('esm', typeof require, path.basename(__filename), process.argv.slice(2).join(','))",
      ].join("\n"),
      { mode: 0o755 },
    );

    let stdout = "";
    let stderr = "";
    const host = new NodeComputer({
      maxWorkers: 4,
      extraMounts: [{ mountPoint: "/mnt", hostPath: tempDir, readonly: true }],
      onStdout: (_pid, data) => {
        stdout += new TextDecoder().decode(data);
      },
      onStderr: (_pid, data) => {
        stderr += new TextDecoder().decode(data);
      },
    });

    try {
      await host.start({ from: "default" });
      const exitCode = await (await host.spawn(
        loadWasm(nodeWasm!),
        ["node", "/mnt/pkg/bin/tool.js", "alpha", "beta"],
        {},
      )).exit;

      expect(exitCode).toBe(0);
      expect(stderr).toBe("");
      expect(stdout.trim()).toBe("esm function tool.js alpha,beta");
    } finally {
      await host.destroy().catch(() => {});
      rmSync(tempDir, { recursive: true, force: true });
    }
  }, DEFAULT_TEST_TIMEOUT);

  // V8 reports a strict assignment to an undeclared name as "<name> is not
  // defined", and Node's ES module job keys its advice on that text. Node's
  // upstream test checks the advice for an ES module that assigns exports:
  // https://github.com/nodejs/node/blob/v26.13.0/test/es-module/test-esm-undefined-cjs-global-like-variables.js#L11-L14
  it("reports strict assignments to undeclared names in V8's words", async () => {
    const result = await runNode(
      [
        "try { (() => { 'use strict'; undeclaredName = 1; })(); } catch (e) { console.log(e.name, e.message); }",
        // -e defines module, exports and require as globals; the upstream
        // test runs from a file, where an ES module has no exports binding.
        "delete globalThis.exports;",
        "import('data:text/javascript,exports={};').then(() => console.log('resolved'), (e) => console.log(e.message));",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual([
      "ReferenceError undeclaredName is not defined",
      expect.stringMatching(/^exports is not defined in ES module scope/),
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Programs show these messages, match them and compare them in tests, and
  // people search for them. The engine words them its own way; the bridge
  // rewrites them. The expected values are the first lines of what host Node
  // 26.5 reports for the same expressions.
  it("reports common mistakes in V8's words", async () => {
    const cases: [expression: string, error: string][] = [
      ["Object.keys(undefined)", "TypeError: Cannot convert undefined or null to object"],
      ["Object.prototype.hasOwnProperty.call(null, 'a')", "TypeError: Cannot convert undefined or null to object"],
      ["delete null.x", "TypeError: Cannot convert undefined or null to object"],
      ["BigInt(null)", "TypeError: Cannot convert null to a BigInt"],
      ["BigInt(1.5)", "RangeError: The number 1.5 cannot be converted to a BigInt because it is not an integer"],
      ["new BigInt64Array(1).fill(1)", "TypeError: Cannot convert 1 to a BigInt"],
      ["1n + 1", "TypeError: Cannot mix BigInt and other types, use explicit conversions"],
      ["+1n", "TypeError: Cannot convert a BigInt value to a number"],
      ["Math.max(1n)", "TypeError: Cannot convert a BigInt value to a number"],
      ["1n >> 1", "TypeError: Cannot mix BigInt and other types, use explicit conversions"],
      ["1n >>> 1n", "TypeError: BigInts have no unsigned right shift, use >> instead"],
      ["1n / 0n", "RangeError: Division by zero"],
      ["1n ** -1n", "RangeError: Exponent must be positive"],
      ["+Symbol()", "TypeError: Cannot convert a Symbol value to a number"],
      ["`${Object.create(null)}`", "TypeError: Cannot convert object to primitive value"],
      ["+{ toString() { return {}; }, valueOf() { return {}; } }", "TypeError: Cannot convert object to primitive value"],
      ["`${{ [Symbol.toPrimitive]() { return {}; } }}`", "TypeError: Cannot convert object to primitive value"],
      ["(() => { const c = 1; c = 2; })()", "TypeError: Assignment to constant variable."],
      ["(() => { q; let q; })()", "ReferenceError: Cannot access 'q' before initialization"],
      ["(() => { ünï; let ünï; })()", "ReferenceError: Cannot access 'ünï' before initialization"],
      ["new (class extends Object { constructor() { this.x; } })()", "ReferenceError: Must call super constructor in derived class before accessing 'this' or returning from derived constructor"],
      ["new (class extends Object { constructor() { super(); super(); } })()", "ReferenceError: Super constructor may only be called once"],
      ["new (class extends Object { constructor() { return 1; } })()", "TypeError: Derived constructors may only return object or undefined"],
      ["(class Server {})()", "TypeError: Class constructor Server cannot be invoked without 'new'"],
      ["[1].map(class Größe {})", "TypeError: Class constructor Größe cannot be invoked without 'new'"],
      ["({ f: class {} }).f()", "TypeError: Class constructor f cannot be invoked without 'new'"],
      ["(class {})()", "TypeError: Class constructors cannot be invoked without 'new'"],
      ["Object.freeze([1, 2]).push(3)", "TypeError: Cannot add property 2, object is not extensible"],
      ["(() => { const o = {}; Object.setPrototypeOf(o, Object.create(o)); })()", "TypeError: Cyclic __proto__ value"],
      ["(() => { const g = (function* () { g.next(); })(); g.next(); })()", "TypeError: Generator is already running"],
      ["'abc' in 'def'", "TypeError: Cannot use 'in' operator to search for 'abc' in def"],
      ["'a b' in 'it\\'s \"x\"'", "TypeError: Cannot use 'in' operator to search for 'a b' in it's \"x\""],
      ["new Array(-1)", "RangeError: Invalid array length"],
      ["[].reduce((a) => a)", "TypeError: Reduce of empty array with no initial value"],
      ["[1].forEach()", "TypeError: undefined is not a function"],
      ["decodeURIComponent('%')", "URIError: URI malformed"],
      ["new Date(NaN).toISOString()", "RangeError: Invalid time value"],
      ["new Intl.DateTimeFormat('en').format(NaN)", "RangeError: Invalid time value"],
      ["JSON.stringify((() => { const a = {}; a.a = a; return a; })())", "TypeError: Converting circular structure to JSON"],
      ["JSON.stringify({ a: 1n })", "TypeError: Do not know how to serialize a BigInt"],
      ["(1).toString(99)", "RangeError: toString() radix argument must be between 2 and 36"],
      ["String.fromCodePoint(-1)", "RangeError: Invalid code point -1"],
      ["'a'.normalize('x')", "RangeError: The normalization form should be one of NFC, NFD, NFKC, NFKD."],
      ["'x'.replaceAll(/a/, '')", "TypeError: String.prototype.replaceAll called with a non-global RegExp argument"],
      ["'x'.matchAll(/a/)", "TypeError: String.prototype.matchAll called with a non-global RegExp argument"],
      ["'a'.localeCompare('b', 'x_y')", "RangeError: Invalid language tag: x_y"],
      ["new DataView(new ArrayBuffer(1)).getInt32(0)", "RangeError: Offset is outside the bounds of the DataView"],
      ["new WeakMap().set('k', 1)", "TypeError: Invalid value used as weak map key"],
      ["new WeakSet([1])", "TypeError: Invalid value used in weak set"],
      ["new WeakRef(1)", "TypeError: WeakRef: invalid target"],
    ];
    const result = await runNode(
      `for (const source of ${JSON.stringify(cases.map(([source]) => source))}) {
        try { (0, eval)(source); console.log(JSON.stringify("no error")) }
        catch (e) { console.log(JSON.stringify(e.name + ": " + e.message)) }
      }
      const self = new Promise((resolve) => setImmediate(() => resolve(self)));
      self.catch((e) => console.log(JSON.stringify(e.name + ": " + e.message)));`,
    );

    expect(result.exitCode).toBe(0);
    const reported = result.stdout.trim().split("\n").map((line) => JSON.parse(line));
    expect(cases.map(([source], index) => [source, reported[index]])).toEqual(cases);
    expect(reported.slice(cases.length)).toEqual([
      "TypeError: Chaining cycle detected for promise #<Promise>",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Taking undefined apart, or iterating over it, is one of the most common
  // mistakes in JavaScript, and programs show these texts to their users. The
  // expected values are those host Node 26.5 reports for the same code.
  it("reports failed destructuring and iteration in V8's words", async () => {
    const cases: [statement: string, error: string][] = [
      ["const { a } = value", "TypeError: Cannot destructure property 'a' of 'value' as it is undefined."],
      ["const { a } = nothing", "TypeError: Cannot destructure property 'a' of 'nothing' as it is null."],
      ["const { a, ...rest } = value", "TypeError: Cannot destructure property 'a' of 'value' as it is undefined."],
      ["const { 'x-y': b } = value", "TypeError: Cannot destructure property 'x-y' of 'value' as it is undefined."],
      ["const { 0: first } = value", "TypeError: Cannot destructure property '0' of 'value' as it is undefined."],
      ["const {} = value", "TypeError: Cannot destructure 'value' as it is undefined."],
      ["const { ...rest } = value", "TypeError: Cannot destructure 'value' as it is undefined."],
      ["const { ['a']: b } = value", "TypeError: Cannot destructure 'value' as it is undefined."],
      ["const { a } = object.missing", "TypeError: Cannot destructure property 'a' of 'object.missing' as it is undefined."],
      ["const { a } = list[0]", "TypeError: Cannot destructure property 'a' of 'list[0]' as it is undefined."],
      ["const { a } = none()", "TypeError: Cannot destructure property 'a' of 'none(...)' as it is undefined."],
      ["var a; ({ a } = value)", "TypeError: Cannot destructure property 'a' of 'value' as it is undefined."],
      ["const { a = 1 } = value", "TypeError: Cannot read properties of undefined (reading 'a')"],
      ["const { a: { b } } = object", "TypeError: Cannot read properties of undefined (reading 'b')"],
      ["const { a: { b } } = value", "TypeError: Cannot destructure property 'a' of 'value' as it is undefined."],
      ["const [{ a }] = [nothing]", "TypeError: Cannot read properties of null (reading 'a')"],
      ["(({ a }) => 1)()", "TypeError: Cannot destructure property 'a' of 'undefined' as it is undefined."],
      ["(function ({ a }) {})(null)", "TypeError: Cannot destructure property 'a' of 'object null' as it is null."],
      ["(({}) => 1)()", "TypeError: Cannot destructure 'undefined' as it is undefined."],
      ["class K { constructor({ a }) {} } new K()", "TypeError: Cannot destructure property 'a' of 'undefined' as it is undefined."],
      ["for (const { a } of [value]);", "TypeError: Cannot destructure property 'a' of '.for' as it is undefined."],
      ["for (const [key, { a }] of [[1]]);", "TypeError: Cannot read properties of undefined (reading 'a')"],
      ["const [a] = value", "TypeError: value is not iterable"],
      ["const [...rest] = nothing", "TypeError: nothing is not iterable"],
      ["const [a] = object.missing", "TypeError: undefined is not iterable (cannot read property Symbol(Symbol.iterator))"],
      ["const [a] = none()", "TypeError: none is not a function or its return value is not iterable"],
      ["const [a] = object.none()", "TypeError: undefined is not iterable (cannot read property Symbol(Symbol.iterator))"],
      ["const [[a]] = [value]", "TypeError: undefined is not iterable (cannot read property Symbol(Symbol.iterator))"],
      ["(([a]) => 1)()", "TypeError: undefined is not iterable (cannot read property Symbol(Symbol.iterator))"],
      ["(([a]) => 1)(null)", "TypeError: object null is not iterable (cannot read property Symbol(Symbol.iterator))"],
      ["for (const [a] of [value]);", "TypeError: .for is not iterable"],
      ["for (const [a] of [1]);", "TypeError: .for is not iterable"],
      ["for (const x of value);", "TypeError: value is not iterable"],
      ["for (const x of object.missing);", "TypeError: object.missing is not iterable"],
      ["for (const x of none());", "TypeError: none is not a function or its return value is not iterable"],
      ["for (const x of null);", "TypeError: null is not iterable"],
      ["[1, ...value]", "TypeError: value is not iterable"],
      ["[...object.none()]", "TypeError: object.none is not a function or its return value is not iterable"],
      ["none(...value)", "TypeError: value is not iterable (cannot read property undefined)"],
      ["list.push(...object.missing)", "TypeError: object.missing is not iterable (cannot read property undefined)"],
      ["new Set(...nothing)", "TypeError: nothing is not iterable (cannot read property null)"],
      ["Array.from(null)", "TypeError: object null is not iterable (cannot read property Symbol(Symbol.iterator))"],
      ["const [a] = one()", "TypeError: one is not a function or its return value is not iterable"],
      ["for (const x of one());", "TypeError: one is not a function or its return value is not iterable"],
    ];
    const result = await runNode(
      `for (const statement of ${JSON.stringify(cases.map(([statement]) => statement))}) {
        const setup = "const value = undefined, nothing = null, list = [], none = () => undefined, one = () => 1;" +
          " const object = { none };";
        try { (0, eval)("{ " + setup + " " + statement + " }"); console.log(JSON.stringify("no error")) }
        catch (e) { console.log(JSON.stringify(e.name + ": " + e.message)) }
      }`,
    );

    expect(result.exitCode).toBe(0);
    const reported = result.stdout.trim().split("\n").map((line) => JSON.parse(line));
    expect(cases.map(([statement], index) => [statement, reported[index]])).toEqual(cases);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 names the pattern and flags it refuses, and marks the whole literal in
  // the source. Node's REPL prints both. The expected values are those host
  // Node 26.5 reports for the same patterns and sources.
  it("shows built-in functions in stack traces as V8 does", async () => {
    // Each statement calls boom through a built-in function, or fails in one.
    const cases: [statement: string, frames: string[]][] = [
      ["[1].map(boom)", ["Array.map (<anonymous>)"]],
      ["[2, 1].sort(boom)", ["Array.sort (<anonymous>)"]],
      ["Array.from([1], boom)", ["Array.from (<anonymous>)"]],
      ["new Uint8Array(1).forEach(boom)", ["Uint8Array.forEach (<anonymous>)"]],
      ["new Map([[1, 1]]).forEach(boom)", ["Map.forEach (<anonymous>)"]],
      ["new Set([1]).forEach(boom)", ["Set.forEach (<anonymous>)"]],
      ["new Promise()", ["new Promise (<anonymous>)"]],
      ["'a'.replace('a', boom)", ["String.replace (<anonymous>)"]],
      ["JSON.parse('1', boom)", ["JSON.parse (<anonymous>)"]],
      ["JSON.stringify(1, boom)", ["JSON.stringify (<anonymous>)"]],
      ["[1].map(() => [1].filter(boom))", ["Array.filter (<anonymous>)", "Array.map (<anonymous>)"]],
      ["(function* () { boom(); })().next()", ["Generator.next (<anonymous>)"]],
      ["Object.keys(new Proxy({}, { ownKeys() { boom(); } }))", ["Object.keys (<anonymous>)"]],
      ["Array.prototype.map.call([1], boom)", ["Array.map (<anonymous>)"]],
      ["Array.prototype.map.bind([1], boom)()", ["Array.map (<anonymous>)"]],
      ["[1].map(...[boom])", ["Array.map (<anonymous>)"]],
      ["JSON.parse('{')", ["JSON.parse (<anonymous>)"]],
      ["Object.keys(null)", ["Object.keys (<anonymous>)"]],
      ["'a'.repeat(-1)", ["String.repeat (<anonymous>)"]],
      ["new Map([1])", ["new Map (<anonymous>)"]],
      ["decodeURIComponent('%')", ["decodeURIComponent (<anonymous>)"]],
      ["[1].map(5)", ["Array.map (<anonymous>)"]],
      // Calls that end in a jump to their target, and the constructor of the error.
      ["boom.call(null)", []],
      ["boom.apply(null, [])", []],
      ["boom.bind(null)()", []],
      ["Reflect.apply(boom, null, [])", []],
      ["new Array(-1)", []],
      ["new Proxy({}, null)", []],
      ["(() => { throw new RangeError('x'); })()", []],
    ];
    const result = await runNode(
      `function boom() { throw new Error("x"); }
      const cases = [${cases.map(([statement]) => `() => { ${statement}; }`).join(",\n")}];
      for (const run of cases) {
        try { run(); console.log("[]"); } catch (error) {
          console.log(JSON.stringify(error.stack.split("\\n")
            .filter((line) => line.endsWith("(<anonymous>)")).map((line) => line.replace(/^ *at /, ""))));
        }
      }
      // What a built-in function's CallSite says of itself.
      Error.prepareStackTrace = (error, sites) => sites;
      let sites;
      [1].map(() => { sites = new Error("x").stack; });
      const site = sites[1];
      console.log(JSON.stringify([String(site), site.getTypeName(), site.getFunctionName(), site.getMethodName(),
        site.getFileName(), site.getLineNumber(), site.getColumnNumber(), site.isNative(), site.isToplevel()]));`,
      DEFAULT_TIMEOUT,
    );
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    const reported = result.stdout.trim().split("\n").map((line) => JSON.parse(line));
    expect(cases.map(([statement], index) => [statement, reported[index]])).toEqual(cases);
    expect(reported.at(-1)).toEqual(["Array.map (<anonymous>)", "Array", "map", "map", null, null, null, false, false]);
  }, DEFAULT_TEST_TIMEOUT);

  it("reports invalid regular expressions in V8's words", async () => {
    const patterns: [args: [pattern: string, flags?: string | null], error: string][] = [
      [["("], "SyntaxError: Invalid regular expression: /(/: Unterminated group"],
      [["a)"], "SyntaxError: Invalid regular expression: /a)/: Unmatched ')'"],
      [["\\"], "SyntaxError: Invalid regular expression: /\\/: \\ at end of pattern"],
      [["\\p{x}", "u"], "SyntaxError: Invalid regular expression: /\\p{x}/u: Invalid property name"],
      [["\\-", "u"], "SyntaxError: Invalid regular expression: /\\-/u: Invalid escape"],
      [["\\u{", "u"], "SyntaxError: Invalid regular expression: /\\u{/u: Invalid Unicode escape"],
      [["a**"], "SyntaxError: Invalid regular expression: /a**/: Nothing to repeat"],
      [["]", "u"], "SyntaxError: Invalid regular expression: /]/u: Lone quantifier brackets"],
      [["a{2,1}"], "SyntaxError: Invalid regular expression: /a{2,1}/: numbers out of order in {} quantifier"],
      [["a{1", "u"], "SyntaxError: Invalid regular expression: /a{1/u: Incomplete quantifier"],
      [["(?<=a)+", "u"], "SyntaxError: Invalid regular expression: /(?<=a)+/u: Invalid quantifier"],
      [["(?x"], "SyntaxError: Invalid regular expression: /(?x/: Invalid group"],
      [["(?<a"], "SyntaxError: Invalid regular expression: /(?<a/: Invalid capture group name"],
      [["(?<a>.)(?<a>.)"], "SyntaxError: Invalid regular expression: /(?<a>.)(?<a>.)/: Duplicate capture group name"],
      [["\\k", "u"], "SyntaxError: Invalid regular expression: /\\k/u: Invalid named reference"],
      [["(?<a>.)\\k<b>"], "SyntaxError: Invalid regular expression: /(?<a>.)\\k<b>/: Invalid named capture referenced"],
      [["[\\p{x}]", "u"], "SyntaxError: Invalid regular expression: /[\\p{x}]/u: Invalid property name in character class"],
      [["[\\w-a]", "u"], "SyntaxError: Invalid regular expression: /[\\w-a]/u: Invalid character class"],
      [["[a"], "SyntaxError: Invalid regular expression: /[a/: Unterminated character class"],
      [["[b-a]"], "SyntaxError: Invalid regular expression: /[b-a]/: Range out of order in character class"],
      [["[a&&b--c]", "v"], "SyntaxError: Invalid regular expression: /[a&&b--c]/v: Invalid set operation in character class"],
      [["[(]", "v"], "SyntaxError: Invalid regular expression: /[(]/v: Invalid character in character class"],
      [["[^\\p{RGI_Emoji}]", "v"], "SyntaxError: Invalid regular expression: /[^\\p{RGI_Emoji}]/v: Negated character class may contain strings"],
      [["(?ii:a)"], "SyntaxError: Invalid regular expression: /(?ii:a)/: Repeated flag in flag group"],
      [["(?i--m:a)"], "SyntaxError: Invalid regular expression: /(?i--m:a)/: Multiple dashes in flag group"],
      [["(?-:a)"], "SyntaxError: Invalid regular expression: /(?-:a)/: Invalid flag group"],
      [["\\00", "u"], "SyntaxError: Invalid regular expression: /\\00/u: Invalid decimal escape"],
      [["(", "yigm"], "SyntaxError: Invalid regular expression: /(/gimy: Unterminated group"],
      [["a/("], "SyntaxError: Invalid regular expression: /a/(/: Unterminated group"],
      [["é(😀"], "SyntaxError: Invalid regular expression: /é(😀/: Unterminated group"],
      [["a", "gg"], "SyntaxError: Invalid flags supplied to RegExp constructor 'gg'"],
      [["a", "uv"], "SyntaxError: Invalid flags supplied to RegExp constructor 'uv'"],
      [["a", "é"], "SyntaxError: Invalid flags supplied to RegExp constructor 'é'"],
      [["a", null], "SyntaxError: Invalid flags supplied to RegExp constructor 'null'"],
      [["a", "5"], "SyntaxError: Invalid flags supplied to RegExp constructor '5'"],
      [["a", "agb"], "SyntaxError: Invalid flags supplied to RegExp constructor 'agb'"],
    ];
    const sources: [source: string, report: string][] = [
      ["/(/;", "t.js:1\n/(/;\n^^^\n\nSyntaxError: Invalid regular expression: /(/: Unterminated group"],
      ["x = 1;\n  foo(/a(b/g, 2)", "t.js:2\n  foo(/a(b/g, 2)\n      ^^^^^^\n\nSyntaxError: Invalid regular expression: /a(b/g: Unterminated group"],
      ["/a/gg", "t.js:1\n/a/gg\n^\n\nSyntaxError: Invalid regular expression flags"],
      ["/[/", "t.js:1\n/[/\n^\n\nSyntaxError: Invalid regular expression: missing /"],
      ["new RegExp(\"(\")", "t.js:1\nnew RegExp(\"(\")\n^\n\nSyntaxError: Invalid regular expression: /(/: Unterminated group"],
      ["'a'.match('(')", "t.js:1\n'a'.match('(')\n    ^\n\nSyntaxError: Invalid regular expression: /(/: Unterminated group"],
    ];
    const result = await runNode(
      `for (const args of ${JSON.stringify(patterns.map(([args]) => args))}) {
        try {
          new RegExp(...args);
          console.log(JSON.stringify("no error"));
        } catch (error) {
          console.log(JSON.stringify(String(error)));
        }
      }
      const vm = require("node:vm");
      for (const source of ${JSON.stringify(sources.map(([source]) => source))}) {
        try {
          new vm.Script(source, { filename: "t.js" }).runInThisContext();
          console.log(JSON.stringify("no error"));
        } catch (error) {
          console.log(JSON.stringify(error.stack.split("\\n").slice(0, 5).join("\\n")));
        }
      }`,
      DEFAULT_TIMEOUT,
    );

    expect(result.exitCode).toBe(0);
    const reported = result.stdout.trim().split("\n").map((line) => JSON.parse(line));
    expect(patterns.map(([args], index) => [args, reported[index]])).toEqual(patterns);
    expect(sources.map(([source], index) => [source, reported[patterns.length + index]])).toEqual(sources);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 says what JSON.parse expected and where. Node's REPL prints this text
  // (test/parallel/test-repl.js) and programs show it to their users. The
  // expected values are those host Node 26.5 reports for the same texts;
  // bridge/tools/check-json-syntax-errors.mjs compares many more.
  it("describes invalid JSON in V8's words", async () => {
    const cases: [text: string, message: string][] = [
      ["", "Unexpected end of JSON input"],
      ["undefined", '"undefined" is not valid JSON'],
      ["[object Object]", '"[object Object]" is not valid JSON'],
      ["<!DOCTYPE html><html></html>", "Unexpected token '<', \"<!DOCTYPE \"... is not valid JSON"],
      ["{ a: 1 }", "Expected property name or '}' in JSON at position 2 (line 1 column 3)"],
      ['{"a": 1,\r\n  "b": 2,}', "Expected double-quoted property name in JSON at position 19 (line 2 column 10)"],
      ['{"a" 1}', "Expected ':' after property name in JSON at position 5 (line 1 column 6)"],
      ["[1 2]", "Expected ',' or ']' after array element in JSON at position 3 (line 1 column 4)"],
      ["1 2", "Unexpected non-whitespace character after JSON at position 2 (line 1 column 3)"],
      ['"\n"', "Bad control character in string literal in JSON at position 1 (line 1 column 2)"],
      ['["a long enough text", é, "and its end"]', "Unexpected token 'é', ...\"gh text\", é, \"and it\"... is not valid JSON"],
    ];
    const result = await runNode(
      [
        `for (const text of ${JSON.stringify(cases.map(([text]) => text))}) {`,
        "  try { JSON.parse(text) } catch (e) { console.log(JSON.stringify([e.name, e.message])) }",
        "}",
        // A reviver's own error passes through, and valid text parses as before.
        "try { JSON.parse('[1]', () => { throw new SyntaxError('mine') }) } catch (e) { console.log(e.message) }",
        "try { JSON.parse('[1]', () => JSON.parse('{')) } catch (e) { console.log(e.message) }",
        "console.log(JSON.parse.name, JSON.parse.length, String(JSON.parse), JSON.parse('[1, 2]', (k, v) => k === '0' ? v + 1 : v))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    const lines = result.stdout.trim().split("\n");
    expect(lines.slice(0, cases.length).map((line) => JSON.parse(line))).toEqual(
      cases.map(([, message]) => ["SyntaxError", message]),
    );
    expect(lines.slice(cases.length)).toEqual([
      "mine",
      "Expected property name or '}' in JSON at position 1 (line 1 column 2)",
      "parse 2 function parse() { [native code] } [ 2, 2 ]",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  it("forwards only changed options to test runner children", async () => {
    // The test runner starts each test file's process with these flags.
    // The default --report-signal would turn on --report-on-signal in the
    // child (an option given explicitly applies its implications), and this
    // runtime refuses report triggers, so every child would exit 9.
    const result = await withCiProgress(
      "forwards only changed options",
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: [
          "node",
          "--expose-internals",
          "--title=probe",
          "--conditions=probe",
          "-e",
          "console.log(JSON.stringify(require('internal/options').getOptionsAsFlagsFromBinding()))",
        ],
        timeout: DEFAULT_TIMEOUT,
      }),
    );

    expect(result.exitCode).toBe(0);
    const flags: string[] = JSON.parse(result.stdout.trim());
    expect(flags).toEqual(
      expect.arrayContaining(["--expose-internals", "--title=probe", "--conditions=probe"]),
    );
    expect(flags.filter((flag) => /^--(report-signal|tls-cipher-list|trace-event-file-pattern)=/.test(flag))).toEqual([]);
  }, DEFAULT_TEST_TIMEOUT);

  it("applies --stack-trace-limit to every new context as V8 does", async () => {
    const result = await withCiProgress(
      "applies --stack-trace-limit",
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: [
          "node",
          "--stack-trace-limit=3",
          "-e",
          "console.log(Error.stackTraceLimit, require('vm').runInNewContext('Error.stackTraceLimit'))",
        ],
        timeout: DEFAULT_TIMEOUT,
      }),
    );

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    // Host Node 24.21 prints "3 3".
    expect(result.stdout.trim()).toBe("3 3");
  }, DEFAULT_TEST_TIMEOUT);

  it("sizes the JavaScript stack with --stack-size as V8 does", async () => {
    // Node documents V8's --stack-size for deep recursion, and its own test
    // raises it (test/parallel/test-stack-size-limit.js). The default is
    // V8's 984 KiB. The probe recurses through JSON.stringify, so every level
    // uses native stack: plain JavaScript recursion first meets the bridge's
    // interpreter-frame budget, which no stack size changes. Running out is a
    // RangeError either way.
    const depth = (flags: string[]) =>
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: [
          "node",
          ...flags,
          "-e",
          "let n = 0; const o = { toJSON() { n++; return JSON.stringify(o) } }; try { JSON.stringify(o) } catch (e) { console.log(n, e.constructor.name, e.message) }",
        ],
        timeout: DEFAULT_TIMEOUT,
      });
    const small = await withCiProgress("applies --stack-size=200", depth(["--stack-size=200"]));
    const standard = await withCiProgress("applies the default stack size", depth([]));
    const large = await withCiProgress("applies --stack-size=2000", depth(["--stack-size=2000"]));
    const parsed = [small, standard, large].map((result) => {
      expect(result.stderr).toBe("");
      expect(result.exitCode).toBe(0);
      const [count, name, ...message] = result.stdout.trim().split(" ");
      expect([name, message.join(" ")]).toEqual(["RangeError", "Maximum call stack size exceeded"]);
      return Number(count);
    });
    expect(parsed[0]).toBeLessThan(parsed[1]);
    expect(parsed[1]).toBeLessThan(parsed[2]);
  }, DEFAULT_TEST_TIMEOUT);

  // Without a JIT, the engine runs the target of each of these calls in a
  // nested interpreter unless the bridge asks it not to. A small native stack
  // would then end the recursion after a few hundred calls.
  it("forwards calls without using native stack", async () => {
    const result = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", "--stack-size=200", "-e", `
        const forms = {
          apply: (f) => f.apply(null, []),
          arguments: function (f) { return f.apply(null, arguments); },
          call: (f) => f.call(null),
          reflect: (f) => Reflect.apply(f, null, []),
          spread: (f) => f(...[]),
        };
        for (const [name, step] of Object.entries(forms)) {
          let depth = 0;
          const f = () => { depth++; step(f); };
          try { f(); } catch (error) { console.log(name, depth > 10000 ? "deep" : depth, error.name); }
        }`],
      timeout: DEFAULT_TIMEOUT,
    });

    expect(result.stderr).toBe("");
    expect(result.stdout.trim().split("\n")).toEqual([
      "apply deep RangeError",
      "arguments deep RangeError",
      "call deep RangeError",
      "reflect deep RangeError",
      "spread deep RangeError",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  it("applies --max-old-space-size from the command line and NODE_OPTIONS", async () => {
    // Build tools raise the heap ceiling this way; an unknown engine option
    // used to stop Node before it ran anything. The bridge reports the cell
    // heap's cap as heap_size_limit, so the flag's MiB come back exactly.
    // (V8 adds its young generation: host Node 24.21 prints 704 for 512.)
    const script = "console.log(require('v8').getHeapStatistics().heap_size_limit / 2 ** 20)";
    const fromArgv = await withCiProgress(
      "applies --max-old-space-size",
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", "--max-old-space-size=512", "-e", script],
        timeout: DEFAULT_TIMEOUT,
      }),
    );
    expect(fromArgv.stderr).toBe("");
    expect(fromArgv.exitCode).toBe(0);
    expect(fromArgv.stdout.trim()).toBe("512");

    const fromEnv = await withCiProgress(
      "applies NODE_OPTIONS=--max-old-space-size",
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", "-e", script],
        env: ["NODE_OPTIONS=--max-old-space-size=256"],
        timeout: DEFAULT_TIMEOUT,
      }),
    );
    expect(fromEnv.stderr).toBe("");
    expect(fromEnv.exitCode).toBe(0);
    expect(fromEnv.stdout.trim()).toBe("256");
  }, DEFAULT_TEST_TIMEOUT);

  it("accepts --max-semi-space-size and aborts at the heap limit", async () => {
    // V8's young-generation size is a Node option too (test/abort/
    // test-abort-fatal-error.js passes it). Reaching the heap limit then
    // aborts, as in V8; host Node 24.21 prints "FATAL ERROR: Reached heap
    // limit Allocation failed - JavaScript heap out of memory" and aborts.
    const exhausted = await withCiProgress(
      "applies --max-semi-space-size",
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: [
          "node",
          "--max-old-space-size=16",
          "--max-semi-space-size=4",
          "-e",
          "a = []; for (;;) a.push({});",
        ],
        timeout: DEFAULT_TIMEOUT,
      }),
    );
    expect(exhausted.stderr).toContain("Allocation failed - JavaScript heap out of memory");
    expect(exhausted.exitCode).toBe(134);

    // Zero keeps the default, as in V8 (test/parallel/test-cli-node-options.js).
    const defaulted = await withCiProgress(
      "applies --max-semi-space-size=0",
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", "--max-semi-space-size=0", "-p", "1"],
        timeout: DEFAULT_TIMEOUT,
      }),
    );
    expect(defaulted.stderr).toBe("");
    expect(defaulted.exitCode).toBe(0);
    expect(defaulted.stdout.trim()).toBe("1");
  }, DEFAULT_TEST_TIMEOUT);

  it("structured-clones process.env as a plain object", async () => {
    // process.env is an intercepted native template; it clones through its
    // own-property operations like an ordinary one.
    const result = await withCiProgress(
      "structured-clones process.env",
      runCentralizedProgram({
        programPath: nodeWasm!,
        argv: [
          "node",
          "-e",
          "const c = structuredClone(process.env); console.log(Object.getPrototypeOf(c) === Object.prototype, c.FOO, JSON.stringify(c) === JSON.stringify({ ...process.env }))",
        ],
        env: ["FOO=bar"],
        timeout: DEFAULT_TIMEOUT,
      }),
    );

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    // Host Node 24.21 prints "true bar true".
    expect(result.stdout.trim()).toBe("true bar true");
  }, DEFAULT_TEST_TIMEOUT);

  // V8 creates a fresh object each time a literal is evaluated, so a
  // module-level literal the module drops can be collected while the module
  // is still evaluating. Node's upstream test reads one through a WeakRef:
  // https://github.com/nodejs/node/blob/v26.13.0/test/fixtures/process/finalization-cleanup.mjs
  // Host Node 24 prints "true true".
  it("collects dropped module-level literals before the module finishes", async () => {
    const result = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: [
        "node",
        "--expose-gc",
        "--input-type=module",
        "-e",
        [
          "let o = { name: 'x' };",
          "let a = [1, 2];",
          "const ro = new WeakRef(o), ra = new WeakRef(a);",
          "o = a = undefined;",
          "await new Promise((resolve) => setImmediate(resolve));",
          "gc();",
          "console.log(ro.deref() === undefined, ra.deref() === undefined);",
        ].join("\n"),
      ],
    });

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("true true");
  }, DEFAULT_TEST_TIMEOUT);

  // --expose-gc's gc() takes V8's options bag, which Node's tests and
  // test/common/gc.js pass, e.g. test-http-server-keepalive-req-gc.js:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-http-server-keepalive-req-gc.js
  // Host Node 24.21 prints "true true true boom true true micro,gc true".
  it("accepts V8's gc() options, including asynchronous collection", async () => {
    const result = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: [
        "node",
        "--expose-gc",
        "-e",
        [
          "const fs = require('fs'), os = require('os'), path = require('path');",
          "const out = [];",
          "out.push(gc({ type: 'minor' }) === undefined, gc(true) === undefined, gc({}) === undefined);",
          "try { gc({ get type() { throw new Error('boom'); } }); out.push('no throw'); } catch (e) { out.push(e.message); }",
          "const file = path.join(os.tmpdir(), `gc-${process.pid}.heapsnapshot`);",
          "gc({ type: 'major-snapshot', filename: file });",
          "out.push(fs.readFileSync(file, 'latin1').startsWith('{\"snapshot\":'));",
          "fs.unlinkSync(file);",
          "const order = [];",
          "const ref = new WeakRef({});",
          "const p = gc({ type: 'major', execution: 'async' });",
          "out.push(p instanceof Promise);",
          "p.then(() => order.push('gc'));",
          "Promise.resolve().then(() => order.push('micro'));",
          "setImmediate(async () => {",
          "  await gc({ execution: 'async', flavor: 'last-resort' });",
          "  out.push(order.join(','), ref.deref() === undefined);",
          "  console.log(out.join(' '));",
          "});",
        ].join("\n"),
      ],
      timeout: DEFAULT_TIMEOUT,
    });

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("true true true boom true true micro,gc true");
  }, DEFAULT_TEST_TIMEOUT);

  // Node takes a worker's heap snapshot on the worker thread and serializes
  // it on the parent's thread, as test-worker-heap-snapshot.js does:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-worker-heap-snapshot.js
  // Host Node 24.21 prints "true true true".
  it("reads a worker's heap snapshot on the parent thread", async () => {
    const result = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: [
        "node",
        "-e",
        [
          "const { Worker } = require('worker_threads');",
          "const read = async (s) => { let text = ''; for await (const c of s) text += c; return JSON.parse(text); };",
          "const w = new Worker('setInterval(() => {}, 1000);', { eval: true });",
          "w.once('online', async () => {",
          "  const [a, b] = await Promise.all([w.getHeapSnapshot(), w.getHeapSnapshot()]);",
          "  const first = await read(a), second = await read(b);",
          "  await w.terminate();",
          "  console.log(first.snapshot.node_count > 0, second.snapshot.node_count > 0, Array.isArray(second.strings));",
          "});",
        ].join("\n"),
      ],
      timeout: DEFAULT_TIMEOUT,
    });

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("true true true");
  }, DEFAULT_TEST_TIMEOUT);

  // V8 names the value that cannot be cloned with its side-effect-free
  // string form, and Node's tests match that text:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-worker-message-port-transfer-native.js
  // Host Node 24.21 prints the expected lines.
  it("names values that cannot be cloned in V8's words", async () => {
    const result = await runNode(
      [
        "const { MessageChannel } = require('worker_threads');",
        "const v8 = require('v8');",
        "const { proxy, revoke } = Proxy.revocable({}, {}); revoke();",
        "const shrunk = new ArrayBuffer(8, { maxByteLength: 16 });",
        "const view = new Uint8Array(shrunk, 4, 4); shrunk.resize(2);",
        "const values = [function foo() {}, () => 1, class A {}, new Proxy({}, {}), proxy,",
        "  Symbol('s'), Object(Symbol('t')), new WeakMap(), { a() {} },",
        "  function foo() {}.bind(null), [].push, view];",
        "for (const value of values) {",
        "  try { structuredClone(value); console.log('cloned'); } catch (e) { console.log(e.name, e.message); }",
        "}",
        "const { port1 } = new MessageChannel();",
        "try { port1.postMessage(function foo() {}); } catch (e) { console.log(e.name, e.message); }",
        "port1.close();",
        "try { v8.serialize(new SharedArrayBuffer(1)); } catch (e) { console.log(e.name, e.message); }",
      ].join("\n"),
    );

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual([
      "DataCloneError function foo() {} could not be cloned.",
      "DataCloneError () => 1 could not be cloned.",
      "DataCloneError class A {} could not be cloned.",
      "DataCloneError #<Object> could not be cloned.",
      "DataCloneError null could not be cloned.",
      "DataCloneError Symbol(s) could not be cloned.",
      "DataCloneError [object Symbol] could not be cloned.",
      "DataCloneError #<WeakMap> could not be cloned.",
      "DataCloneError a() {} could not be cloned.",
      "DataCloneError function () { [native code] } could not be cloned.",
      "DataCloneError function push() { [native code] } could not be cloned.",
      "DataCloneError [object Object] could not be cloned.",
      "DataCloneError function foo() {} could not be cloned.",
      "Error #<SharedArrayBuffer> could not be cloned.",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Node's Storage keeps Symbol-keyed values in a v8::Map and reads them with
  // Map::Get and Map::Delete, which must see the entries, not properties:
  // https://github.com/nodejs/node/blob/v26.13.0/test/fixtures/wpt/webstorage/symbol-props.window.js
  // Host Node 24.21 with --experimental-webstorage prints the same line;
  // Node's query interceptor still reports a deleted Symbol key as present.
  it("keeps Symbol-keyed Storage values in a native Map", async () => {
    const result = await runNode(
      [
        "const s = sessionStorage, k = Symbol('k');",
        "s[k] = 'test';",
        "const read = s[k], has = k in s;",
        "delete s[k];",
        "console.log(read, has, s[k], k in s, s.length);",
      ].join("\n"),
    );

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("test true undefined true 0");
  }, DEFAULT_TEST_TIMEOUT);

  // V8 names a heap snapshot's object node after the object's constructor and
  // names property edges by key, as test/common/heap.js's
  // validateSnapshot('Klass', ...) expects:
  // https://github.com/nodejs/node/blob/v26.13.0/test/common/heap.js
  // 'test' and 'x' are values SpiderMonkey shares between runtimes; numbers
  // appear only with exposeNumericValues. Host Node 24.21 prints these lines.
  it("names heap snapshot objects after their constructors", async () => {
    const result = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: [
        "node",
        "-e",
        [
          "const v8 = require('v8');",
          "class Klass { numeric = 1234; nonNumeric = 'test'; }",
          "class List extends Array {}",
          "function Legacy() { this.legacy = 'legacy value'; }",
          "const list = List.from(['x']);",
          "list.listed = 'x';",
          "globalThis.keep = [new Klass(), list, new Legacy(),",
          "  { [Symbol.toStringTag]: 'Tagged', tagged: 'x' }, { plain: 'x' }];",
          "const read = async (s) => { let t = ''; for await (const c of s) t += c; return JSON.parse(t); };",
          "(async () => {",
          "  for (const options of [{}, { exposeInternals: true }, { exposeNumericValues: true }]) {",
          "    const { snapshot: { meta }, nodes, edges, strings } = await read(v8.getHeapSnapshot(options));",
          "    const nf = meta.node_fields.length, ef = meta.edge_fields.length;",
          "    const nt = meta.node_types[0];",
          "    const found = new Set();",
          "    for (let i = 0, e = 0; i < nodes.length; i += nf) {",
          "      const name = strings[nodes[i + 1]], type = nt[nodes[i]], count = nodes[i + 4];",
          "      for (let k = 0; k < count; k++, e += ef) {",
          "        found.add(`${name} ${type} ${strings[edges[e + 1]]} ${strings[nodes[edges[e + 2] + 1]]}`);",
          "      }",
          "    }",
          "    console.log(['Klass object nonNumeric test', 'List object listed x', 'Legacy object legacy legacy value',",
          "      'Tagged object tagged x', 'Object object plain x', 'Klass object numeric smi number']",
          "      .map((k) => found.has(k)).join(' '));",
          "  }",
          "})();",
        ].join("\n"),
      ],
      timeout: DEFAULT_TIMEOUT,
    });

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual([
      "true true true true true false",
      "true true true true true false",
      "true true true true true true",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  it("prints ES module main error messages before SpiderMonkey stacks", async () => {
    const tempDir = mkdtempSync(join(tmpdir(), "sm-node-esm-error-"));
    const pkgDir = join(tempDir, "pkg");
    mkdirSync(pkgDir, { recursive: true });
    writeFileSync(join(pkgDir, "package.json"), JSON.stringify({ name: "esm-error", type: "module" }));
    writeFileSync(
      join(pkgDir, "fail.js"),
      [
        "#!/usr/bin/env node",
        "throw new Error('visible esm failure')",
      ].join("\n"),
      { mode: 0o755 },
    );

    let stdout = "";
    let stderr = "";
    const host = new NodeComputer({
      maxWorkers: 4,
      extraMounts: [{ mountPoint: "/mnt", hostPath: tempDir, readonly: true }],
      onStdout: (_pid, data) => {
        stdout += new TextDecoder().decode(data);
      },
      onStderr: (_pid, data) => {
        stderr += new TextDecoder().decode(data);
      },
    });

    try {
      await host.start({ from: "default" });
      const exitCode = await (await host.spawn(
        loadWasm(nodeWasm!),
        ["node", "/mnt/pkg/fail.js"],
        {},
      )).exit;

      expect(exitCode).toBe(1);
      expect(stdout).toBe("");
      expect(stderr).toContain("Error: visible esm failure");
      expect(stderr).toContain("/mnt/pkg/fail.js");
    } finally {
      await host.destroy().catch(() => {});
      rmSync(tempDir, { recursive: true, force: true });
    }
  }, DEFAULT_TEST_TIMEOUT);

  // An import() with no active script or module, such as an indirect eval
  // run as a promise job, has the realm as its referrer. Node's upstream
  // tests check both outcomes: the main context has no loader for it,
  // https://github.com/nodejs/node/blob/v26.13.0/test/es-module/test-esm-dynamic-import.js#L73-L79
  // and a context created with USE_MAIN_CONTEXT_DEFAULT_LOADER uses the
  // default loader.
  // https://github.com/nodejs/node/blob/v26.13.0/test/es-module/test-vm-main-context-default-loader-eval.js
  it("routes referrer-less dynamic imports through Node's import callback", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const report = (label) => [(ns) => console.log(label, typeof ns.readFileSync), (e) => console.log(label, e.code)]",
        "const main = Promise.resolve('import(\"node:fs\")').then(eval).then(...report('main'))",
        "const ctx = vm.createContext({}, { importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER })",
        "const script = new vm.Script('Promise.resolve(\"import(\\'node:fs\\')\").then(eval)')",
        "main.then(() => script.runInContext(ctx)).then(...report('context'))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual([
      "main ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING",
      "context function",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // A vm context's global forwards symbol-keyed reads and writes to its
  // sandbox, as for string keys; the expected values come from V8.
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-symbols.js
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-global-setter.js
  it("forwards symbol keys between a vm global and its sandbox as V8 does", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const out = {}",
        "const sd = Symbol('data'), sa = Symbol('accessor'), sp = Symbol('proto')",
        "let sets = 0",
        "const sandbox = { [sd]: 'data', str: 'str' }",
        "Object.defineProperty(sandbox, sa, { get: () => 'acc', set: () => { sets++ }, configurable: true })",
        "Object.setPrototypeOf(sandbox, { [sp]: 'proto', pstr: 'pstr' })",
        "vm.createContext(sandbox)",
        "const gp = vm.runInContext('this', sandbox)",
        "out.outer = [gp.str, gp.pstr, gp[sd], gp[sa], gp[sp], Reflect.get(gp, sd), sd in gp, Reflect.has(gp, sd), Object.getOwnPropertySymbols(gp).length]",
        "const inner = vm.runInContext('(s) => [this.str, this[s.sd], this[s.sa], this[s.sp], s.sd in this, Reflect.get(this, s.sd), Object.getOwnPropertySymbols(this).length, JSON.stringify(Object.getOwnPropertyDescriptor(this, s.sd))]', sandbox)",
        "out.inner = inner({ sd, sa, sp })",
        "gp[sa] = 1; out.afterAccessorSet = [gp[sa], sets, Object.getOwnPropertySymbols(vm.runInContext('this', sandbox)).map(String)]",
        "const sn = Symbol('new'); gp[sn] = 5; out.newSym = gp[sn]",
        "console.log(JSON.stringify(out))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual({
      outer: ["str", "pstr", "data", "acc", "proto", "data", true, true, 2],
      inner: [
        "str", "data", "acc", "proto", true, "data", 2,
        JSON.stringify({ value: "data", writable: true, enumerable: true, configurable: true }),
      ],
      afterAccessorSet: ["acc", 1, ["Symbol(data)", "Symbol(accessor)"]],
      newSym: 5,
    });
  }, DEFAULT_TEST_TIMEOUT);

  // V8 hands every static import attribute to the host, and Node's loader
  // rejects keys other than `type` with its own error.
  // https://github.com/nodejs/node/blob/v26.13.0/lib/internal/modules/esm/assert.js
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-module-link.js
  it("lets Node validate static import attributes as V8 does", async () => {
    const result = await runNode(
      [
        "const fs = require('node:fs')",
        "const dir = fs.mkdtempSync('/tmp/attrs-')",
        "fs.writeFileSync(dir + '/data.json', '{\"x\":1}')",
        "fs.writeFileSync(dir + '/bad.mjs', \"import d from './data.json' with { type: 'json', n1: 'v1' }; export default d;\")",
        "fs.writeFileSync(dir + '/ok.mjs', \"import d from './data.json' with { type: 'json' }; export default d.x;\")",
        "import(dir + '/bad.mjs').then(() => console.log('loaded'), (e) => console.log(e.name, e.code, e.message.startsWith('Import attribute \"n1\" with value \"v1\" is not supported')))",
        "  .then(() => import(dir + '/ok.mjs')).then((ns) => console.log('ok', ns.default))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual([
      "TypeError ERR_IMPORT_ATTRIBUTE_UNSUPPORTED true",
      "ok 1",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Node shows a SyntaxError in V8's words, at the token V8's parser names,
  // with that token underlined. Uncaught syntax errors print this arrow
  // message, and tests such as test-vm-syntax-error-stderr.js match it:
  // https://github.com/nodejs/node/blob/v26.13.0/deps/v8/src/parsing/parser.cc
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-syntax-error-stderr.js
  // Host Node 24.22 prints the expected lines.
  it("reports syntax errors in V8's words at the token V8 names", async () => {
    const result = await runNode(
      [
        "const vm = require('vm');",
        "const out = [];",
        "const show = (e) => { const lines = e.stack.split('\\n'); return lines.slice(0, lines.findIndex((l) => l.startsWith('SyntaxError')) + 1).join('|'); };",
        "for (const [source, filename] of [['1;\\n}', 'a.js'], ['\\n\\n  } foo', 'b.js'], ['x(\\n', 'c.js'], ['let a;\\nlet a;', 'd.js'], ['var x = 1 2;', 'e.js'], ['var if = 1;', 'h.js'], ['a = \"s\" \"t\"', 'i.js'], ['a b', 'j.js'], ['\"use strict\"; var x = 1 let', 'l.js'], ['var x = 1 #p', 'p.js']]) {",
        "  try { new vm.Script(source, { filename }); out.push('compiled'); } catch (e) { out.push(show(e)); }",
        "}",
        "for (const body of ['}', '} foo', 'return 1 2']) {",
        "  try { vm.compileFunction(body, [], { filename: 'fn.js' }); out.push('compiled'); } catch (e) { out.push(show(e)); }",
        "}",
        "for (const source of ['1 2', '}', 'let a; let a;']) {",
        "  try { eval(source); } catch (e) { out.push('eval ' + e.message); }",
        "  try { new Function(source); } catch (e) { out.push('Function ' + e.message); }",
        "}",
        "console.log(JSON.stringify(out));",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout.trim())).toEqual([
      "a.js:2|}|^||SyntaxError: Unexpected token '}'",
      "b.js:3|  } foo|  ^||SyntaxError: Unexpected token '}'",
      "c.js:2||||SyntaxError: Unexpected end of input",
      "d.js:2|let a;|    ^||SyntaxError: Identifier 'a' has already been declared",
      "e.js:1|var x = 1 2;|          ^||SyntaxError: Unexpected number",
      "h.js:1|var if = 1;|    ^^||SyntaxError: Unexpected token 'if'",
      "i.js:1|a = \"s\" \"t\"|        ^^^||SyntaxError: Unexpected string",
      "j.js:1|a b|  ^||SyntaxError: Unexpected identifier 'b'",
      "l.js:1|\"use strict\"; var x = 1 let|                        ^^^||SyntaxError: Unexpected strict mode reserved word",
      "p.js:1|var x = 1 #p|          ^^||SyntaxError: Unexpected identifier '#p'",
      "fn.js:1|}|^||SyntaxError: Unexpected token '}'",
      "fn.js:1|} foo|^||SyntaxError: Unexpected token '}'",
      "fn.js:1|return 1 2|         ^||SyntaxError: Unexpected number",
      "eval Unexpected number",
      "Function Unexpected number",
      "eval Unexpected token '}'",
      "Function Unexpected token '}'",
      "eval Identifier 'a' has already been declared",
      "Function Identifier 'a' has already been declared",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Host Node 26.5 prints the expected values.
  it("reports octals that strict mode refuses in V8's words", async () => {
    const strict = (what: string) => `SyntaxError: ${what} are not allowed in strict mode.`;
    const template = (what: string) => `SyntaxError: ${what} are not allowed in template strings.`;
    const cases: [source: string, report: string][] = [
      ["x = 0755 + 1", `    ^^^^|${strict("Octal literals")}`],
      ["-01", ` ^^|${strict("Octal literals")}`],
      ["x = 09", `    ^^|${strict("Decimals with leading zeros")}`],
      ["08.5e+3", `^^^^^^^|${strict("Decimals with leading zeros")}`],
      ["'\\01'", `  ^|${strict("Octal escape sequences")}`],
      ["'a\\1234'", `   ^^|${strict("Octal escape sequences")}`],
      ["'\\777'", `  ^|${strict("Octal escape sequences")}`],
      ["'\\8'", ` ^|${strict("\\8 and \\9")}`],
      ["`\\01`", `  ^|${template("Octal escape sequences")}`],
      ["`a${1}b\\8`", `       ^|${template("\\8 and \\9")}`],
      ["'\\0' + `\\0` + 0.5 + 0", "compiled"],
    ];
    const result = await runNode(
      `const vm = require("node:vm");
      for (const source of ${JSON.stringify(cases.map(([source]) => source))}) {
        try {
          new vm.Script('"use strict";\\n' + source, { filename: "t.js" });
          console.log("compiled");
        } catch (error) {
          const [place, line, marks, , message] = error.stack.split("\\n");
          if (place !== "t.js:2" || line !== source) console.log("at", place, line);
          console.log(marks + "|" + message);
        }
      }`,
      DEFAULT_TIMEOUT,
    );
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    const reported = result.stdout.trimEnd().split("\n");
    expect(cases.map(([source], index) => [source, reported[index]])).toEqual(cases);
    expect(reported).toHaveLength(cases.length);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 has its own text for what strict mode refuses, and marks the name or
  // the function in the source line. Host Node 26.5 prints the expected values:
  // https://github.com/nodejs/node/blob/v26.13.0/deps/v8/src/common/message-template.h
  it("reports what strict mode refuses in V8's words", async () => {
    // Each source, its error, and the text that the carets mark.
    const strict = "Unexpected eval or arguments in strict mode";
    const reserved = "Unexpected strict mode reserved word";
    const strictFunction = "In strict mode code, functions can only be declared at top level or inside a block.";
    const sloppyFunction = "In non-strict mode code, functions can only be declared at top level, inside a block, or as the body of an if statement.";
    const generator = "Generators can only be declared at the top level or inside a block.";
    const directive = "Illegal 'use strict' directive in function with non-simple parameter list";
    const cases: [source: string, message: string, marked: string][] = [
      ["'use strict'; eval = 17", strict, "eval"],
      ["(() => { 'use strict'; arguments += 1; })()", strict, "arguments"],
      ["'use strict'; eval--", strict, "eval"],
      ["'use strict'; for (arguments of []);", strict, "arguments"],
      ["'use strict'; ({ eval } = {})", strict, "eval"],
      ["let let = 1", "let is disallowed as a lexically bound name", "let"],
      ["'use strict'; yield = 1", reserved, "yield"],
      ["class A { m(yield) {} }", reserved, "yield"],
      ["function* g() { var yield }", "Unexpected identifier 'yield'", "yield"],
      ["'use strict'; if (1) function f() {}", strictFunction, "function"],
      ["'use strict'; a: function f() {}", strictFunction, "function"],
      ["'use strict'; a: function* f() {}", strictFunction, "function"],
      ["while (1) function f() {}", sloppyFunction, "function"],
      ["while (1) function* f() {}", sloppyFunction, "function"],
      ["while (1) a: function f() {}", sloppyFunction, "function"],
      ["if (1) function* f() {}", generator, "*"],
      ["a: function * f() {}", generator, "*"],
      ["function f(a = 1) { 'use strict' }", directive, "'use strict'"],
      ["({ a }) => { 'use strict' }", directive, "'use strict'"],
    ];
    const result = await runNode(
      `const vm = require("node:vm");
      for (const source of ${JSON.stringify(cases.map(([source]) => source))}) {
        try { new vm.Script(source); console.log("[]"); } catch (error) {
          const [, line, carets = ""] = error.stack.split("\\n");
          console.log(JSON.stringify([line, error.message, line.slice(carets.indexOf("^"), carets.lastIndexOf("^") + 1)]));
        }
      }`,
    );
    expect(result.stderr).toBe("");
    expect(result.stdout.trim().split("\n").map((line) => JSON.parse(line))).toEqual(cases);
  }, DEFAULT_TEST_TIMEOUT);

  // V8's scanner words source it cannot read as a token: most of it is an
  // invalid or unexpected token, and some has its own text. Tests such as
  // test-watch-mode-restart-esm-loading-error.mjs match these words:
  // https://github.com/nodejs/node/blob/v26.13.0/deps/v8/src/common/message-template.h
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-watch-mode-restart-esm-loading-error.mjs
  // Host Node 24.21 prints the expected values.
  it("reports unreadable tokens in V8's words", async () => {
    const result = await runNode(
      [
        "const vm = require('vm');",
        "const out = [];",
        "for (const source of [\"x = 'abc\", 'x = \"abc\\n\"', 'x = `abc', 'x = `${1', 'x = 1 /* open', 'x = /abc', 'x = /a/gg', 'x = 1 \\u00ac 2', 'x = #', 'x = 3in []', 'x = 1e', 'x = 0x', 'x = 0b', 'x = 0o', 'x = 01n', 'x = 1_', 'x = 1__0', \"x = '\\\\x4'\", \"x = '\\\\u12'\", \"x = '\\\\u{110000}'\"]) {",
        "  try { new vm.Script(source); out.push('compiled'); } catch (e) { out.push(e.name + ': ' + e.message); }",
        "}",
        "for (const source of [\"'abc\", '/* open']) {",
        "  try { eval(source); } catch (e) { out.push('eval ' + e.message); }",
        "  try { new Function(source); } catch (e) { out.push('Function ' + e.message); }",
        "}",
        "console.log(JSON.stringify(out));",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    const invalid = "SyntaxError: Invalid or unexpected token";
    expect(JSON.parse(result.stdout.trim())).toEqual([
      invalid,
      invalid,
      "SyntaxError: Unexpected end of input",
      "SyntaxError: Missing } in template expression",
      invalid,
      "SyntaxError: Invalid regular expression: missing /",
      "SyntaxError: Invalid regular expression flags",
      invalid,
      invalid,
      invalid,
      invalid,
      invalid,
      invalid,
      invalid,
      invalid,
      "SyntaxError: Numeric separators are not allowed at the end of numeric literals",
      "SyntaxError: Only one underscore is allowed as numeric separator",
      "SyntaxError: Invalid hexadecimal escape sequence",
      "SyntaxError: Invalid Unicode escape sequence",
      "SyntaxError: Undefined Unicode code-point",
      "eval Invalid or unexpected token",
      "Function Invalid or unexpected token",
      "eval Invalid or unexpected token",
      "Function Invalid or unexpected token",
    ]);

    const module = await runNode("console.log('hello, wor", DEFAULT_TIMEOUT, [
      "--input-type=module",
    ]);
    expect(module.exitCode).toBe(1);
    expect(module.stderr).toMatch(/^SyntaxError: Invalid or unexpected token$/m);
  }, DEFAULT_TEST_TIMEOUT);

  // Every syntax error marks its place in the source line. The REPL prints the
  // marks, which test-repl.js matches. Host Node 26.5 prints the expected values:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-repl.js
  it("marks the character or the escape that is not a token", async () => {
    const invalid = "Invalid or unexpected token";
    // Each source, its error, and the text that the carets mark.
    const cases: [source: string, message: string, marked: string][] = [
      ["[] \\", invalid, "\\"],
      ["a \\ b", invalid, "\\"],
      ["ab\\q", invalid, "ab\\"],
      ["\u00e9\\ b", invalid, "\u00e9\\"],
      ["a.b\\q", invalid, "b\\"],
      ["a\\u0020", invalid, "a\\u0020"],
      ["a\\u{110000}", "Undefined Unicode code-point", "\\u{110000"],
      ["@", invalid, "@"],
      ["1 = 2", "Invalid left-hand side in assignment", "1"],
    ];
    // V8 marks nothing for these. The message is what matters.
    const messages: [source: string, message: string][] = [
      ["a\\u", "Invalid Unicode escape sequence"],
      ["\\u{", "Invalid Unicode escape sequence"],
      ["'a\\", invalid],
      ["'\\u", "Invalid Unicode escape sequence"],
      ["`a\\", "Unexpected end of input"],
    ];
    const result = await runNode(
      `const vm = require("node:vm");
      for (const source of ${JSON.stringify([...cases, ...messages].map(([source]) => source))}) {
        try { new vm.Script(source); console.log("[]"); } catch (error) {
          const [, line, carets = ""] = error.stack.split("\\n");
          console.log(JSON.stringify([line, error.message, line.slice(carets.indexOf("^"), carets.lastIndexOf("^") + 1)]));
        }
      }`,
    );
    expect(result.stderr).toBe("");
    const reported = result.stdout.trim().split("\n").map((line) => JSON.parse(line));
    expect(reported.slice(0, cases.length)).toEqual(cases);
    expect(reported.slice(cases.length).map(([, message]) => message))
      .toEqual(messages.map(([, message]) => message));
  }, DEFAULT_TEST_TIMEOUT);

  // ++ and -- need something to change. require() of a certificate ends here,
  // which test-vm-syntax-error-stderr.js matches. Host Node 26.5 prints the
  // expected values:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-syntax-error-stderr.js
  it("reports operands that ++ and -- cannot change in V8's words", async () => {
    const prefix = "Invalid left-hand side expression in prefix operation";
    const postfix = "Invalid left-hand side expression in postfix operation";
    // Each source, its error, and the text that the carets mark.
    const cases: [source: string, message: string, marked: string][] = [
      ["-----BEGIN CERTIFICATE-----", prefix, "-BEGIN"],
      ["----x", prefix, "--x"],
      ["return_ = --!x.y", prefix, "!x.y"],
      ["++ typeof x", prefix, "typeof x"],
      ["++1", prefix, "1"],
      ["f(--1)", prefix, "1"],
      ["1++", postfix, "1"],
      ["x = 1 + 2--", postfix, "2"],
      // The operator belongs to the operand before it.
      ["a++ -- b", "Unexpected token '--'", "--"],
      ["a ++ ! b", "Unexpected token '!'", "!"],
    ];
    const result = await runNode(
      `const vm = require("node:vm");
      for (const source of ${JSON.stringify(cases.map(([source]) => source))}) {
        try { new vm.Script(source); console.log("[]"); } catch (error) {
          const [, line, carets = ""] = error.stack.split("\\n");
          console.log(JSON.stringify([line, error.message, line.slice(carets.indexOf("^"), carets.lastIndexOf("^") + 1)]));
        }
      }`,
    );
    expect(result.stderr).toBe("");
    expect(result.stdout.trim().split("\n").map((line) => JSON.parse(line))).toEqual(cases);
  }, DEFAULT_TEST_TIMEOUT);

  // Node prints an unhandled rejection with the place where its error was made,
  // as test/parallel/test-node-output-errors.mjs expects. Host Node 26.5 prints
  // the expected values:
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-node-output-errors.mjs
  it("marks where the error of an unhandled rejection was made", async () => {
    const cases: [source: string, report: string[]][] = [
      ['Promise.reject(new Error("x"));', [
        "[eval]:1", 'Promise.reject(new Error("x"));', "               ^", "", "Error: x",
      ]],
      ["(async () => { await 1; null.x; })();", [
        "[eval]:1", "(async () => { await 1; null.x; })();", "                             ^", "",
        "TypeError: Cannot read properties of null (reading 'x')",
      ]],
      // Code that eval compiled has no file name.
      ['Promise.resolve().then(() => eval("null.x"));', [
        "<anonymous_script>:1", "null.x", "     ^", "",
        "TypeError: Cannot read properties of null (reading 'x')",
      ]],
    ];
    for (const [source, report] of cases) {
      const result = await runNode(source);
      expect(result.exitCode).toBe(1);
      expect(result.stderr.split("\n").slice(0, report.length)).toEqual(report);
    }
    const any = await runNode("Promise.any([Promise.reject(1)]);");
    expect(any.exitCode).toBe(1);
    expect(any.stderr).toContain("[AggregateError: All promises were rejected] { [errors]: [ 1 ] }");
  }, DEFAULT_TEST_TIMEOUT);

  // V8 names its own rules for a misplaced await: outside an async function
  // or module body, and in an async function's parameters. Tests such as
  // test-node-output-eval.mjs (eval_typescript.js) match these words:
  // https://github.com/nodejs/node/blob/v26.13.0/deps/v8/src/parsing/parser-base.h
  // Host Node 24.21 prints the expected values.
  it("reports a misplaced await in V8's words", async () => {
    const result = await runNode(
      [
        "const vm = require('vm');",
        "const out = [];",
        "for (const source of ['function f(){ await 1 }', 'x = await y', 'function* g(){ await 1 }', 'async function f(a = await 1){}', 'async function f({a = await 1}){}', 'async function* g(a = await 1){}', 'function f(){ await\\n1 }']) {",
        "  try { new vm.Script(source); out.push('compiled'); } catch (e) { out.push(e.name + ': ' + e.message); }",
        "}",
        "try { eval('await 1'); } catch (e) { out.push('eval ' + e.message); }",
        "try { new Function('await 1'); } catch (e) { out.push('Function ' + e.message); }",
        "console.log(JSON.stringify(out));",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    const outside = "await is only valid in async functions and the top level bodies of modules";
    const parameter = "SyntaxError: Illegal await-expression in formal parameters of async function";
    expect(JSON.parse(result.stdout.trim())).toEqual([
      `SyntaxError: ${outside}`,
      `SyntaxError: ${outside}`,
      `SyntaxError: ${outside}`,
      parameter,
      parameter,
      parameter,
      "compiled",
      `eval ${outside}`,
      `Function ${outside}`,
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // The rest of the parser's errors: the words, and the mark under the token,
  // both as V8 has them. Host Node 24.21 prints the expected values.
  // https://github.com/nodejs/node/blob/v26.13.0/deps/v8/src/common/message-template.h
  it("marks what the parser refuses, and says so in V8's words", async () => {
    const cases = [
      ["'abc", "^^^^", "Invalid or unexpected token"],
      ["0x", "^^", "Invalid or unexpected token"],
      ["1a", "^", "Invalid or unexpected token"],
      ["0777n", "^^^^", "Invalid or unexpected token"],
      ["a # b", "  ^", "Invalid or unexpected token"],
      ["await 1", "^^^^^", "await is only valid in async functions and the top level bodies of modules"],
      ["function f(){ await 1 }", "              ^^^^^", "await is only valid in async functions and the top level bodies of modules"],
      ["async function f(a = await 1){}", "                     ^^^^^", "Illegal await-expression in formal parameters of async function"],
      ["const x;", "      ^", "Missing initializer in const declaration"],
      ["return", "^^^^^^", "Illegal return statement"],
      ["break", "^^^^^", "Illegal break statement"],
      ["continue", "^^^^^^^^", "Illegal continue statement: no surrounding iteration statement"],
      ["function f(a,a){'use strict'}", "             ^", "Duplicate parameter name not allowed in this context"],
      ["'use strict'; with(a){}", "              ^^^^", "Strict mode code may not include a with statement"],
      ["'use strict'; delete x", "                     ^", "Delete of an unqualified identifier in strict mode."],
      ["'use strict'; let static", "                  ^^^^^^", "Unexpected strict mode reserved word"],
      ["'use strict'; function eval(){}", "                       ^^^^", "Unexpected eval or arguments in strict mode"],
      ["class A { constructor(){} constructor(){} }", "                          ^^^^^^^^^^^", "A class may only have one constructor"],
      ["class A { #a; #a }", "              ^^", "Identifier '#a' has already been declared"],
      ["class A extends B { constructor(){ super } }", "                                   ^^^^^", "'super' keyword unexpected here"],
      ["import x from 'y'", "^^^^^^", "Cannot use import statement outside a module"],
      ["import.meta", "       ^^^^", "Cannot use 'import.meta' outside a module"],
      ["function* g(a = yield){}", "                ^^^^^", "Yield expression not allowed in formal parameter"],
      ["try {}", "     ^", "Missing catch or finally after try"],
      ["switch(1){ default: default: }", "                    ^^^^^^^", "More than one default clause in switch statement"],
      ["for await (x of y);", "    ^^^^^", "Unexpected reserved word"],
      ["if (1) let a", "       ^^^", "Lexical declaration cannot appear in a single-statement context"],
      ["function f(...a, b){}", "               ^", "Rest parameter must be last formal parameter"],
      ["a.", "  ", "Unexpected end of input"],
      ["async function f(){ function await(){} let await }", "                             ^^^^^", "Unexpected reserved word"],
      ["/*abc", "^^^^^", "Invalid or unexpected token"],
    ] as const;
    const result = await runNode(
      [
        "const vm = require('vm');",
        `const sources = ${JSON.stringify(cases.map(([source]) => source))};`,
        "console.log(JSON.stringify(sources.map((source) => {",
        "  try { new vm.Script(source, { filename: 'f.js' }); return [source, 'compiled']; }",
        "  catch (e) { return [source, e.stack.split('\\n')[2], e.message]; }",
        "})));",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout.trim())).toEqual(cases);
  }, DEFAULT_TEST_TIMEOUT);

  // Tools size worker pools by os.cpus().length. libuv counts processors in
  // /proc/stat and reads their model from /proc/cpuinfo.
  it("lists the machine's processors in os.cpus()", async () => {
    const result = await runNode(
      [
        "const os = require('os');",
        "const cpus = os.cpus();",
        "console.log(JSON.stringify({ count: cpus.length, parallelism: os.availableParallelism(), last: cpus.at(-1) }));",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    const { count, parallelism, last } = JSON.parse(result.stdout.trim());
    expect(count).toBeGreaterThan(0);
    expect(count).toBe(parallelism);
    expect(last).toMatchObject({ model: "unknown", speed: 0, times: { nice: 0, irq: 0 } });
    // Node itself has run for a while.
    expect(last.times.user + last.times.sys + last.times.idle).toBeGreaterThan(0);
  }, DEFAULT_TEST_TIMEOUT);

  it("reports the machine's memory in the os module", async () => {
    const result = await runNode(
      [
        "const os = require('os');",
        "const [, kib] = /MemTotal:\\s+(\\d+) kB/.exec(require('fs').readFileSync('/proc/meminfo', 'utf8'));",
        "console.log(JSON.stringify({ total: os.totalmem(), free: os.freemem(), available: process.availableMemory(), kib: Number(kib) }));",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    const { total, free, available, kib } = JSON.parse(result.stdout.trim());
    expect(Math.floor(total / 1024)).toBe(kib);
    for (const bytes of [free, available]) {
      expect(bytes).toBeGreaterThan(0);
      expect(bytes).toBeLessThanOrEqual(total);
    }
  }, DEFAULT_TEST_TIMEOUT);

  // V8 ends the process only when its own heap is full. A buffer that does not
  // fit throws, after the garbage has been collected.
  it("throws a RangeError for a buffer that does not fit in memory", async () => {
    const result = await runNode(
      [
        "const makers = {",
        "  ArrayBuffer: () => new ArrayBuffer(1.4e9),",
        "  SharedArrayBuffer: () => new SharedArrayBuffer(1.4e9),",
        "  Uint8Array: () => new Uint8Array(1.4e9),",
        "};",
        "for (const [name, make] of Object.entries(makers)) {",
        "  let error;",
        "  const kept = [];",
        "  try { while (kept.length < 4) kept.push(make()); } catch (caught) { error = caught; }",
        "  console.log(name, String(error));",
        "}",
        "for (const make of Object.values(makers)) for (let i = 0; i < 4; i++) make();",
        "console.log('dropped buffers were collected');",
      ].join("\n"),
    );

    expect(result.stderr).toBe("");
    expect(result.stdout.trim().split("\n")).toEqual([
      "ArrayBuffer RangeError: Array buffer allocation failed",
      "SharedArrayBuffer RangeError: Array buffer allocation failed",
      "Uint8Array RangeError: Array buffer allocation failed",
      "dropped buffers were collected",
    ]);
    expect(result.exitCode).toBe(0);
  }, DEFAULT_TEST_TIMEOUT);

  // When Node's definer declines, V8 still validates the definition against
  // the descriptor the interceptor reports, so a vm global cannot redefine a
  // non-configurable sandbox property; the expected values come from V8.
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-global-property-interceptors.js
  it("refuses to redefine a non-configurable sandbox property as V8 does", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const sandbox = {}",
        "Object.defineProperty(sandbox, 'f', {})",
        "Object.defineProperty(sandbox, 'e', { value: 'e', configurable: true })",
        "vm.createContext(sandbox)",
        "const run = (code) => { try { return vm.runInContext(code, sandbox) } catch (e) { return e.name } }",
        "console.log(JSON.stringify([",
        "  run(\"Reflect.defineProperty(this, 'f', { value: 'newF' })\"),",
        "  run(\"'use strict'; Object.defineProperty(this, 'f', { value: 'newF' }); 'defined'\"),",
        "  run('typeof f'),",
        "  run(\"Reflect.defineProperty(this, 'f', { enumerable: false })\"),",
        "  run(\"Object.defineProperty(this, 'e', { value: 'newE' }); e\"),",
        "  sandbox.e,",
        "]))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([false, "TypeError", "undefined", true, "newE", "newE"]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 words a refused redefinition "Cannot redefine property: <key>",
  // printing strings bare and symbols as Symbol(<description>), and a
  // conflicting global declaration "Identifier '<name>' has already been
  // declared".
  it("reports refused redefinitions and redeclarations in V8's words", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "const redefine = (key) => { const o = {}; Object.defineProperty(o, key, { value: 1 }); try { Object.defineProperty(o, key, { value: 2 }); return 'no throw' } catch (e) { return e.name + ': ' + e.message } }",
        "const sandbox = {}",
        "Object.defineProperty(sandbox, 'f', {})",
        "vm.createContext(sandbox)",
        "let inContext",
        "try { vm.runInContext(\"'use strict'; Object.defineProperty(this, 'f', { value: 'newF' })\", sandbox); inContext = 'no throw' } catch (e) { inContext = e.name + ': ' + e.message }",
        "console.log(JSON.stringify([",
        "  redefine('a'), redefine('we\"ird\\n\\u00e9\\u2603'), redefine(0), redefine(Symbol('s')), redefine(Symbol()),",
        "  redefine(Symbol.for('r')), redefine(Symbol.iterator), inContext,",
        "]))",
        "const declare = (code) => { try { vm.runInContext(code, sandbox); return 'ok' } catch (e) { return e.name + ': ' + e.message } }",
        "console.log(JSON.stringify([declare(\"eval('var f = 1')\"), declare(\"eval('function f() {}')\"), declare('function f() {}')]))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    const [redefinitions, declarations] = result.stdout.trim().split("\n").map((line) => JSON.parse(line));
    expect(declarations).toEqual([
      "ok",
      "TypeError: Identifier 'f' has already been declared",
      "SyntaxError: Identifier 'f' has already been declared",
    ]);
    expect(redefinitions).toEqual([
      "TypeError: Cannot redefine property: a",
      "TypeError: Cannot redefine property: we\"ird\n\u00e9\u2603",
      "TypeError: Cannot redefine property: 0",
      "TypeError: Cannot redefine property: Symbol(s)",
      "TypeError: Cannot redefine property: Symbol()",
      "TypeError: Cannot redefine property: Symbol(r)",
      "TypeError: Cannot redefine property: Symbol(Symbol.iterator)",
      "TypeError: Cannot redefine property: f",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Node's contextify setter declines for a read-only sandbox property. V8
  // (14, in Node 26) then continues OrdinarySet: a prototype setter behaves
  // ordinarily, and the receiver step refuses the sandbox's non-writable
  // property as a redefinition. A strict assignment to the bare name checks
  // the binding's attributes first and fails as a read-only assignment.
  it("refuses assignments to read-only sandbox properties as V8 does", async () => {
    const result = await runNode(
      [
        "'use strict'",
        "const vm = require('node:vm')",
        "const sandbox = {}",
        "vm.createContext(sandbox)",
        "Object.defineProperty(sandbox, 'ro', { value: 1, writable: false, enumerable: true, configurable: true })",
        "Object.defineProperty(sandbox, 'acc', { get() { return 2 }, enumerable: true, configurable: true })",
        "const global = vm.runInContext('this', sandbox)",
        "const assign = (f) => { try { f(); return 'ok' } catch (e) { return e.name + ': ' + e.message } }",
        "console.log(JSON.stringify([",
        "  assign(() => { global.ro = 5 }), assign(() => { global.acc = 5 }),",
        "  vm.runInContext('ro = 6; ro', sandbox),",
        "  vm.runInContext(\"'use strict'; try { ro = 7; 'no throw' } catch (e) { e.message }\", sandbox),",
        "  assign(() => { global.fresh = 1 }), sandbox.fresh, global.ro, global.acc,",
        "  vm.runInContext(\"Object.defineProperty(this, 'x', { value: 42 }); (() => { 'use strict'; try { x = 0; return 'no throw' } catch (e) { return e.message } })()\", sandbox),",
        "  vm.runInContext(\"Object.defineProperty(Object.getPrototypeOf(this), 'q', { set(v) { this.hit = v }, configurable: true }); q = 5; hit\", sandbox),",
        "]))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([
      "TypeError: Cannot redefine property: ro", "ok", 1,
      "Cannot assign to read only property 'ro' of object '[object Object]'", "ok", 1, 1, 2,
      "Cannot assign to read only property 'x' of object '[object Object]'", 5,
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Proxy invariant violations in V8's words. Each SpiderMonkey error number
  // mapped here is raised by one trap only; the expected texts come from V8
  // (Node 26's deps/v8/src/common/message-template.h, checked against a V8
  // run). Errors whose number serves several traps keep SpiderMonkey's text.
  it("reports proxy invariant violations in V8's words", async () => {
    const result = await runNode(
      [
        "'use strict'",
        "const msg = (f) => { try { f(); return 'no throw' } catch (e) { return e.name + ': ' + e.message } }",
        "const P = (target, handler) => new Proxy(target, handler)",
        "const yes = () => true, no = () => false",
        "const nc = (o, k, d) => Object.defineProperty(o, k, { configurable: false, ...d })",
        "console.log(JSON.stringify([",
        "  msg(() => Object.defineProperty(P(Object.preventExtensions({}), { defineProperty: yes }), 'a', { value: 1 })),",
        "  msg(() => Object.defineProperty(P({}, { defineProperty: yes }), 'a', { value: 1, configurable: false })),",
        "  msg(() => Object.defineProperty(P({ a: 1 }, { defineProperty: yes }), 'a', { configurable: false })),",
        "  msg(() => Object.defineProperty(P(nc({}, 'a', { value: 1, writable: true }), { defineProperty: yes }), 'a', { configurable: false, writable: false })),",
        "  msg(() => Object.defineProperty(P(nc({}, 'a', { value: 1, writable: false }), { defineProperty: yes }), 'a', { value: 2 })),",
        "  msg(() => Object.defineProperty(P({}, { defineProperty: no }), Symbol('s'), { value: 1 })),",
        "  msg(() => { delete P({ a: 1 }, { deleteProperty: no }).a }),",
        "  msg(() => { delete P(Object.preventExtensions({ a: 1 }), { deleteProperty: yes }).a }),",
        "  msg(() => Object.getOwnPropertyDescriptor(P({}, { getOwnPropertyDescriptor: () => 1 }), 'a')),",
        "  msg(() => Object.getOwnPropertyDescriptor(P({}, { getOwnPropertyDescriptor: () => ({}) }), 'a')),",
        "  msg(() => Object.getOwnPropertyDescriptor(P({ a: 1 }, { getOwnPropertyDescriptor: () => ({ value: 1, configurable: false }) }), 'a')),",
        "  msg(() => Object.getOwnPropertyDescriptor(P(nc({}, 'a', { value: 1, writable: true }), { getOwnPropertyDescriptor: () => ({ value: 1, writable: false, configurable: false }) }), 'a')),",
        "  msg(() => Object.getOwnPropertyDescriptor(P(nc({}, 'a', { value: 1, writable: false }), { getOwnPropertyDescriptor: () => ({ value: 2, configurable: false }) }), 'a')),",
        "  msg(() => Object.getPrototypeOf(P({}, { getPrototypeOf: () => 1 }))),",
        "  msg(() => Object.getPrototypeOf(P(Object.preventExtensions({}), { getPrototypeOf: () => Array.prototype }))),",
        "  msg(() => Object.keys(P(nc({}, 'a', { value: 1 }), { ownKeys: () => [] }))),",
        "  msg(() => Object.keys(P(Object.preventExtensions({}), { ownKeys: () => ['x'] }))),",
        "  msg(() => Object.keys(P({}, { ownKeys: () => ['a', 'a'] }))),",
        "  msg(() => Object.preventExtensions(P({}, { preventExtensions: yes }))),",
        "  msg(() => Object.preventExtensions(P({}, { preventExtensions: no }))),",
        "  msg(() => { P(nc({}, 'a', { value: 1, writable: false }), { set: yes }).a = 2 }),",
        "  msg(() => { P(nc({}, 'a', { get() {} }), { set: yes }).a = 2 }),",
        "  msg(() => { P({}, { set: no }).a = 2 }),",
        "  msg(() => Object.setPrototypeOf(P(Object.preventExtensions({}), { setPrototypeOf: yes }), Array.prototype)),",
        "  msg(() => Object.defineProperty(nc({}, 'a', { value: 1 }), 'a', { value: 2 })),",
        "  msg(() => Object.defineProperty(P({}, { defineProperty: no }), '\"q\\'', { value: 1 })),",
        "]))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([
      "TypeError: 'defineProperty' on proxy: trap returned truish for adding property 'a'  to the non-extensible proxy target",
      "TypeError: 'defineProperty' on proxy: trap returned truish for defining non-configurable property 'a' which is either non-existent or configurable in the proxy target",
      "TypeError: 'defineProperty' on proxy: trap returned truish for defining non-configurable property 'a' which is either non-existent or configurable in the proxy target",
      "TypeError: 'defineProperty' on proxy: trap returned truish for defining non-configurable property 'a' which cannot be non-writable, unless there exists a corresponding non-configurable, non-writable own property of the target object.",
      "TypeError: 'defineProperty' on proxy: trap returned truish for adding property 'a'  that is incompatible with the existing property in the proxy target",
      "TypeError: 'defineProperty' on proxy: trap returned falsish for property 'Symbol(s)'",
      "TypeError: 'deleteProperty' on proxy: trap returned falsish for property 'a'",
      "TypeError: 'deleteProperty' on proxy: trap returned truish for property 'a' but the proxy target is non-extensible",
      "TypeError: 'getOwnPropertyDescriptor' on proxy: trap returned neither object nor undefined for property 'a'",
      "TypeError: 'getOwnPropertyDescriptor' on proxy: trap reported non-configurability for property 'a' which is either non-existent or configurable in the proxy target",
      "TypeError: 'getOwnPropertyDescriptor' on proxy: trap reported non-configurability for property 'a' which is either non-existent or configurable in the proxy target",
      "TypeError: 'getOwnPropertyDescriptor' on proxy: trap reported non-configurable and non-writable for property 'a' which is non-configurable, writable in the proxy target",
      "TypeError: 'getOwnPropertyDescriptor' on proxy: trap returned descriptor for property 'a' that is incompatible with the existing property in the proxy target",
      "TypeError: 'getPrototypeOf' on proxy: trap returned neither object nor null",
      "TypeError: 'getPrototypeOf' on proxy: proxy target is non-extensible but the trap did not return its actual prototype",
      "TypeError: 'ownKeys' on proxy: trap result did not include 'a'",
      "TypeError: 'ownKeys' on proxy: trap returned extra keys but proxy target is non-extensible",
      "TypeError: 'ownKeys' on proxy: trap returned duplicate entries",
      "TypeError: 'preventExtensions' on proxy: trap returned truish but the proxy target is extensible",
      "TypeError: 'preventExtensions' on proxy: trap returned falsish",
      "TypeError: 'set' on proxy: trap returned truish for property 'a' which exists in the proxy target as a non-configurable and non-writable data property with a different value",
      "TypeError: 'set' on proxy: trap returned truish for property 'a' which exists in the proxy target as a non-configurable and non-writable accessor property without a setter",
      "TypeError: 'set' on proxy: trap returned falsish for property 'a'",
      "TypeError: 'setPrototypeOf' on proxy: trap returned truish for setting a new prototype on the non-extensible proxy target",
      "TypeError: Cannot redefine property: a",
      "TypeError: 'defineProperty' on proxy: trap returned falsish for property '\"q''",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // A detailed measurement reports every other vm context, contextified or
  // not; the expected values come from V8.
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-measure-memory-multi-context.js
  it("measures every vm context as V8 does", async () => {
    const result = await runNode(
      [
        "const vm = require('node:vm')",
        "process.removeAllListeners('warning')",
        "const contexts = [1, 2, 3].map(() => vm.createContext({ data: new Array(100).fill('foo') }))",
        "const plain = vm.createContext(vm.constants.DONT_CONTEXTIFY)",
        "vm.measureMemory({ mode: 'detailed', execution: 'eager' }).then((result) => {",
        "  console.log(JSON.stringify([contexts.length, result.other.length,",
        "    result.other.every((r) => typeof r.jsMemoryEstimate === 'number' && r.jsMemoryRange.length === 2),",
        "    typeof result.current.jsMemoryEstimate, typeof result.total.jsMemoryEstimate, typeof plain]))",
        "})",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([3, 4, true, "number", "number", "object"]);
  }, DEFAULT_TEST_TIMEOUT);

  // A collected vm context destroys Node's native ContextifyContext, whose
  // TracedReference to the context must not touch the finalized global.
  // Long-lived runners such as Jest create and drop contexts repeatedly, and
  // Node's pummel/test-vm-memleak.js collects them in a loop:
  // https://github.com/nodejs/node/blob/v26.13.0/test/pummel/test-vm-memleak.js
  // Host Node 24.22 prints "true".
  it("collects dropped vm contexts as V8 does", async () => {
    const result = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: [
        "node",
        "--expose-gc",
        "-e",
        [
          "const vm = require('vm');",
          "let sandbox = {};",
          "let ctx = vm.createContext(sandbox);",
          "let other = vm.createContext(vm.constants.DONT_CONTEXTIFY);",
          "vm.runInContext('globalThis.x = {}', ctx);",
          "gc();",
          "const ref = new WeakRef(sandbox);",
          "sandbox = ctx = other = null;",
          "setImmediate(() => {",
          "  gc();",
          "  gc();",
          "  console.log(ref.deref() === undefined);",
          "});",
        ].join("\n"),
      ],
    });

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("true");
  }, DEFAULT_TEST_TIMEOUT);

  // V8 collects all available garbage before failing an allocation at the
  // heap cap. Each vm context is a small SpiderMonkey zone that never reaches
  // its own collection trigger, so a capped heap fills with dead contexts.
  // Node's pummel/test-vm-memleak.js creates 1000 of them in 32 MiB:
  // https://github.com/nodejs/node/blob/v26.13.0/test/pummel/test-vm-memleak.js
  // Host Node 24.22 prints "done".
  it("collects garbage before failing at the heap cap as V8 does", async () => {
    const result = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: [
        "node",
        "--max-old-space-size=32",
        "-e",
        "const vm = require('vm'); for (let i = 0; i < 1000; i++) vm.createContext({}); console.log('done');",
      ],
      timeout: DEFAULT_TIMEOUT,
    });

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("done");
  }, DEFAULT_TEST_TIMEOUT);

  // V8 names a frame in code compiled without a filename <anonymous>, as
  // test-vm-basic.js checks for vm.compileFunction:
  // https://github.com/nodejs/node/blob/v26.13.0/deps/v8/src/objects/call-site-info.cc
  // https://github.com/nodejs/node/blob/v26.13.0/test/parallel/test-vm-basic.js
  // Host Node 24.22 prints the expected stacks.
  it("names frames of code without a filename <anonymous> as V8 does", async () => {
    const result = await runNode(
      [
        "const vm = require('vm');",
        "Error.stackTraceLimit = 1;",
        "const out = [];",
        "for (const make of [",
        "  () => vm.compileFunction('throw new Error(\"e\")')(),",
        "  () => vm.compileFunction('throw new Error(\"e\")', [], { lineOffset: 3 })(),",
        "  () => vm.compileFunction('throw new Error(\"e\")', [], { columnOffset: 3 })(),",
        "  () => new vm.Script('throw new Error(\"e\")').runInThisContext(),",
        "]) { try { make(); } catch (e) { out.push(e.stack.split('\\n').pop()); } }",
        "console.log(JSON.stringify(out));",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout.trim())).toEqual([
      "    at <anonymous>:1:7",
      "    at <anonymous>:4:7",
      "    at <anonymous>:1:10",
      "    at evalmachine.<anonymous>:1:7",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 names the failed operation when a property of undefined or null is
  // read or written; SpiderMonkey's report does not, so the bridge reads it
  // from the executing bytecode. Expected texts come from a V8 run.
  it("reports property access on undefined or null in V8's words", async () => {
    const result = await runNode(
      [
        "'use strict'",
        "const msg = (f) => { try { f(); return 'no throw' } catch (e) { return e.name + ': ' + e.message } }",
        "let u, n = null",
        "const s = Symbol('s')",
        "class B { m() { return super.x } }",
        "console.log(JSON.stringify([",
        "  msg(() => u.a),",
        "  msg(() => n.a),",
        "  msg(() => u['a b']),",
        "  msg(() => u[0]),",
        "  msg(() => u[s]),",
        "  msg(() => { u.a = 1 }),",
        "  msg(() => { n[0] = 1 }),",
        "  msg(() => { u[s] = 1 }),",
        "  msg(() => u.a()),",
        "  msg(() => { u.a += 1 }),",
        "  msg(() => { u.a++ }),",
        "  msg(() => { u.a ??= 1 }),",
        "  msg(() => (void 0).a),",
        "  msg(() => null.a),",
        "  msg(() => ({}).x.y),",
        "  msg(() => { ({}).x.y = 2 }),",
        "  msg(() => u['we\"ird\\n']),",
        "  msg(() => { for (let i = 0; i < 2000; i++) { (i < 1999 ? {a: 1} : u).a } }),",
        "]))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([
      "TypeError: Cannot read properties of undefined (reading 'a')",
      "TypeError: Cannot read properties of null (reading 'a')",
      "TypeError: Cannot read properties of undefined (reading 'a b')",
      "TypeError: Cannot read properties of undefined (reading '0')",
      "TypeError: Cannot read properties of undefined (reading 'Symbol(s)')",
      "TypeError: Cannot set properties of undefined (setting 'a')",
      "TypeError: Cannot set properties of null (setting '0')",
      "TypeError: Cannot set properties of undefined (setting 'Symbol(s)')",
      "TypeError: Cannot read properties of undefined (reading 'a')",
      "TypeError: Cannot read properties of undefined (reading 'a')",
      "TypeError: Cannot read properties of undefined (reading 'a')",
      "TypeError: Cannot read properties of undefined (reading 'a')",
      "TypeError: Cannot read properties of undefined (reading 'a')",
      "TypeError: Cannot read properties of null (reading 'a')",
      "TypeError: Cannot read properties of undefined (reading 'y')",
      "TypeError: Cannot set properties of undefined (setting 'y')",
      "TypeError: Cannot read properties of undefined (reading 'we\"ird\n')",
      "TypeError: Cannot read properties of undefined (reading 'a')",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // V8 names the operation that refused a new property on a non-extensible
  // object, and words the BigInt size limit as its own condition; the bridge
  // reads the operation from the executing bytecode. Expected texts come
  // from a V8 run.
  it("reports non-extensible objects and BigInt limits in V8's words", async () => {
    const result = await runNode(
      [
        "'use strict'",
        "const msg = (f) => { try { f(); return 'no throw' } catch (e) { return e.name + ': ' + e.message } }",
        "const s = Symbol('s')",
        "const o = Object.preventExtensions({})",
        "const sealed = Object.seal({ x: 1 })",
        "const frozen = Object.freeze({ x: 1 })",
        "class Base { constructor(target) { return target } }",
        "class Named extends Base { w = 1 }",
        "class Computed extends Base { [s] = 1 }",
        "class Sup { m() { super.w = 1 } }",
        "console.log(JSON.stringify([",
        "  msg(() => { o.w = 1 }),",
        "  msg(() => { o[0] = 1 }),",
        "  msg(() => { o[s] = 1 }),",
        "  msg(() => { o['a b'] = 1 }),",
        "  msg(() => { sealed.w = 1 }),",
        "  msg(() => { frozen.w = 1 }),",
        "  msg(() => new Named(o)),",
        "  msg(() => new Computed(o)),",
        "  msg(() => Sup.prototype.m.call(o)),",
        "  msg(() => { for (let i = 0; i < 2000; i++) { (i < 1999 ? {} : o).w = 1 } }),",
        "  msg(() => 1n << (2n ** 40n)),",
        "  msg(() => 2n ** (2n ** 40n)),",
        "  msg(() => { throw new RangeError('BigInt is too large to allocate') }),",
        "]))",
      ].join("\n"),
    );

    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([
      "TypeError: Cannot add property w, object is not extensible",
      "TypeError: Cannot add property 0, object is not extensible",
      "TypeError: Cannot add property Symbol(s), object is not extensible",
      "TypeError: Cannot add property a b, object is not extensible",
      "TypeError: Cannot add property w, object is not extensible",
      "TypeError: Cannot add property w, object is not extensible",
      "TypeError: Cannot define property w, object is not extensible",
      "TypeError: Cannot define property Symbol(s), object is not extensible",
      "TypeError: Cannot add property w, object is not extensible",
      "TypeError: Cannot add property w, object is not extensible",
      "RangeError: Maximum BigInt size exceeded",
      "RangeError: Maximum BigInt size exceeded",
      "RangeError: BigInt is too large to allocate",
    ]);
  }, DEFAULT_TEST_TIMEOUT);

  // Node generates code for each signature. On Kandelo that is a small shared
  // library, which the loader must accept before any call or callback works.
  it("calls C functions and passes them callbacks through node:ffi", async () => {
    const result = await runNode(
      `const ffi = require("node:ffi");
      const { lib, functions } = ffi.dlopen(null, {
        atoi: { arguments: ["string"], return: "int32" },
        pow: { arguments: ["double", "double"], return: "double" },
        strtoll: { arguments: ["string", "pointer", "int32"], return: "int64" },
        qsort: { arguments: ["buffer", "uint32", "uint32", "function"], return: "void" },
      });
      console.log(functions.atoi("42"), functions.pow(1.5, 2), functions.strtoll("-9007199254740993", null, 10));
      const numbers = Int32Array.of(9, 1, 5, 3);
      let calls = 0;
      const compare = lib.registerCallback({ arguments: ["pointer", "pointer"], return: "int32" }, (a, b) => {
        calls++;
        return ffi.getInt32(a, 0) - ffi.getInt32(b, 0);
      });
      functions.qsort(numbers, numbers.length, 4, compare);
      lib.unregisterCallback(compare);
      lib.close();
      console.log(numbers.join(" "), calls > 0);`,
      DEFAULT_TIMEOUT,
      ["--no-warnings"],
    );
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual(["42 2.25 -9007199254740993n", "1 3 5 9 true"]);
  }, DEFAULT_TEST_TIMEOUT);

  it("writes a trace event for each garbage collection as V8 does", async () => {
    const result = await runNode(
      "globalThis.gc(); globalThis.gc({ type: 'minor' });",
      DEFAULT_TIMEOUT,
      ["--expose-gc", "--trace-event-categories", "v8", "--trace-event-file-pattern=/dev/stdout"],
    );
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    const events = JSON.parse(result.stdout).traceEvents as
      { cat: string; name: string; ph: string; dur: number; args: Record<string, unknown> }[];
    for (const [name, timed] of [["MajorGC", "V8.GCCompactor"], ["MinorGC", "V8.GCScavenger"]]) {
      const timeline = events.filter((event) => event.name === name);
      expect(timeline.length).toBeGreaterThan(0);
      expect(timeline.map(({ cat, ph }) => [cat, ph])).toEqual(
        timeline.map((_, index) => ["devtools.timeline,v8", index % 2 ? "E" : "B"]));
      expect(timeline.every(({ args, ph }) =>
        Number(args[ph === "B" ? "usedHeapSizeBefore" : "usedHeapSizeAfter"]) > 0)).toBe(true);
      const durations = events.filter((event) => event.name === timed);
      expect(durations.map(({ cat, ph }) => [cat, ph])).toEqual(
        Array(timeline.length / 2).fill(["v8", "X"]));
      expect(durations.some(({ dur }) => dur > 0)).toBe(true);
    }
  }, DEFAULT_TEST_TIMEOUT);

  it("shares guest memory with a Node worker and waits for termination", async () => {
    const result = await runNode(
      `
        const { once } = require("node:events");
        const { Worker } = require("node:worker_threads");
        const shared = new SharedArrayBuffer(4);
        const view = new Int32Array(shared);
        const worker = new Worker(
          'const { workerData, parentPort } = require("node:worker_threads"); ' +
          'const view = new Int32Array(workerData); Atomics.store(view, 0, 42); parentPort.postMessage(Atomics.load(view, 0));',
          { eval: true, workerData: shared }
        );
        (async () => {
          const [value] = await once(worker, "message");
          console.log(value, Atomics.load(view, 0));
          await worker.terminate();
          console.log("after-terminate");
        })().catch(error => { console.error(error); process.exitCode = 1; });
      `,
      LONG_TIMEOUT,
    );

    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout.trim().split("\n")).toEqual(["42 42", "after-terminate"]);
  }, LONG_TEST_TIMEOUT);
});
