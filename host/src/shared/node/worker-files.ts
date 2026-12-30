/**
 * The files that Node starts as Workers.
 *
 * In a checkout each is TypeScript, and `npm run build` compiles it into
 * `host/dist`. The package has only what was compiled. There all of our code
 * lies side by side, whatever folders the sources have, so code that runs from
 * the package finds each file beside its own.
 */
import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { compiledWorkerEntryIsCurrent, hostRootOf } from "../compiled-worker-entry";

/** Name in `dist`, and source, seen from this file. */
const SOURCES = {
  "node-kernel-worker-entry": "../../kernel/node/kernel-worker.ts",
  "node-worker-supervisor-entry": "../../supervisor/node/supervisor-worker.ts",
  "worker-entry": "../../program/node/program-worker.ts",
  "node-linux-worker-entry": "../../linux/node/linux-worker.ts",
  "node-lazy-asset-resolver-entry": "../../vfs/node/lazy-asset-resolver-entry.ts",
  // The kernel's fork resume generator Worker (program/fork-resume-service.ts).
  "fork-resume-service-worker-node": "../../program/node/fork-resume-service-worker.ts",
  // The kgpu GPU worker, which `kgpu/node/start.ts` starts.
  "gpu-worker-node": "../../kgpu/gpu-worker-node.ts",
} as const;

export type NodeWorkerFile = keyof typeof SOURCES;

const here = () => typeof __dirname === "undefined" ? dirname(fileURLToPath(import.meta.url)) : __dirname;

/** The source of a Worker, which exists only in a checkout. */
export function nodeWorkerSource(name: NodeWorkerFile): string {
  return resolve(here(), SOURCES[name]);
}

/** The compiled file of a Worker, unless a checkout has none that is made from
 * the sources as they are now. */
export function nodeWorkerCompiled(name: NodeWorkerFile): string | null {
  const source = nodeWorkerSource(name);
  const compiled = join(existsSync(source) ? join(hostRootOf(source), "dist") : here(), `${name}.js`);
  return compiledWorkerEntryIsCurrent(source, compiled) ? compiled : null;
}

/** A Worker's source, which Node runs as it is, or in the package what was compiled. */
export function nodeWorkerPlain(name: NodeWorkerFile): string {
  const source = nodeWorkerSource(name);
  return existsSync(source) ? source : join(here(), `${name}.js`);
}

/** For the build: what to compile, by its name in `dist`. */
export const nodeWorkerSources = (): Record<string, string> => Object.fromEntries(
  (Object.keys(SOURCES) as NodeWorkerFile[]).map((name) => [name, nodeWorkerSource(name)]));
