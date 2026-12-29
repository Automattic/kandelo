/**
 * Runs an extracted standalone Bun executable in the Kandelo Node guest,
 * using the extractor's real loader manifest and the bootstrap's real hooks.
 */
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { existsSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

function buildFixture(): Uint8Array {
  const TRAILER = Buffer.from("\n---- Bun! ----\n", "latin1");
  // [module name, contents, Bun loader byte, module format]
  const mods: Array<[string, string, number, number]> = [
    ["/$bunfs/root/cli", `
      import assert from "node:assert/strict";
      import { readFileSync } from "node:fs";
      import { createRequire } from "node:module";
      import { fileURLToPath } from "node:url";
      import { tag } from "/$bunfs/root/chunk-a.js";

      const require = createRequire(import.meta.url);
      assert.equal(require("./preamble.js"), "#! asset\\n# heading\\n");
      assert.equal(__breq("/$bunfs/root/preamble.js"), "#! asset\\n# heading\\n");
      const path = require("./blob.zst");
      assert.equal(path, fileURLToPath(new URL("./blob.zst", import.meta.url)));
      assert.equal(readFileSync(path, "utf8"), "plain bytes");
      assert.deepEqual(require("./data.txt"), JSON.parse('{"__proto__":{"literal":1}}'));
      assert.equal(require("./plain.cjs").ok, 42);
      assert.throws(() => require("./native.node"), /Bun native Node addons/);
      const frame = Buffer.from("28b52ffd0458b9000068656c6c6f207a7374642066726f6d206b616e64656c6f4e81847f", "hex");
      assert.equal(Buffer.from(Bun.zstdDecompressSync(frame)).toString(), "hello zstd from kandelo");
      console.log("BUNRUN tag=" + tag + " ver=" + Bun.version + " args=" + process.argv.slice(2).join(","));
    `, 1, 1],
    ["/$bunfs/root/chunk-a.js", 'export const tag = "ok";', 1, 1],
    ["/$bunfs/root/preamble.js", "#! asset\n# heading\n", 13, 0],
    ["/$bunfs/root/blob.zst", "plain bytes", 5, 0],
    ["/$bunfs/root/data.txt", '{"__proto__":{"literal":1}}', 6, 0],
    ["/$bunfs/root/plain.cjs", "module.exports = { ok: 42 };", 1, 2],
    ["/$bunfs/root/native.node", "not an addon", 10, 0],
  ];
  const parts: Buffer[] = [];
  let len = 0;
  const sp: Array<{ no: number; nl: number; co: number; cl: number; loader: number; format: number }> = [];
  for (const [name, cont, loader, format] of mods) {
    const nb = Buffer.from(name, "latin1");
    const cb = Buffer.from(cont, "latin1");
    const no = len; parts.push(nb); len += nb.length;
    const co = len; parts.push(cb); len += cb.length;
    sp.push({ no, nl: nb.length, co, cl: cb.length, loader, format });
  }
  const modOff = len;
  for (const s of sp) {
    const rec = Buffer.alloc(52);
    rec.writeUInt32LE(s.no, 0); rec.writeUInt32LE(s.nl, 4);
    rec.writeUInt32LE(s.co, 8); rec.writeUInt32LE(s.cl, 12);
    // sourcemap/bytecode/module_info/bytecode_origin_path = 0
    rec[48] = 1; // encoding Latin1
    rec[49] = s.loader;
    rec[50] = s.format;
    rec[51] = 0; // side
    parts.push(rec); len += 52;
  }
  const modLen = len - modOff;
  const byteCount = len; // Offsets sits at base+byteCount
  const off = Buffer.alloc(32);
  off.writeUInt32LE(byteCount, 0); off.writeUInt32LE(0, 4); // u64 byte_count
  off.writeUInt32LE(modOff, 8); off.writeUInt32LE(modLen, 12);
  off.writeUInt32LE(0, 16); // entry_point_id = 0 ("cli")
  // compile_exec_argv_ptr (8) + flags (4) = 0
  parts.push(off); parts.push(TRAILER);
  return Buffer.concat(parts);
}

describe("bun-run bootstrap (extract -> run) on spidermonkey-node", () => {
  const extractWasm = tryResolveBinary("programs/bun-extract.wasm");
  const nodeWasm = tryResolveBinary("programs/spidermonkey-node/spidermonkey-node.wasm");
  const ready = extractWasm != null && existsSync(extractWasm!)
    && nodeWasm != null && existsSync(nodeWasm!);

  it.runIf(ready)(
    "runs a standalone executable with embedded assets, Bun APIs, and its own argv",
    async () => {
      const dir = mkdtempSync(join(tmpdir(), "bun-run-"));
      const fixture = join(dir, "fixture.bin");
      writeFileSync(fixture, buildFixture());

      const result = await runCentralizedProgram({
        programPath: nodeWasm!,
        argv: ["node", "/usr/lib/kandelo/bun-run.js", "/prog.bun", "hello", "--flag"],
        env: ["PATH=/usr/bin:/bin", "HOME=/root"],
        execPrograms: new Map([
          ["/usr/lib/kandelo/bun-run.js", join(__dirname, "../../../runtime/bun-run/bun-run.js")],
          ["/usr/bin/bun-extract", extractWasm!],
          ["/prog.bun", fixture],
        ]),
        useDefaultRootfs: false,
        timeout: 60_000,
      });

      // eslint-disable-next-line no-console
      console.log("STDOUT:", result.stdout.trim());
      // eslint-disable-next-line no-console
      console.log("STDERR:", result.stderr.trim().split("\n").slice(-40).join("\n"));

      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stdout).toMatch(/^BUNRUN tag=ok ver=\d+\.\d+\.\d+/m);
      expect(result.stdout).toContain("args=hello,--flag");
    },
    75_000,
  );
});
