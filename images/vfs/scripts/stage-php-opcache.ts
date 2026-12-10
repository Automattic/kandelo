/** Run PHP against a build snapshot and stage the cache tree for image assembly. */
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { CACHE_DIR, prewarmOpcache } from "./opcache-prewarm";
import { loadBuildGuestImage } from "./build-guest-image";

const [input, php, phpFpm, kernel, output, sourceRoot, seed, ...extra] = process.argv.slice(2);
if (!input || !php || !phpFpm || !kernel || !output || !sourceRoot || seed === undefined || extra.length) {
  throw new Error("Usage: stage-php-opcache.ts IMAGE PHP.wasm PHP-FPM.wasm KERNEL.wasm OUTPUT-DIR SOURCE-ROOT SEED");
}
if (!/^\d+$/.test(seed) || !Number.isSafeInteger(Number(seed))) {
  throw new Error("The PHP cache seed must be a non-negative integer");
}
const fs = loadBuildGuestImage(input);
const { uid, gid } = fs.lstat(CACHE_DIR);
await prewarmOpcache(fs, {
  sourceRoots: [sourceRoot],
  label: "staged PHP cache",
  cacheOwner: { uid, gid },
  determinismSeed: Number(seed),
  programs: {
    php: new Uint8Array(readFileSync(php)),
    phpFpm: new Uint8Array(readFileSync(phpFpm)),
    kernel: new Uint8Array(readFileSync(kernel)),
  },
});

function stage(path: string, destination: string): void {
  const { mode, deferred } = fs.lstat(path);
  if (!deferred && (mode & 0o170000) === 0o100000) {
    writeFileSync(destination, fs.readFile(path));
  } else if ((mode & 0o170000) === 0o040000) {
    mkdirSync(destination, { recursive: true });
    for (const name of fs.readDirNames(path)) {
      if (name !== "." && name !== "..") stage(`${path}/${name}`, join(destination, name));
    }
  } else {
    throw new Error(`Expected a resident PHP cache file or directory at ${path}`);
  }
}
stage(CACHE_DIR, output);
