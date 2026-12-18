import { readFileSync } from "node:fs";
import { setTimeout as delay } from "node:timers/promises";
import { beforeAll, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";
import {
  signalCheckpointImage, signalCheckpointMarkers, signalCheckpointPrograms,
} from "./fixtures/signal-checkpoint-image";

let rootfsImage: Uint8Array;
beforeAll(async () => { rootfsImage = await signalCheckpointImage(); }, 300_000);

it.each(signalCheckpointPrograms)("delivers signals in SDK-instrumented busy loops in %s", async (name) => {
  const decoder = new TextDecoder();
  let stdout = "", stderr = "", terminal = "";
  let ready: (() => void) | undefined;
  const diagnostics: unknown[] = [];
  const host = new NodeKernelHost({
    rootfsImage, maxPages: 2048,
    memoryGroups: { totalBytes: 3 * 2048 * 65536, maximumGroups: 3 },
    onStdout: (_pid, bytes) => { stdout += decoder.decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += decoder.decode(bytes); },
    onPtyOutput: (_pid, bytes) => {
      terminal += decoder.decode(bytes);
      if (terminal.includes("busy pty READY")) ready?.();
    },
    onHostDiagnostic: (event) => diagnostics.push(event),
  });
  const memoryGroup = name === "grouped"
    ? { create: { memoryBytes: 2048 * 65536, maximumProcesses: 4, maximumTasks: 8 } }
    : undefined;
  try {
    await host.init(Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer);
    const child = await host.spawnFromVfs(`/bin/${name}`, [name], {
      memoryGroup,
    });
    expect(await child.exit, stderr).toBe(0);
    expect(stderr).toBe("");
    expect(diagnostics).toEqual([]);
    for (const marker of signalCheckpointMarkers) expect(stdout).toContain(`${marker}\n`);

    for (const [mode, expected] of [["pty", 0], ["pty-default", 128 + 2]] as const) {
      terminal = "";
      const ptyReady = new Promise<void>((resolve) => { ready = resolve; });
      const shell = await host.spawnFromVfs(`/bin/${name}`, [name, mode], {
        memoryGroup,
        pty: true,
      });
      await ptyReady;
      // Let the ready write return so SIGINT must reach the loop's poll.
      await delay(50);
      host.ptyWrite(shell.pid, Uint8Array.of(3));
      expect(await shell.exit, terminal).toBe(expected);
      if (mode === "pty") expect(terminal).toContain("busy pty SIGINT PASS");
    }
    expect(diagnostics).toEqual([]);
  } finally { await host.destroy(); }
}, 45_000);
