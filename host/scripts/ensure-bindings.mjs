// @ts-check
// Generate the host's TypeScript constants when their Rust sources changed.
//
// host/src/generated/abi.ts and program-extensions.ts are build outputs, not
// tracked files. Every tool that loads the host's source calls
// ensureHostBindings() from its config, so a fresh checkout or an edited
// constant needs no separate step. An up-to-date checkout costs one hash of
// the sources; otherwise `xtask host-bindings` writes the files.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../..");

export const HOST_BINDINGS = [
  "host/src/generated/abi.ts",
  "host/src/generated/program-extensions.ts",
];
/** What the generator reads: the crates that define the constants, and the
 * code that writes them. host/test/host-bindings.test.ts checks this list. */
export const HOST_BINDING_SOURCES = [
  "crates/kgpu-stream/src",
  "crates/program-abi/src",
  "crates/runtime-core/src",
  "crates/shared/src",
  "tools/xtask/src/dump_abi.rs",
  "tools/xtask/src/host_bindings.rs",
  "tools/xtask/src/program_extensions.rs",
];
// Outside host/src, which is a package build input: the stamp changes when the
// generated constants need not.
const STAMP = "host/.bindings-stamp";

/** @param {string} root @param {string} path @returns {string[]} */
function filesUnder(root, path) {
  const absolute = join(root, path);
  if (!statSync(absolute).isDirectory()) return [path];
  return readdirSync(absolute).sort().flatMap(name => filesUnder(root, `${path}/${name}`));
}

/** @param {string} root */
function fingerprint(root) {
  const hash = createHash("sha256");
  for (const path of [...HOST_BINDING_SOURCES.flatMap(source => filesUnder(root, source)), ...HOST_BINDINGS]) {
    const bytes = readFileSync(join(root, path));
    hash.update(`${path}\0${bytes.length}\0`).update(bytes);
  }
  return `${hash.digest("hex")}\n`;
}

/** @param {string} root */
export function hostBindingsAreCurrent(root) {
  return HOST_BINDINGS.every(path => existsSync(join(root, path))) &&
    existsSync(join(root, STAMP)) && readFileSync(join(root, STAMP), "utf8") === fingerprint(root);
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
      `Could not generate ${HOST_BINDINGS.join(" and ")}: ${command} ${args.join(" ")} ` +
      `${result.error ? `did not start (${result.error.message})` : `exited with ${result.status}`}. ` +
      "They are built from Kandelo's Rust sources, which needs Nix or a Rust toolchain.",
    );
  }
  return result.stdout.trim();
}

export function ensureHostBindings(root = repoRoot) {
  if (hostBindingsAreCurrent(root)) return;
  console.error("Generating the host's constants from Rust (host/src/generated)...");
  const xtask = run("bash", [join(root, "scripts/prepare-xtask.sh")], root);
  run(xtask, ["host-bindings"], root);
  writeFileSync(join(root, STAMP), fingerprint(root));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) ensureHostBindings();
