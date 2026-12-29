/**
 * Node code and tests match V8's wording for four engine errors: a strict
 * assignment to a getter-only accessor, which names the object that owns
 * the accessor, a strict delete of a non-configurable property, which
 * names the target, a strict assignment to a read-only property, which
 * names the receiver, and a rejected ArrayBuffer or SharedArrayBuffer length.
 * The expected lines were recorded from Node 24 (V8).
 * Upstream tests: parallel/test-whatwg-url-custom-properties,
 * parallel/test-process-exit-code-validation, parallel/test-navigator and
 * sequential/test-buffer-creation-regression.
 */
import { existsSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive, writeVfsBinary } from "../../../images/vfs/lib/image-helpers";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

const MAIN = String.raw`'use strict';
const show = (label, f) => {
  try { console.log(label, 'NO THROW', f()); }
  catch (e) { console.log(label, e.constructor.name + ': ' + e.message); }
};
show('url', () => { new URL('http://a/').origin = 'x'; });
show('plain', () => { const o = { get x() { return 1; } }; o.x = 2; });
class Foo { get y() { return 1; } }
show('class', () => { new Foo().y = 2; });
show('symbol', () => { const o = { get [Symbol('s')]() { return 1; } }; o[Object.getOwnPropertySymbols(o)[0]] = 2; });
show('static', () => { class A { static get z() { return 1; } } A.z = 2; });
show('nullproto', () => { const o = Object.create(null, { w: { get() {} } }); o.w = 1; });
show('error', () => { const e = new RangeError('boom'); Object.defineProperty(e, 'q', { get() {} }); e.q = 1; });
show('tagged', () => { const o = { [Symbol.toStringTag]: 'Thing', get t() {} }; o.t = 1; });
show('index', () => { const o = Object.defineProperty({}, 3, { get() {} }); o[3] = 1; });
show('reflect', () => Reflect.set({ get r() {} }, 'r', 1));
show('delete', () => { delete Object.freeze({ a: 1 }).a; });
show('length', () => { delete [].length; });
show('delsymbol', () => { const s = Symbol('s'); delete Object.defineProperty({}, s, { value: 1 })[s]; });
show('delindex', () => { delete Object.freeze([1])[0]; });
show('delclass', () => { class Foo {} const f = Object.defineProperty(new Foo(), 'k', { value: 1 }); delete f.k; });
show('exitcode', () => { delete process.exitCode; });
// A sloppy delete and Reflect.deleteProperty report failure without throwing.
show('sloppy', () => Function('return delete Object.freeze({ a: 1 }).a')());
show('reflectdel', () => Reflect.deleteProperty(Object.freeze({ a: 1 }), 'a'));
show('readonly', () => { Object.freeze({ a: 1 }).a = 2; });
show('roindex', () => { Object.freeze([1])[0] = 2; });
show('rosymbol', () => { const s = Symbol('s'); Object.freeze({ [s]: 1 })[s] = 2; });
show('roclass', () => { class Bar {} const b = Object.defineProperty(new Bar(), 'k', { value: 1 }); b.k = 2; });
show('rofunction', () => { const f = function f() {}; Object.defineProperty(f, 'q', { value: 1 }); f.q = 2; });
// An inherited read-only property names the receiver.
show('roinherited', () => { const o = Object.create(Object.freeze({ p: 1 })); o.p = 2; });
show('romath', () => { Math.PI = 3; });
show('rosloppy', () => Function('const o = Object.freeze({ a: 1 }); o.a = 2; return o.a')());
show('roreflect', () => Reflect.set(Object.freeze({ a: 1 }), 'a', 2));
show('ab', () => new ArrayBuffer(2 ** 53));
show('abmax', () => new ArrayBuffer(1, { maxByteLength: 2 ** 53 }));
show('sab', () => new SharedArrayBuffer(2 ** 53));
show('sabmax', () => new SharedArrayBuffer(1, { maxByteLength: 2 ** 53 }));
show('negative', () => new ArrayBuffer(-1));
show('overmax', () => new SharedArrayBuffer(2, { maxByteLength: 1 }));
// An error thrown while converting the argument is not about the length.
show('valueof', () => new ArrayBuffer({ valueOf() { throw new RangeError('mine'); } }));
// The stack header shows the same text.
try { new URL('http://a/').origin = 'x'; } catch (e) { console.log('stack', e.stack.split('\n')[0]); }
`;

const EXPECTED = [
  "url TypeError: Cannot set property origin of [object URL] which has only a getter",
  "plain TypeError: Cannot set property x of #<Object> which has only a getter",
  "class TypeError: Cannot set property y of #<Foo> which has only a getter",
  "symbol TypeError: Cannot set property Symbol(s) of #<Object> which has only a getter",
  "static TypeError: Cannot set property z of class A { static get z() { return 1; } } which has only a getter",
  "nullproto TypeError: Cannot set property w of [object Object] which has only a getter",
  "error TypeError: Cannot set property q of RangeError: boom which has only a getter",
  "tagged TypeError: Cannot set property t of #<Object> which has only a getter",
  "index TypeError: Cannot set property 3 of #<Object> which has only a getter",
  "reflect NO THROW false",
  "delete TypeError: Cannot delete property 'a' of #<Object>",
  "length TypeError: Cannot delete property 'length' of [object Array]",
  "delsymbol TypeError: Cannot delete property 'Symbol(s)' of #<Object>",
  "delindex TypeError: Cannot delete property '0' of [object Array]",
  "delclass TypeError: Cannot delete property 'k' of #<Foo>",
  "exitcode TypeError: Cannot delete property 'exitCode' of #<process>",
  "sloppy NO THROW false",
  "reflectdel NO THROW false",
  "readonly TypeError: Cannot assign to read only property 'a' of object '#<Object>'",
  "roindex TypeError: Cannot assign to read only property '0' of object '[object Array]'",
  "rosymbol TypeError: Cannot assign to read only property 'Symbol(s)' of object '#<Object>'",
  "roclass TypeError: Cannot assign to read only property 'k' of object '#<Bar>'",
  "rofunction TypeError: Cannot assign to read only property 'q' of function 'function f() {}'",
  "roinherited TypeError: Cannot assign to read only property 'p' of object '#<Object>'",
  "romath TypeError: Cannot assign to read only property 'PI' of object '#<Object>'",
  "rosloppy NO THROW 1",
  "roreflect NO THROW false",
  "ab RangeError: Invalid array buffer length",
  "abmax RangeError: Invalid array buffer max length",
  "sab RangeError: Invalid array buffer length",
  "sabmax RangeError: Invalid array buffer max length",
  "negative RangeError: Invalid array buffer length",
  "overmax RangeError: Invalid array buffer max length",
  "valueof RangeError: mine",
  "stack TypeError: Cannot set property origin of [object URL] which has only a getter",
];

function stage(): Uint8Array | Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(1024 * 1024);
  ensureDirRecursive(fs, "/app");
  writeVfsBinary(fs, "/app/main.cjs", new TextEncoder().encode(MAIN), 0o644);
  return fs.saveImage();
}

describe("Node engine diagnostics", () => {
  const nodeWasm = tryResolveBinary("programs/spidermonkey-node/spidermonkey-node.wasm");
  it.runIf(nodeWasm != null && existsSync(nodeWasm!))(
    "match V8's getter-only, delete, read-only and ArrayBuffer length messages",
    async () => {
      const r = await runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", "/app/main.cjs"],
        rootfsImage: await stage(),
        useDefaultRootfs: false,
        timeout: 60_000,
      });
      expect(r.stderr).not.toContain("FATAL ERROR");
      expect(r.stdout.trimEnd().split("\n")).toEqual(EXPECTED);
      expect(r.exitCode).toBe(0);
    },
    90_000,
  );
});
