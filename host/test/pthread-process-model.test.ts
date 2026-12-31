import { readFileSync } from "node:fs";
import { beforeAll, describe, expect, it } from "vitest";
import { resolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { PTHREAD_LIBRARY, PTHREAD_PROGRAM, pthreadProcessImage } from "./support/pthread-process-image";
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from "./support/memory-group";

async function run(
  rootfsImage: Uint8Array,
  backend: "ordinary" | "memory-group",
  argument: string,
  pty = false,
) {
  let stdout = "", stderr = "";
  const diagnostics: string[] = [];
  const decoder = new TextDecoder();
  const host = new NodeComputer({
    maxProgramMemoryBytes: 128 * 1024 * 1024,
    onStdout: (_pid, bytes) => { if (!pty) stdout += decoder.decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += decoder.decode(bytes); },
    onHostDiagnostic: event => diagnostics.push(event.message),
  }, {
    onPtyOutput: (_pid, bytes) => { if (pty) stdout += decoder.decode(bytes); },
    memoryGroups: TEST_MEMORY_GROUPS,
  });
  let deadline: ReturnType<typeof setTimeout> | undefined;
  try {
    await host.start({
      from: rootfsImage,
      kernel: Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer,
    });
    const { exit } = await internals(host).spawn(PTHREAD_PROGRAM, [PTHREAD_PROGRAM, argument], {
      ...(backend === "memory-group" ? { memoryGroup: memoryGroupOfPages(2048) } : {}), pty,
    });
    const status = await Promise.race([
      exit,
      new Promise<never>((_, reject) => {
        deadline = setTimeout(() => reject(new Error(JSON.stringify({ stdout, stderr, diagnostics }))), 15_000);
      }),
    ]);
    return { status, stdout: stdout.replaceAll("\r\n", "\n"), stderr, diagnostics };
  } finally {
    clearTimeout(deadline);
    await host.destroy();
  }
}

const backends = ["ordinary", "memory-group"] as const;

describe("pthread dlopen", () => {
  let image: Uint8Array;
  beforeAll(async () => { image = await pthreadProcessImage("pthread-dlopen", true); }, 120_000);

  it.each(backends)("loads and calls a side module in %s", async backend => {
    const result = await run(image, backend, PTHREAD_LIBRARY);
    expect(result).toEqual({
      status: 0, stdout: "loader call\npthread dlopen PASS\n", stderr: "", diagnostics: [],
    });
  });
});

describe("pthread fork stdout", () => {
  let image: Uint8Array;
  beforeAll(async () => { image = await pthreadProcessImage("pthread-fork-stdout", true); }, 120_000);

  for (const backend of backends) {
    it.each(["pipe", "pty"])(`delivers child stdout on a %s in ${backend}`, async mode => {
      const result = await run(image, backend, mode, mode === "pty");
      expect(result).toEqual({
        status: 0, stdout: "pthread fork child=500\npthread fork PASS\n", stderr: "", diagnostics: [],
      });
    });
  }
});
