// @ts-check
// Generate what other languages need of Kandelo's Rust definitions when the
// Rust sources changed: the host's TypeScript constants and the C headers of
// libc, the SDK glue, the GPU stream and the shared-memory helpers.
//
// They are build outputs, not tracked files. Every tool that loads the host's
// source calls ensureBindings() from its config, and the libc build runs this
// file, so a fresh checkout or an edited constant needs no separate step. An
// up-to-date checkout costs one hash of the sources; otherwise `xtask
// bindings` writes the files.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync, renameSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../..");

/** What the generator reads: the crates that define the constants, and the
 * code that writes them. host/test/bindings.test.ts checks this list. */
export const BINDING_SOURCES = [
  "crates/kgpu-stream/src",
  "crates/program-abi/src",
  "crates/runtime-core/src",
  "crates/shared/src",
  "tools/xtask/src/dump_abi.rs",
  "tools/xtask/src/bindings.rs",
  "tools/xtask/src/program_extensions.rs",
];
// The generated files' paths and a fingerprint of them and their sources.
// Outside host/src, which is a package build input: the stamp changes when the
// generated files need not.
const STAMP = "host/.bindings-stamp";

/** @param {string} root @param {string} path @returns {string[]} */
function filesUnder(root, path) {
  const absolute = join(root, path);
  if (!statSync(absolute).isDirectory()) return [path];
  return readdirSync(absolute).sort().flatMap(name => filesUnder(root, `${path}/${name}`));
}

/** @param {string} root @param {string[]} outputs */
function fingerprint(root, outputs) {
  const hash = createHash("sha256");
  for (const path of [...BINDING_SOURCES.flatMap(source => filesUnder(root, source)), ...outputs]) {
    const bytes = readFileSync(join(root, path));
    hash.update(`${path}\0${bytes.length}\0`).update(bytes);
  }
  return hash.digest("hex");
}

/** @param {string} root */
export function bindingsAreCurrent(root) {
  if (!existsSync(join(root, STAMP))) return false;
  const [recorded, ...outputs] = readFileSync(join(root, STAMP), "utf8").trimEnd().split("\n");
  return outputs.length > 0 && outputs.every(path => existsSync(join(root, path))) &&
    recorded === fingerprint(root, outputs);
}

/**
 * @param {string} command
 * @param {string[]} args
 * @param {string} root
 */
function run(command, args, root) {
  const result = spawnSync(command, args, {
    cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"],
  });
  if (result.error || result.status !== 0) {
    throw new Error(
      `Could not generate the C headers and host constants: ${command} ${args.join(" ")} ` +
      `${result.error ? `did not start (${result.error.message})` : `exited with ${result.status}`}. ` +
      "They are built from Kandelo's Rust sources, which needs Nix or a Rust toolchain.",
    );
  }
  return result.stdout.trim();
}

export function ensureBindings(root = repoRoot) {
  if (bindingsAreCurrent(root)) return;
  console.error("Generating the C headers and the host's constants from Rust...");
  const xtask = run("bash", [join(root, "scripts/prepare-xtask.sh")], root);
  const outputs = run(xtask, ["bindings"], root).split("\n");
  // Whole or absent: builds may run this at the same time.
  const stage = join(root, `${STAMP}.${process.pid}`);
  writeFileSync(stage, `${[fingerprint(root, outputs), ...outputs].join("\n")}\n`);
  renameSync(stage, join(root, STAMP));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) ensureBindings();
