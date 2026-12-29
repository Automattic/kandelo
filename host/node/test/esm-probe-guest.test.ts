/**
 * Guest acceptance for the upstream Node loader and builtins on SpiderMonkey.
 * Minified ESM fixtures also exercise the shape emitted by standalone bundles.
 */
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive, symlink, writeVfsBinary } from "../../../images/vfs/lib/image-helpers";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

// Inlined fixture contents — kept tiny and minified to match the shape of a
// real bundled Bun/esbuild output (no whitespace between tokens). Written to
// a fresh mkdtempSync temp dir per test run so this test is self-contained:
// previously the fixtures lived only at /tmp/cc-inspect/esm_probe, which is
// uncommitted and does not survive a fresh checkout, so every case silently
// skipped instead of running.
const FIXTURES: Record<string, string> = {
  "a.mjs": 'export const x=42;export function f(){return "hi"}',
  "b.mjs": 'import{x,f}from"/app/a.mjs";export const y=x+1;export function g(){return f()+"!"}',
  "main.cjs":
    '(async()=>{try{const m=await import("/app/b.mjs");console.log("ESMOK",m.y,m.g());}catch(e){console.log("ESMERR",(e&&e.message)||e);}})();',
  "mainmod.mjs": 'import{x}from"/app/a.mjs";console.log("MJSMAIN",x);',
  "a2.mjs": 'import{readFileSync}from"fs";export const ok=typeof readFileSync==="function";',
  "main2.cjs":
    '(async()=>{try{const m=await import("/app/a2.mjs");console.log("BARE",m.ok);}catch(e){console.log("BAREERR",(e&&e.message)||e);}})();',
  "meta.mjs": "export const info=[import.meta.url,import.meta.dirname,import.meta.resolve(\"./a.mjs\")];",
  "mainmeta.cjs":
    '(async()=>{try{const m=await import("/app/meta.mjs");console.log("META",m.info.join("|"));}catch(e){console.log("METAERR",(e&&e.message)||e);}})();',
  "using.mjs":
    "export function run(){class R{[Symbol.dispose](){globalThis.__d=(globalThis.__d||0)+1;}}{using r=new R();}return globalThis.__d;}",
  "mainusing.cjs":
    '(async()=>{try{const m=await import("/app/using.mjs");console.log("USING",m.run());}catch(e){console.log("USINGERR",(e&&e.message)||e);}})();',
  "dep.mjs": "export const v=41;",
  "node_modules/epkg/package.json": '{"type":"module","main":"index.js"}',
  "node_modules/epkg/index.js": 'import{v}from"/app/dep.mjs";export const w=v+1;export default "epkgdefault";',
  // Match a bundled ESM chunk resolving a package relative to its own URL.
  "dynhost.mjs":
    '(async()=>{try{const m=await import("epkg");console.log("DYN",m.w,m.default);}catch(e){console.log("DYNERR",(e&&e.message)||e);}})();',
  "maindyn.cjs":
    '(async()=>{try{await import("/app/dynhost.mjs");}catch(e){console.log("DYNERR",(e&&e.message)||e);}})();',
  // /app is a type:module package so the bare `.js` fixtures below are ES
  // modules (require() must detect this and route through the native loader
  // instead of CJS-wrapping them).
  "package.json": '{"type":"module"}',
  // require() of an ESM .js: returns the module namespace (named + default).
  "e.js": 'export const y=43;export default "edefault";',
  "maincjs.cjs":
    '(()=>{try{const m=require("/app/e.js");console.log("REQ",m.y,m.default);}catch(e){console.log("REQERR",(e&&e.message)||e);}})();',
  // require() of an ESM with top-level await: must throw ERR_REQUIRE_ASYNC_MODULE.
  "tla.js": 'export const z=await Promise.resolve(7);',
  "maintla.cjs":
    '(()=>{try{require("/app/tla.js");console.log("TLA no throw");}catch(e){console.log("TLACODE",e&&e.code,(e&&e.message)||e);}})();',
  // require() and import() of the same path must share ONE native-registry
  // instance (a===b and a shared, single-evaluated counter).
  "counter.js": 'let n=0;export function inc(){return ++n;}',
  "maindedup.cjs":
    '(async()=>{try{const a=require("/app/counter.js");const b=await import("/app/counter.js");console.log("DEDUP",a.inc(),b.inc(),a===b);}catch(e){console.log("DEDUPERR",(e&&e.message)||e);}})();',
  // Reverse order: import() first, THEN require() the same path. This is the
  // dominant real ordering (import() is the common route, require(esm) rare),
  // so lock the symmetry — both directions must hit the one native-registry
  // instance (shared counter, a===b), not just require-then-import.
  "counter2.js": 'let n=0;export function inc(){return ++n;}',
  "maindedup2.cjs":
    '(async()=>{try{const b=await import("/app/counter2.js");const a=require("/app/counter2.js");console.log("DEDUPREV",b.inc(),a.inc(),a===b);}catch(e){console.log("DEDUPREVERR",(e&&e.message)||e);}})();',
  // `path/win32` builtin subpath resolves (Phase C). Cross-platform apps
  // statically import both path variants; the win32 import must resolve even
  // though its methods are only called under win32 guards. Both routes:
  // require("path/win32") and a static `import ... from "path/win32"` inside a
  // native ES module (the exact shape that failed with `can't open
  // //path/win32`). `sep` is the win32 backslash.
  "win32.mjs":
    'import*as w from"path/win32";export const sep=w.sep;export const hasJoin=typeof w.join==="function";',
  "mainwin32.cjs":
    '(async()=>{try{const r=require("path/win32");const m=await import("/app/win32.mjs");console.log("WIN32",r.sep,m.sep,m.hasJoin);}catch(e){console.log("WIN32ERR",(e&&e.message)||e);}})();',
  // Both loaders must canonicalize the symlink to the same module instance.
  "real/counter3.js": 'let n=0;export function inc(){return ++n;}',
  "mainsymdedup.cjs":
    '(async()=>{try{const a=require("/app/lnk/counter3.js");const b=await import("/app/lnk/counter3.js");console.log("SYM",a.inc(),b.inc(),a===b);}catch(e){console.log("SYMERR",(e&&e.message)||e);}})();',
  "mainws.cjs": `
    const assert = require("node:assert/strict");
    assert.equal(WebSocket.OPEN, 1);
    assert.throws(() => new WebSocket("file:///app/socket"), { name: "SyntaxError" });
    console.log("WS OK");
  `,
  "mainzlib.cjs": `
    const assert = require("node:assert/strict");
    const { finished } = require("node:stream/promises");
    const z = require("node:zlib");

    async function readBrotli(input) {
      const stream = z.createBrotliDecompress();
      const chunks = [];
      stream.on("data", chunk => chunks.push(chunk));
      const completion = finished(stream);
      stream.end(input);
      await completion;
      return Buffer.concat(chunks).toString("utf8");
    }

    (async () => {
      assert.equal(z.constants.Z_SYNC_FLUSH, 2);
      assert.equal(z.constants.BROTLI_OPERATION_FLUSH, 1);
      z.createUnzip().destroy();
      assert.equal(await readBrotli(z.brotliCompressSync("hello brotli")), "hello brotli");
      await assert.rejects(() => readBrotli(Buffer.from([1, 2, 3])));
      console.log("ZLIB OK");
    })().catch(error => {
      console.error(error);
      process.exitCode = 1;
    });
  `,
  "cycA.mjs": 'import { createRequire } from "node:module"; createRequire(import.meta.url)("./cycB.mjs");',
  "cycB.mjs": 'import { createRequire } from "node:module"; createRequire(import.meta.url)("./cycA.mjs");',
  "maincyc.cjs": `
    require("node:assert/strict").throws(() => require("./cycA.mjs"), { code: "ERR_REQUIRE_CYCLE_MODULE" });
    console.log("CYCLE OK");
  `,
  "tdzA.mjs": 'import * as B from "./tdzB.mjs"; export const late = "LA"; export const seen = B.readLateEarly;',
  "tdzB.mjs": `
    import * as A from "./tdzA.mjs";
    export let readLateEarly;
    try { readLateEarly = "V:" + A.late; }
    catch (error) { readLateEarly = error.name; }
  `,
  "maintdz.cjs": `
    const A = require("./tdzA.mjs");
    console.log("TDZ", A.seen, A.late);
  `,
  "liveA.mjs": `
    import { read } from "./liveB.mjs";
    export let value = 1;
    export function advance() { value += 1; return read(); }
  `,
  "liveB.mjs": 'import * as A from "./liveA.mjs"; export function read() { return A.value; }',
  "mainlive.cjs": `
    const A = require("./liveA.mjs");
    console.log("LIVE", A.advance(), A.advance());
  `,
  "alink.mjs": 'import { createRequire } from "node:module"; createRequire(import.meta.url)("./blink.mjs"); export const a = "A";',
  "blink.mjs": 'import { a } from "./alink.mjs"; export const usesA = a;',
  "mainlinkcyc.cjs": `
    require("node:assert/strict").throws(() => require("./alink.mjs"), { code: "ERR_REQUIRE_CYCLE_MODULE" });
    console.log("LINK CYCLE OK");
  `,
  "mainvmiso.cjs": '(()=>{try{const vm=require("vm");const ctx=vm.createContext({seed:41});globalThis.__vmOuter=9;const a=vm.runInContext("seed+1",ctx);const b=vm.runInContext("typeof __vmOuter",ctx);console.log("VMISO",a,b);}catch(e){console.log("VMISOERR",(e&&e.name)||"",(e&&e.message)||e);}})();',
  "mainvmctxfy.cjs": '(()=>{try{const vm=require("vm");const sb={};const c=vm.createContext(sb);vm.runInContext("globalThis.made=7",c);console.log("VMCTXFY",sb.made,vm.isContext(c),vm.isContext({}));}catch(e){console.log("VMCTXFYERR",(e&&e.name)||"",(e&&e.message)||e);}})();',
  "mainvmcodegen.cjs": '(()=>{try{const vm=require("vm");const c=vm.createContext({},{codeGeneration:{strings:false}});let r;try{vm.runInContext("eval(\'1\')",c);r="ALLOWED";}catch(e){r="BLOCKED";}console.log("VMCODEGEN",r);}catch(e){console.log("VMCODEGENERR",(e&&e.name)||"",(e&&e.message)||e);}})();',
  "mainvmcb.cjs": '(()=>{try{const vm=require("vm");let got=0;const c=vm.createContext({log:(v)=>{got=v;}});vm.runInContext("log(42)",c);console.log("VMCB",got);}catch(e){console.log("VMCBERR",(e&&e.name)||"",(e&&e.message)||e);}})();',
  "mainvmscript.cjs": '(()=>{try{const vm=require("vm");const s=new vm.Script("base+1");const a=s.runInContext(vm.createContext({base:10}));const b=s.runInContext(vm.createContext({base:20}));console.log("VMSCRIPT",a,b);}catch(e){console.log("VMSCRIPTERR",(e&&e.name)||"",(e&&e.message)||e);}})();',
  "mainvmthrow.cjs": '(()=>{try{const vm=require("vm");let m="";try{vm.runInContext("throw new Error(\'boom\')",vm.createContext({}));}catch(e){m=e.message;}console.log("VMTHROW",m);}catch(e){console.log("VMTHROWERR",(e&&e.name)||"",(e&&e.message)||e);}})();',
  // The frame carries no content size, exercising the streaming decode path.
  "mainzstd.cjs": `
    const assert = require("node:assert/strict");
    const { zstdDecompressSync } = require("node:zlib");
    const frame = Buffer.from("28b52ffd0458b9000068656c6c6f207a7374642066726f6d206b616e64656c6f4e81847f", "hex");
    assert.equal(zstdDecompressSync(frame).toString("utf8"), "hello zstd from kandelo");
    assert.throws(() => zstdDecompressSync(Buffer.from([40, 181, 47, 253, 9, 9, 9, 9])), {
      code: "ZSTD_error_frameParameter_unsupported",
    });
    assert.throws(() => zstdDecompressSync(frame.subarray(0, -6)), { code: "Z_BUF_ERROR" });
    assert.throws(() => zstdDecompressSync(Buffer.alloc(0)), { code: "Z_BUF_ERROR" });
    console.log("ZSTD OK");
  `,
  // Real CSPRNG (M2 Phase N): crypto randomness is backed by /dev/urandom
  // (host_getrandom), NOT Math.random. Asserts two randomBytes calls differ
  // (real entropy), two getRandomValues fills differ, randomFillSync fills a
  // non-constant buffer, randomUUID is a valid v4 and two differ, and
  // randomInt(10,20) stays unbiased within [10,20).
  "maincrypto.cjs":
    '(()=>{try{const c=require("crypto");' +
    'const a=c.randomBytes(32).toString("hex");const b=c.randomBytes(32).toString("hex");' +
    'const gv=new Uint8Array(16);c.getRandomValues(gv);const gv2=new Uint8Array(16);c.getRandomValues(gv2);' +
    'const fb=Buffer.alloc(16);c.randomFillSync(fb);const fbOk=fb.length===16&&!fb.every((x)=>x===fb[0]);' +
    'const u1=c.randomUUID();const u2=c.randomUUID();' +
    'const uuidOk=/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(u1);' +
    'let intOk=true;for(let i=0;i<64;i++){const r=c.randomInt(10,20);if(!Number.isInteger(r)||r<10||r>=20){intOk=false;break;}}' +
    'console.log("CRYPTO",a!==b,Buffer.compare(Buffer.from(gv),Buffer.from(gv2))!==0,fbOk,uuidOk,u1!==u2,intOk);' +
    '}catch(e){console.log("CRYPTOERR",(e&&e.name)||"",(e&&e.message)||e);}})();',
};

function stageFixtures(): string {
  const dir = mkdtempSync(join(tmpdir(), "esm-probe-"));
  for (const [name, content] of Object.entries(FIXTURES)) {
    const dest = join(dir, name);
    mkdirSync(dirname(dest), { recursive: true });
    writeFileSync(dest, content, "utf8");
  }
  return dir;
}

const DIR = stageFixtures();

function image(): Uint8Array | Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(8 * 1024 * 1024);
  ensureDirRecursive(fs, "/app");
  for (const f of Object.keys(FIXTURES)) {
    const sub = dirname(f);
    if (sub !== ".") ensureDirRecursive(fs, `/app/${sub}`);
    writeVfsBinary(fs, `/app/${f}`, new Uint8Array(readFileSync(join(DIR, f))), 0o644);
  }
  // /app/lnk -> /app/real, for the symlink-dedup case (mainsymdedup.cjs).
  symlink(fs, "/app/real", "/app/lnk");
  return fs.saveImage();
}

describe("spidermonkey-node ESM probe", () => {
  const envNode = process.env.WASM_POSIX_ESM_PROBE_NODE;
  const nodeWasm =
    (envNode && existsSync(envNode))
      ? envNode
      : (tryResolveBinary("programs/spidermonkey-node/spidermonkey-node.wasm") ??
        (() => {
          const pkg = join(__dirname, "../../../packages/registry/spidermonkey/bin/node.wasm");
          return existsSync(pkg) ? pkg : null;
        })());
  const ready = nodeWasm != null;

  async function runOne(mainPath: string) {
    const img = await image();
    return runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", mainPath],
      rootfsImage: img,
      useDefaultRootfs: false,
      timeout: 60_000,
    });
  }

  it.runIf(ready)("dynamic import() of a minified ESM graph", async () => {
    const img = await image();
    const r = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", "/app/main.cjs"],
      rootfsImage: img,
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    // eslint-disable-next-line no-console
    console.log("DYN STDOUT:", JSON.stringify(r.stdout.trim()), "STDERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    // Path-specifier native ESM must keep working (regression guard).
    expect(r.stdout).toContain("ESMOK 43 hi!");
  }, 90_000);

  it.runIf(ready)("native ESM resolves a bare Node builtin specifier", async () => {
    const img = await image();
    const r = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", "/app/main2.cjs"],
      rootfsImage: img,
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    // eslint-disable-next-line no-console
    console.log("BARE STDOUT:", JSON.stringify(r.stdout.trim()), "STDERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("BARE true");
  }, 90_000);

  it.runIf(ready)("populates native import.meta url, dirname, and relative resolution", async () => {
    const img = await image();
    const r = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", "/app/mainmeta.cjs"],
      rootfsImage: img,
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    // eslint-disable-next-line no-console
    console.log("META STDOUT:", JSON.stringify(r.stdout.trim()), "STDERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("META file:///app/meta.mjs|/app|file:///app/a.mjs");
  }, 90_000);

  it.runIf(ready)(".mjs main with minified import", async () => {
    const img = await image();
    const r = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", "/app/mainmod.mjs"],
      rootfsImage: img,
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    // eslint-disable-next-line no-console
    console.log("MJSMAIN STDOUT:", JSON.stringify(r.stdout.trim()), "STDERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
  }, 90_000);

  it.runIf(ready)("engine parses and runs `using` (Explicit Resource Management)", async () => {
    const img = await image();
    const r = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", "/app/mainusing.cjs"],
      rootfsImage: img,
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    // eslint-disable-next-line no-console
    console.log("USING STDOUT:", JSON.stringify(r.stdout.trim()), "STDERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("USING 1");
  }, 90_000);

  it.runIf(ready)("dynamic import() of a bare ESM package loads as a module", async () => {
    const img = await image();
    const r = await runCentralizedProgram({
      programPath: nodeWasm!,
      argv: ["node", "/app/maindyn.cjs"],
      rootfsImage: img,
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    // eslint-disable-next-line no-console
    console.log("DYN OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("DYN 42 epkgdefault");
    expect(r.stdout).not.toContain("DYNERR");
  }, 90_000);

  it.runIf(ready)("require() of an ESM .js returns its namespace", async () => {
    const r = await runOne("/app/maincjs.cjs");
    // eslint-disable-next-line no-console
    console.log("REQ OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("REQ 43 edefault");
  }, 90_000);

  it.runIf(ready)("require() of an ESM module with top-level await throws ERR_REQUIRE_ASYNC_MODULE", async () => {
    const r = await runOne("/app/maintla.cjs");
    // eslint-disable-next-line no-console
    console.log("TLA OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("TLACODE ERR_REQUIRE_ASYNC_MODULE");
  }, 90_000);

  it.runIf(ready)("require() and import() of the same path share one instance", async () => {
    const r = await runOne("/app/maindedup.cjs");
    // eslint-disable-next-line no-console
    console.log("DEDUP OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("DEDUP 1 2 true");
  }, 90_000);

  it.runIf(ready)("import() then require() of the same path share one instance", async () => {
    const r = await runOne("/app/maindedup2.cjs");
    // eslint-disable-next-line no-console
    console.log("DEDUPREV OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("DEDUPREV 1 2 true");
  }, 90_000);

  it.runIf(ready)("path/win32 builtin subpath resolves via require and import", async () => {
    const r = await runOne("/app/mainwin32.cjs");
    // eslint-disable-next-line no-console
    console.log("WIN32 OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    // Backslash separator from both routes; join present (approximate win32).
    expect(r.stdout).toContain("WIN32 \\ \\ true");
  }, 90_000);

  it.runIf(ready)("require() and import() through a symlinked dir share one instance", async () => {
    const r = await runOne("/app/mainsymdedup.cjs");
    // eslint-disable-next-line no-console
    console.log("SYM OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("SYM 1 2 true");
  }, 90_000);

  it.runIf(ready)("exposes Node's WebSocket and rejects an invalid URL", async () => {
    const r = await runOne("/app/mainws.cjs");
    // eslint-disable-next-line no-console
    console.log("WS OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("WS OK");
  }, 90_000);

  it.runIf(ready)("exposes zlib constants and streams valid Brotli while rejecting corrupt input", async () => {
    const r = await runOne("/app/mainzlib.cjs");
    // eslint-disable-next-line no-console
    console.log("ZLIB OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("ZLIB OK");
  }, 90_000);

  it.runIf(ready)("reports ERR_REQUIRE_CYCLE_MODULE for an immediate require(esm) cycle", async () => {
    const r = await runOne("/app/maincyc.cjs");
    // eslint-disable-next-line no-console
    console.log("CYC OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.exitCode, r.stderr).toBe(0);
    expect(r.stdout).toContain("CYCLE OK");
  }, 90_000);

  it.runIf(ready)("reports a temporal dead zone when a static import cycle reads an uninitialized binding", async () => {
    const r = await runOne("/app/maintdz.cjs");
    // eslint-disable-next-line no-console
    console.log("TDZ OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("TDZ ReferenceError LA");
  }, 90_000);

  it.runIf(ready)("keeps namespace bindings live in a static import cycle", async () => {
    const r = await runOne("/app/mainlive.cjs");
    // eslint-disable-next-line no-console
    console.log("LIVE OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("LIVE 2 3");
  }, 90_000);

  it.runIf(ready)("reports ERR_REQUIRE_CYCLE_MODULE for require(esm) with a static back-edge", async () => {
    const r = await runOne("/app/mainlinkcyc.cjs");
    // eslint-disable-next-line no-console
    console.log("LINKCYC OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.exitCode, r.stderr).toBe(0);
    expect(r.stdout).toContain("LINK CYCLE OK");
  }, 90_000);

  it.runIf(ready)("vm: real isolation + reads sandbox", async () => {
    const r = await runOne("/app/mainvmiso.cjs");
    // eslint-disable-next-line no-console
    console.log("VMISO OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("VMISO 42 undefined");
  }, 90_000);
  it.runIf(ready)("vm: contextify mirrors globals to sandbox + isContext", async () => {
    const r = await runOne("/app/mainvmctxfy.cjs");
    // eslint-disable-next-line no-console
    console.log("VMCTXFY OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("VMCTXFY 7 true false");
  }, 90_000);
  it.runIf(ready)("vm: codeGeneration:false blocks eval inside", async () => {
    const r = await runOne("/app/mainvmcodegen.cjs");
    // eslint-disable-next-line no-console
    console.log("VMCODEGEN OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("VMCODEGEN BLOCKED");
  }, 90_000);
  it.runIf(ready)("vm: run code calls a sandbox callback", async () => {
    const r = await runOne("/app/mainvmcb.cjs");
    // eslint-disable-next-line no-console
    console.log("VMCB OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("VMCB 42");
  }, 90_000);
  it.runIf(ready)("vm: one Script reused across two contexts", async () => {
    const r = await runOne("/app/mainvmscript.cjs");
    // eslint-disable-next-line no-console
    console.log("VMSCRIPT OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("VMSCRIPT 11 21");
  }, 90_000);
  it.runIf(ready)("vm: thrown error propagates to caller", async () => {
    const r = await runOne("/app/mainvmthrow.cjs");
    // eslint-disable-next-line no-console
    console.log("VMTHROW OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("VMTHROW boom");
  }, 90_000);

  it.runIf(ready)("decodes a known Zstandard frame and rejects malformed, incomplete, and empty input", async () => {
    const r = await runOne("/app/mainzstd.cjs");
    // eslint-disable-next-line no-console
    console.log("ZSTD OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("ZSTD OK");
  }, 90_000);

  it.runIf(ready)("real CSPRNG: crypto randomness uses /dev/urandom, not Math.random", async () => {
    const r = await runOne("/app/maincrypto.cjs");
    // eslint-disable-next-line no-console
    console.log("CRYPTO OUT:", JSON.stringify(r.stdout.trim()), "ERR:", r.stderr.trim().split("\n").slice(-6).join(" | "));
    expect(r.stdout).toContain("CRYPTO true true true true true true");
  }, 90_000);
});
