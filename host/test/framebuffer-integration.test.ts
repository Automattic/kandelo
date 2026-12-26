/**
 * Integration test for /dev/fb0 binding.
 *
 * Runs `fbtest.wasm` (programs/fbtest.c) which:
 *   - opens /dev/fb0
 *   - with `fbtest WIDTH HEIGHT`, selects that mode via FBIOPUT_VSCREENINFO
 *   - queries geometry via FBIOGET_VSCREENINFO / FBIOGET_FSCREENINFO
 *   - mmaps the pixel buffer
 *   - writes a known pattern (pixel at row=r, col=c is 0xFF000000 | r<<16 | c)
 *   - prints "ok\n" and pauses (wait for SIGTERM)
 *
 * The test verifies that the kernel correctly registers the framebuffer
 * binding with the host and that pixel writes from the user program land
 * in the bound region of the process's wasm Memory SAB.
 *
 * Runs in main-thread mode via NodePlatformIO so the test can inspect
 * the kernel-side FramebufferRegistry directly. (Worker-thread mode
 * would need an event-forwarding bridge — out of scope for this PR; the
 * canvas renderer in PR #3 is what consumes the registry in production.)
 */
import { describe, it, expect } from "vitest";
import { existsSync, readFileSync } from "node:fs";
import { CAPTURED_STDIO, CentralizedKernelWorker } from "../src/kernel-worker";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { NodeWorkerAdapter } from "../src/worker-adapter";
import { detectPtrWidth } from "../src/constants";
import { tryResolveBinary } from "../src/binary-resolver";
import type {
  CentralizedWorkerInitMessage,
  WorkerToHostMessage,
} from "../src/worker-protocol";
import { TestProcessReferenceOwners } from "./process-reference-owner-helper";

const fbtestBinary = tryResolveBinary("programs/fbtest.wasm") ?? "";
const kernelBinary = tryResolveBinary("kernel.wasm") ?? "";

const MAX_PAGES = 16384;
const CH_TOTAL_SIZE = 72 + 65536;

function loadProgramWasm(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

function createProcessMemory(initialPages: number): WebAssembly.Memory {
  // fbtest is wasm32 (compiled with wasm32posix-cc).
  return new WebAssembly.Memory({
    initial: initialPages,
    maximum: MAX_PAGES,
    shared: true,
  });
}

describe.skipIf(!existsSync(fbtestBinary))("framebuffer integration", () => {
  // fbtest never computes a size itself: it mmaps the `smem_len` the
  // device reports and fills `xres` × `yres`, so the full pattern lands
  // only if every reply followed the selected mode.
  it.each([
    [["fbtest"], 640, 400],
    [["fbtest", "1280", "800"], 1280, 800],
  ])("%j: mmap of /dev/fb0 binds the region and surfaces pixels through the SAB", async (argv, width, height) => {
    const programBytes = loadProgramWasm(fbtestBinary);
    const kernelWasmBytes = loadProgramWasm(kernelBinary);
    const ptrWidth = detectPtrWidth(programBytes);
    expect(ptrWidth).toBe(4);

    const io = new NodePlatformIO();
    const workerAdapter = new NodeWorkerAdapter();
    const referenceOwners = new TestProcessReferenceOwners();
    const workers = new Map<
      number,
      ReturnType<NodeWorkerAdapter["createWorker"]>
    >();

    let pid = 0;

    let stdout = "";
    let stderr = "";
    let stdoutResolved = false;
    let resolveOk: () => void;
    let rejectOk: (reason: Error) => void;
    const okPromise = new Promise<void>((resolve, reject) => {
      resolveOk = resolve;
      rejectOk = reject;
    });
    let resolveExit: (status: number) => void;
    const exitPromise = new Promise<number>((resolve) => {
      resolveExit = resolve;
    });
    // Host-visible binding at the moment the exit is published, before the
    // process is unregistered (reaped). "unset" means onExit never ran.
    let bindingAtExit: unknown = "unset";

    const kernel = new CentralizedKernelWorker(
      {
        maxWorkers: 4,
        dataBufferSize: 65536,
        useSharedMemory: true,
        enableSyscallLog: !!process.env.KERNEL_SYSCALL_LOG,
      },
      io,
      {
        onExit: (exitPid, exitStatus) => {
          if (exitPid === pid) {
            bindingAtExit = kernel.framebuffers.get(exitPid);
            // WHY: lifecycle publication still runs inside the kernel entry
            // gate. Retire the process from a fresh host turn so cleanup
            // cannot reenter the export that published this exit.
            queueMicrotask(() => {
              referenceOwners.release(exitPid);
              kernel.unregisterProcess(exitPid);
              const w = workers.get(exitPid);
              if (w) {
                w.terminate().catch(() => {});
                workers.delete(exitPid);
              }
              resolveExit(exitStatus);
            });
          }
        },
      },
    );

    kernel.setOutputCallbacks({
      onStdout: (data: Uint8Array) => {
        stdout += new TextDecoder().decode(data);
        if (!stdoutResolved && stdout.includes("ok\n")) {
          stdoutResolved = true;
          resolveOk();
        }
      },
      onStderr: (data: Uint8Array) => {
        stderr += new TextDecoder().decode(data);
      },
    });

    await kernel.init(kernelWasmBytes);
    pid = kernel.createProcess(CAPTURED_STDIO);

    const memory = createProcessMemory(17);
    const channelOffset = (MAX_PAGES - 2) * 65536;
    // Pre-grow to MAX_PAGES so the channel offset is in mapped memory.
    memory.grow(MAX_PAGES - 17);
    new Uint8Array(memory.buffer, channelOffset, CH_TOTAL_SIZE).fill(0);

    kernel.registerProcess(pid, memory, [channelOffset], { ptrWidth });
    const referenceInit = referenceOwners.start(pid);

    const initData: CentralizedWorkerInitMessage = {
      type: "centralized_init",
      syscallSubmit: kernel.syscallSubmitModules(),
      forkResumeStatus: kernel.forkResumeStatus(),
      pid,
      programBytes: kernel.wasmModules.sharedProgramImage(programBytes),
      memory,
      channelOffset,
      secureExec: kernel.processSecureExec(pid),
      argv,
      env: [],
      ptrWidth,
      ...referenceInit,
    };

    const mainWorker = workerAdapter.createWorker(initData);
    referenceOwners.attach(pid, mainWorker);
    mainWorker.on("error", (error) => rejectOk(error));
    mainWorker.on("message", (raw: unknown) => {
      const message = raw as WorkerToHostMessage;
      if (message.type === "error" && message.pid === pid) {
        rejectOk(new Error(message.message));
      }
    });
    mainWorker.on("exit", (code) => {
      if (!stdoutResolved) {
        rejectOk(
          new Error(
            `fbtest worker exited with status ${code} before readiness` +
              (stderr ? `: ${stderr}` : ""),
          ),
        );
      }
    });
    workers.set(pid, mainWorker);

    try {
      // Wait for the program to print "ok\n" (mmap done, pattern written).
      await Promise.race([
        okPromise,
        new Promise<void>((_, reject) =>
          setTimeout(
            () =>
              reject(
                new Error(
                  "fbtest didn't print 'ok' in 10s" +
                    (stderr ? `: ${stderr}` : ""),
                ),
              ),
            10_000,
          ),
        ),
      ]);

      // Verify the binding was recorded.
      const binding = kernel.framebuffers.get(pid);
      expect(binding).toBeDefined();
      expect(binding!.w).toBe(width);
      expect(binding!.h).toBe(height);
      expect(binding!.stride).toBe(width * 4);
      expect(binding!.fmt).toBe("BGRA32");
      expect(binding!.len).toBe(width * height * 4);

      // Read the bound region and check the pattern: pixel(r,c) =
      // 0xFF000000 | (r << 16) | c. Sample at a few coordinates.
      const procMem = kernel.getProcessMemory(pid);
      expect(procMem).toBeDefined();
      const view = new DataView(procMem!.buffer, binding!.addr, binding!.len);
      const sample = (r: number, c: number) =>
        view.getUint32((r * binding!.w + c) * 4, /*littleEndian*/ true);

      // Pattern: 0xFF000000 | (r << 16) | c. With r past 255 the high
      // bit of `r << 16` ORs into the alpha byte; the test simply
      // recomputes the formula so it stays self-consistent.
      const expected = (r: number, c: number) =>
        (0xff000000 | (r << 16) | c) >>> 0;
      expect(sample(0, 0)).toBe(expected(0, 0));
      expect(sample(10, 20)).toBe(expected(10, 20));
      expect(sample(255, 255)).toBe(expected(255, 255));
      expect(sample(height - 1, width - 1)).toBe(expected(height - 1, width - 1));

      // Exit, like Linux do_exit, discards the mapping before the process
      // becomes a zombie: the host binding must already be gone when the
      // exit is published, not only once the process is reaped.
      expect(kernel.signalProcess(pid, 15 /* SIGTERM */)).toBe(true);
      await Promise.race([
        exitPromise,
        new Promise<never>((_, reject) =>
          setTimeout(() => reject(new Error("fbtest did not exit in 10s")), 10_000),
        ),
      ]);
      expect(bindingAtExit).toBeUndefined();
    } finally {
      for (const [, w] of workers) await w.terminate().catch(() => {});
      referenceOwners.close();
      // Avoid an unhandled-promise warning if the program never exits.
      void exitPromise.catch(() => {});
    }
  }, 30_000);
});
