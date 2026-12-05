// Compile and run Zig programs with the shell's zig-toolchain archive.
// Shared by the Node.js test (host/test/zig-in-guest.test.ts) and the
// browser terminal test (apps/browser-demos/test/zig-partial-image.spec.ts).
import { existsSync, readFileSync } from "node:fs";

const smoke = new URL("../../../sdk/zig/guest/smoke/", import.meta.url);

/** The smoke project's files, from sdk/zig/guest/smoke. */
export const zigProjectFiles: Record<string, string> = Object.fromEntries(
  ["build.zig", "main.zig"].map((file) => [file, readFileSync(new URL(file, smoke), "utf8")]),
);
export const zigProjectDirectory = "/home/maker/zig-smoke";
export const zigProjectOutput = "zig build inside Kandelo passed";
/** The two executables the commands below produce. */
export const zigProjectExecutables = [
  `${zigProjectDirectory}/main.wasm`,
  `${zigProjectDirectory}/zig-out/bin/guest-zig-smoke.wasm`,
];

function quote(value: string): string {
  return "'" + value.replaceAll("'", "'\\''") + "'";
}

/** Shell commands that write the project, as the maker account would. */
export function zigProjectSeedCommand(): string {
  const lines = ["set -eu", `mkdir -p ${zigProjectDirectory}`, `cd ${zigProjectDirectory}`];
  for (const [path, source] of Object.entries(zigProjectFiles)) {
    lines.push(`printf '%s' ${quote(source)} > ${quote(path)}`);
  }
  return lines.join("\n");
}

/** Each step a user takes, in order: a single-file build and a `zig build` project. */
export const zigProjectSteps = [
  "zig version",
  "zig build-exe main.zig -femit-bin=main.wasm",
  "./main.wasm",
  // Piped so Zig prints plain lines instead of its redrawn terminal
  // progress display; pipefail keeps the build's exit status.
  "set -o pipefail; zig build -j1 2>&1 | cat",
  "./zig-out/bin/guest-zig-smoke.wasm",
];

export interface PartialManifest { selection: string[]; file: string }

/** The partial image's manifest, when one was built with the Zig tools. */
export function zigPartialManifest(repoRoot: string): PartialManifest | null {
  const path = `${repoRoot}/local-binaries/partial/partial.json`;
  if (!existsSync(path)) return null;
  const manifest = JSON.parse(readFileSync(path, "utf8")) as PartialManifest;
  const tools = ["zig-toolchain", "kandelo-sdk-browser-bundle", "wasm-fork-instrument"];
  return tools.every((name) => manifest.selection.includes(name)) ? manifest : null;
}
