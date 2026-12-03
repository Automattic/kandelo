"use strict";
// Kandelo bun-run bootstrap: extract (cached) + run a Bun executable on spidermonkey-node.
const cp = require("node:child_process");
const fs = require("node:fs");
const { registerHooks } = require("node:module");
const { fileURLToPath } = require("node:url");

const CACHE_ROOT = "/var/cache/kandelo/bun-run"; // volatile; never persisted (see spec)

function fail(msg, code) { process.stderr.write("bun-run: " + msg + "\n"); process.exit(code || 1); }

const binary = process.argv[2];
if (!binary) fail("usage: bun-run <bun-executable> [args...]", 2);
const appArgs = process.argv.slice(3);

// 1. Extract (cache-aware). One-shot; works with synchronous child_process today.
const r = cp.spawnSync("/usr/bin/bun-extract", ["--prepare", binary, CACHE_ROOT], {
  encoding: "utf8",
  stdio: ["ignore", "pipe", "inherit"],
});
const rStdout = String(r.stdout || "");
if (r.status !== 0) fail("extract failed (exit " + r.status + "); see stderr above", 1);
const entry = (rStdout.match(/^ENTRY=(.+)$/m) || [])[1];
if (!entry) fail("could not determine entry point (not a Bun executable?)", 1);

// Bun's manifest class takes precedence over the extracted file's extension.
const cache = (rStdout.match(/^CACHE=(.+)$/m) || [])[1];
if (cache) {
  let loaders;
  try {
    loaders = JSON.parse(fs.readFileSync(cache + "/manifest.json", "utf8"))?.loaders;
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
  }
  const byPath = new Map(Object.entries(loaders ?? {}).map(([path, loader]) => [cache + "/" + path, loader]));
  if (byPath.size) {
    registerHooks({
      resolve(specifier, context, nextResolve) {
        const result = nextResolve(specifier, context);
        if (result.url.startsWith("file:") && byPath.get(fileURLToPath(result.url)) === "napi") {
          throw new Error(specifier + ": Bun native Node addons (.node) are unsupported");
        }
        return result;
      },
      load(url, context, nextLoad) {
        if (!url.startsWith("file:")) return nextLoad(url, context);
        const path = fileURLToPath(url);
        const loader = byPath.get(path);
        let expression;
        switch (loader) {
          case "file":
            expression = JSON.stringify(path);
            break;
          case "text":
            expression = JSON.stringify(fs.readFileSync(path, "utf8"));
            break;
          case "json":
            expression = "JSON.parse(" + JSON.stringify(fs.readFileSync(path, "utf8")) + ")";
            break;
          default:
            return nextLoad(url, context);
        }
        return { format: "commonjs", shortCircuit: true, source: "module.exports = " + expression };
      },
    });
  }
}

// 2. Thin Bun-global shim. Unimplemented members throw named errors (never silent).
const ni = (name) => () => { throw new Error("Bun." + name + " not implemented (Kandelo bun-run shim)"); };
globalThis.__breq = (id) =>
  require(typeof id === "string" && id.indexOf("file://") === 0 ? fileURLToPath(id) : id);
globalThis.Bun = {
  version: (process.versions && process.versions.node) || "0",
  isStandaloneExecutable: false,
  which(cmd) { try { const o = cp.spawnSync("sh", ["-lc", "command -v " + cmd], { encoding: "utf8" }); return String(o.stdout || "").trim() || null; } catch (_) { return null; } },
  file(p) { return { text: () => fs.promises.readFile(p, "utf8"), arrayBuffer: () => fs.promises.readFile(p), exists: () => Promise.resolve(fs.existsSync(p)) }; },
  write() { return ni("write")(); },
  spawn: ni("spawn"), serve: ni("serve"),
  stringWidth: (s) => String(s).length,
  stripANSI: (s) => String(s).replace(/\x1b\[[0-9;]*m/g, ""),
  // Use Node's native Zstandard decompressor for Bun's API.
  zstdDecompressSync: (bytes) => require("node:zlib").zstdDecompressSync(bytes),
  zstdDecompress: (bytes) => Promise.resolve(require("node:zlib").zstdDecompressSync(bytes)),
  gc() {}, deepEquals: (a, b) => JSON.stringify(a) === JSON.stringify(b),
};

// 3. Present the app with its own argv, then load it natively.
process.argv = [process.argv[0], entry].concat(appArgs);
import(entry).catch((e) => fail((e && (e.stack || e.message)) || String(e), 1));
