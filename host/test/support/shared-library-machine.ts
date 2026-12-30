/**
 * A Node machine whose root file system holds shared libraries and programs.
 * WHY TypeScript: it drives the Node host's own API.
 */
import { readFileSync } from "node:fs";
import { dirname } from "node:path";
import { ensureDirRecursive, writeVfsBinary } from "../../../images/vfs/lib/image-helpers";
import { resolveBinary } from "../../src/shared/binary-resolver";
import { NodeComputer, type NodeMachineOptions, internals, nodeOptions } from "../../src/owner/node/computer";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import type { MemoryGroupLaunch } from "../../src/shared/memory-group-launch";
import type { SharedLibraryStats } from "../../src/kernel/shared-libraries";

export interface ProgramRun {
  exitCode: number;
  stdout: string;
  stderr: string;
}

/** A root file system image with `files`, guest path to host path or contents. */
export async function buildImage(files: Record<string, string | Uint8Array>): Promise<Uint8Array> {
  const contents = Object.entries(files).map(([path, source]) =>
    [path, typeof source === "string" ? new Uint8Array(readFileSync(source)) : source] as const);
  const image = KandeloImageFs.create(readFileSync(resolveBinary("kandelo_image_module32.wasm")));
  const bytes = contents.reduce((total, [, data]) => total + data.byteLength, 0);
  image.setImageCapacity(Math.ceil((bytes * 2 + 16 * 1024 * 1024) / 4096) * 4096);
  for (const directory of ["/tmp", "/dev", "/usr/local/lib"]) ensureDirRecursive(image, directory);
  for (const [path, data] of contents) {
    ensureDirRecursive(image, dirname(path));
    writeVfsBinary(image, path, data, 0o755);
  }
  return image.saveImage();
}

export class SharedLibraryMachine {
  readonly diagnostics: unknown[] = [];
  #latest = { stdout: "", stderr: "" };
  private constructor(readonly host: NodeComputer) {}

  /** Boot with `files`, guest path to host path or contents. */
  static async boot(
    files: Record<string, string | Uint8Array>,
    options: NodeMachineOptions = {},
  ): Promise<SharedLibraryMachine> {
    const saved = await buildImage(files);
    let machine: SharedLibraryMachine;
    const host = new NodeComputer(...nodeOptions({
      maxWorkers: 4,
      onStdout: (_pid, data) => machine.#append("stdout", data),
      onStderr: (_pid, data) => machine.#append("stderr", data),
      onHostDiagnostic: (diagnostic) => { machine.diagnostics.push(diagnostic); },
      ...options,
    }));
    machine = new SharedLibraryMachine(host);
    await host.start({ from: saved });
    return machine;
  }

  #append(stream: "stdout" | "stderr", data: Uint8Array): void {
    this.#latest[stream] += new TextDecoder().decode(data);
  }

  /** Run one program to its end. Its children's output is included. */
  async run(
    path: string, argv: string[] = [path], env: string[] = [], memoryGroup?: MemoryGroupLaunch,
  ): Promise<ProgramRun> {
    this.#latest = { stdout: "", stderr: "" };
    const output = this.#latest;
    const { exit } = await internals(this.host).spawn(path, argv, { env, memoryGroup });
    const exitCode = await exit;
    return { exitCode, ...output };
  }

  async libraries(): Promise<SharedLibraryStats> {
    return (await internals(this.host).getWasmModuleCacheStats()).libraries!;
  }

  async destroy(): Promise<void> {
    await this.host.destroy();
  }
}
