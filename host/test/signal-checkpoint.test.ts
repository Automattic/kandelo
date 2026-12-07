import { readFileSync } from "node:fs";
import { setTimeout as delay } from "node:timers/promises";
import { beforeAll, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";
import {
  signalCheckpointImage, signalCheckpointMarkers, signalCheckpointPrograms,
} from "./fixtures/signal-checkpoint-image";

let rootfsImage: Uint8Array;
beforeAll(async () => { rootfsImage = await signalCheckpointImage(); }, 120_000);

it.each(signalCheckpointPrograms)("delivers signals in SDK-instrumented busy loops in %s", async (name) => {
  const decoder = new TextDecoder();
  let stdout = "", stderr = "", terminal = "";
  let ready: (() => void) | undefined;
  const diagnostics: unknown[] = [];
  const host = new NodeKernelHost({
    rootfsImage, maxPages: 2048,
    experimentalMemoryGroup: { maximumPages: 2048, maximumProcesses: 4, maximumTasks: 8 },
    onStdout: (_pid, bytes) => { stdout += decoder.decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += decoder.decode(bytes); },
    onPtyOutput: (_pid, bytes) => {
      terminal += decoder.decode(bytes);
      if (terminal.includes("busy pty READY")) ready?.();
    },
    onHostDiagnostic: (event) => diagnostics.push(event),
  });
  try {
    await host.init(Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer);
    const child = await host.spawnFromVfs(`/bin/${name}`, [name], {
      executionBackend: name === "grouped" ? "memory-group" : "ordinary",
    });
    expect(await child.exit, stderr).toBe(0);
    expect(stderr).toBe("");
    expect(diagnostics).toEqual([]);
    for (const marker of signalCheckpointMarkers) expect(stdout).toContain(`${marker}\n`);

    for (const [mode, expected] of [["pty", 0], ["pty-default", 128 + 2]] as const) {
      terminal = "";
      const ptyReady = new Promise<void>((resolve) => { ready = resolve; });
      const shell = await host.spawnFromVfs(`/bin/${name}`, [name, mode], {
        executionBackend: name === "grouped" ? "memory-group" : "ordinary",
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
