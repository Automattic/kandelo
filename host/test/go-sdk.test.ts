import { readFileSync } from "node:fs";
import { availableParallelism } from "node:os";
import { expect, it } from "vitest";
import { goRuntimeEnv } from "../../sdk/go-runtime-env.js";
import { ABI_SYSCALLS } from "../src/generated/abi";
import type { DirectSyscallCount } from "../src/owner/process-answers";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { createGoSdkImage, goSdkProbeOutput, goSdkProbeParallelism, goSdkProbePath } from "./fixtures/go-sdk-image";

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
  const host = new NodeComputer({
    onStdout: (_, bytes) => { stdout += decoder.decode(bytes); },
    onStderr: (_, bytes) => { stderr += decoder.decode(bytes); },
  });
  try {
    await host.start({ from: image, kernel: kernelBytes });
    const hostHint = availableParallelism();
    // runtime.NumCPU is the processors the kernel reports: the host's, up to
    // the 32 its affinity mask can name. GOMAXPROCS still defaults to 1.
    const cpus = Math.min(Math.max(hostHint || 1, 1), 32);
    const desired = procs === "auto" ? Math.min(hostHint, 2) : procs;
    const env = procs === 1 ? [] : goRuntimeEnv(procs === "auto" ? [] : [`GOMAXPROCS=${procs}`], {
      hostHint,
      budget: procs === "auto" ? 2 : 1,
    });
    const process = await host.spawn(goSdkProbePath, [goSdkProbePath, String(desired), String(cpus)], { env });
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
    return await internals(host).getDirectSyscallCounts();
  } finally {
    await host.destroy();
  }
}

it.skipIf(!probe).each(goSdkProbeParallelism)("runs the Go SDK probe with parallelism %s", async (procs) => {
  const kernelPath = process.env.KANDELO_GO_TEST_KERNEL;
  await runProbe(procs, kernelPath ? new Uint8Array(readFileSync(kernelPath)).buffer : undefined);
}, 60_000);

// The Go runtime submits its syscalls through kandelo.syscall-submit.v2, as
// libc does, so its eligible calls run in the calling M's Worker
// (docs/in-thread-kernel.md) with no change to the program.
it.skipIf(!probe).each([1, 4] as const)("runs the Go SDK probe's eligible syscalls in its own Workers with parallelism %s", async (procs) => {
  const counts = await runProbe(procs);
  expect(counts, "the kernel reports its direct-syscall counters").not.toBeNull();
  const direct = (nr: number) => counts!.find(count => count.nr === nr)?.direct ?? 0;
  // The runtime's futex parks and wakes, its file and pipe I/O, its clock
  // readings, fstat (both sent as records, as libc sends them) and usleep's
  // nanosleep run in the calling M's Worker.
  for (const nr of [
    ABI_SYSCALLS.Futex, ABI_SYSCALLS.Openat, ABI_SYSCALLS.Read, ABI_SYSCALLS.Write,
    ABI_SYSCALLS.ClockGettime, ABI_SYSCALLS.Fstat, ABI_SYSCALLS.Nanosleep,
  ]) {
    expect(direct(nr), `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThan(0);
  }
}, 600_000);
