#!/usr/bin/env -S npx tsx
/** Package upstream npm and the native Node helpers as separate lazy ZIPs.
 * Each library package derives the grouped variant of its side module as a
 * declared output beside it, lib/libfoo-shared.wasm
 * (tools/xtask/src/shared_memory_side_modules.rs); the native ZIP installs it
 * at the content address, the SHA-256 of the ordinary library bytes.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const [npmSource, nativeZip, npmZip, amaro, amaroGrouped, undici, undiciGrouped] = process.argv.slice(2);
if (!npmSource || !nativeZip || !npmZip || !amaro || !amaroGrouped || !undici || !undiciGrouped) {
  throw new Error("usage: build-node-zip.ts NPM_SOURCE NATIVE_ZIP NPM_ZIP AMARO AMARO_GROUPED UNDICI UNDICI_GROUPED");
}
const pkg = JSON.parse(readFileSync(join(npmSource, "package.json"), "utf8"));
if (pkg.name !== "npm" || pkg.version !== "11.20.0") {
  throw new Error("Expected npm 11.20.0 bundled with Node 26.13.0");
}

const helper = fileURLToPath(new URL("./create-deterministic-zip.sh", import.meta.url));
const work = mkdtempSync(join(process.env.WASM_POSIX_DEP_WORK_DIR || tmpdir(), "node-zip."));
const native = join(work, "native");
const npm = join(work, "npm");
try {
  mkdirSync(join(native, "bin"), { recursive: true });
  mkdirSync(join(native, "lib"));
  // The image writer installs this link eagerly from the ZIP index. Following
  // it can fetch the standalone interpreter before either ZIP is downloaded.
  symlinkSync("spidermonkey-node", join(native, "bin/node"));
  for (const [ordinary, grouped] of [[amaro, amaroGrouped], [undici, undiciGrouped]]) {
    const library = join(native, "lib", basename(ordinary));
    copyFileSync(ordinary, library);
    chmodSync(library, 0o755);

    // The loader addresses each grouped translation by the ordinary library's
    // SHA-256. The resolver validated that the variant's layout names these
    // library bytes; the kernel admits it again at dlopen.
    if (!existsSync(grouped)) throw new Error(`grouped variant of ${ordinary} is missing at ${grouped}`);
    const digest = createHash("sha256").update(readFileSync(ordinary)).digest("hex");
    const destination = join(native, "libexec/kandelo/memory-group", digest);
    mkdirSync(destination, { recursive: true });
    const program = join(destination, "program.wasm");
    copyFileSync(grouped, program);
    chmodSync(program, 0o755);
  }
  execFileSync("bash", [helper, native, nativeZip], { stdio: "inherit" });

  mkdirSync(join(npm, "bin"), { recursive: true });
  mkdirSync(join(npm, "lib"));
  cpSync(npmSource, join(npm, "lib/npm"), {
    recursive: true,
    verbatimSymlinks: true,
    filter: (path) => {
      const rel = relative(npmSource, path);
      // The separate npm-docs archive owns the upstream pages.
      return !["man", "docs"].some((dir) => rel === dir || rel.startsWith(dir + "/"));
    },
  });
  makeDirectoriesWritable(npm);
  symlinkSync("../lib/npm/bin/npm-cli.js", join(npm, "bin/npm"));
  symlinkSync("../lib/npm/bin/npx-cli.js", join(npm, "bin/npx"));
  execFileSync("bash", [helper, npm, npmZip], { stdio: "inherit" });
} finally {
  makeDirectoriesWritable(work);
  rmSync(work, { recursive: true, force: true });
}

// The resolver seals source trees read-only. Restore write permission only
// on our private copy so we can remove it after staging.
function makeDirectoriesWritable(directory: string): void {
  chmodSync(directory, 0o755);
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    if (entry.isDirectory()) makeDirectoriesWritable(join(directory, entry.name));
  }
}
