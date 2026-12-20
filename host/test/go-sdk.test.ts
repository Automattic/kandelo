import { readFileSync } from "node:fs";
import { availableParallelism } from "node:os";
import { expect, it } from "vitest";
import { goRuntimeEnv } from "../../sdk/go-runtime-env.js";
import { ABI_SYSCALLS } from "../src/generated/abi";
import type { DirectSyscallCount } from "../src/kernel-protocol-shared";
import { NodeKernelHost } from "../src/node-kernel-host";
import { createGoSdkImage, goSdkProbeOutput, goSdkProbeParallelism, goSdkProbePath } from "./fixtures/go-sdk-image";
import { directEntryKernel } from "./support/direct-entry-kernel";

const probe = process.env.KANDELO_GO_SDK_PROBE;

it("chooses a Go default only within the embedding's budget", () => {
  expect(goRuntimeEnv(["PATH=/bin"], { hostHint: 8, budget: 2 }))
    .toEqual(["PATH=/bin", "GOMAXPROCS=2"]);
  expect(goRuntimeEnv([], { hostHint: 2, budget: 8 })).toEqual(["GOMAXPROCS=2"]);
  expect(goRuntimeEnv([], { hostHint: 8 })).toEqual(["GOMAXPROCS=1"]);
  expect(goRuntimeEnv([], { hostHint: NaN, budget: 4 })).toEqual(["GOMAXPROCS=1"]);
  expect(goRuntimeEnv(["GOMAXPROCS=4"], { hostHint: 2, budget: 1 }))
    .toEqual(["GOMAXPROCS=4"]);
});

type ProbeProcs = (typeof goSdkProbeParallelism)[number];

/** Run the Go SDK probe and return the kernel's in-thread call counters. */
async function runProbe(procs: ProbeProcs, kernelBytes?: ArrayBuffer): Promise<DirectSyscallCount[] | null> {
  const image = await createGoSdkImage(probe!);
  let stdout = "";
  let stderr = "";
  const decoder = new TextDecoder();
  const host = new NodeKernelHost({
    rootfsImage: image,
    onStdout: (_, bytes) => { stdout += decoder.decode(bytes); },
    onStderr: (_, bytes) => { stderr += decoder.decode(bytes); },
  });
  try {
    await host.init(kernelBytes);
    const hostHint = availableParallelism();
    // runtime.NumCPU is the processors the kernel reports: the host's, up to
    // the 32 its affinity mask can name. GOMAXPROCS still defaults to 1.
    const cpus = Math.min(Math.max(hostHint || 1, 1), 32);
    const desired = procs === "auto" ? Math.min(hostHint, 2) : procs;
    const env = procs === 1 ? [] : goRuntimeEnv(procs === "auto" ? [] : [`GOMAXPROCS=${procs}`], {
      hostHint,
      budget: procs === "auto" ? 2 : 1,
    });
    const process = await host.spawnFromVfs(goSdkProbePath, [goSdkProbePath, String(desired), String(cpus)], { env });
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const deadline = new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error(`Go SDK probe stalled.\n${stdout}${stderr}`)), 30_000);
      });
      expect(await Promise.race([process.exit, deadline]), stderr).toBe(0);
    } finally {
      clearTimeout(timer);
    }
    expect(stdout).toBe(goSdkProbeOutput);
    expect(stderr).toBe("");
    return await host.getDirectSyscallCounts();
  } finally {
    await host.destroy();
  }
}

it.skipIf(!probe).each(goSdkProbeParallelism)("runs the Go SDK probe with parallelism %s", async (procs) => {
  const kernelPath = process.env.KANDELO_GO_TEST_KERNEL;
  await runProbe(procs, kernelPath ? new Uint8Array(readFileSync(kernelPath)).buffer : undefined);
}, 60_000);

// The Go runtime submits its syscalls through kandelo.syscall-submit.v2, as
// libc does, so on a direct-entry kernel its eligible calls run in the
// calling M's Worker (docs/in-thread-kernel.md) with no change to the program.
it.skipIf(!probe).each([1, 4] as const)("runs the Go SDK probe's eligible syscalls in its own Workers with parallelism %s", async (procs) => {
  const kernel = directEntryKernel();
  const counts = await runProbe(procs, kernel.buffer.slice(kernel.byteOffset, kernel.byteOffset + kernel.byteLength) as ArrayBuffer);
  expect(counts, "a direct-entry kernel reports its counters").not.toBeNull();
  const direct = (nr: number) => counts!.find(count => count.nr === nr)?.direct ?? 0;
  // The runtime's futex parks and wakes, and its file and pipe I/O, run in
  // the calling M's Worker. The kernel keeps a raw call that carries an
  // output pointer, such as nanotime's clock_gettime or fstat, on the channel; only
  // libc marshals those as records.
  for (const nr of [ABI_SYSCALLS.Futex, ABI_SYSCALLS.Openat, ABI_SYSCALLS.Read, ABI_SYSCALLS.Write]) {
    expect(direct(nr), `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThan(0);
  }
}, 600_000);
