/**
 * Regression test — nginx serving static HTML via kandelo.
 *
 * Starts nginx.wasm with master_process on + 2 workers,
 * sends HTTP requests through the TCP bridge, verifies responses, and tears down.
 */
import { describe, it, expect } from "vitest";
import { readFileSync, writeFileSync, existsSync, rmSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { createConnection, createServer } from "node:net";
import { CAPTURED_STDIO, CentralizedKernelWorker } from "../../../../host/src/kernel-worker";
import { resolveBinary, tryResolveBinary } from "../../../../host/src/binary-resolver";
import { detectPtrWidth } from "../../../../host/src/constants";
import {
  ForkReplayGateCoordinator,
  observeForkReplayWorker,
} from "../../../../host/src/fork-replay-gate";
import { NodePlatformIO } from "../../../../host/src/vfs/host-directories";
import { NodeWorkerAdapter } from "../../../../host/src/worker-adapter";
import { TestProcessReferenceOwners } from "../../../../host/test/process-reference-owner-helper";
import type {
  CentralizedWorkerInitMessage,
  WorkerToHostMessage,
} from "../../../../host/src/worker-protocol";
import { makeHostScratchTempRoot } from "../../../../host/test/centralized-test-helper";

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, "../../../..");

const MAX_PAGES = 16384;
const CH_TOTAL_SIZE = 72 + 65536;

const nginxWasmPath = tryResolveBinary("programs/nginx.wasm");
const nginxPrefix = join(repoRoot, "packages/registry/nginx/demo");

/** Find a free TCP port by briefly binding to port 0. */
function getFreePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = createServer();
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      const port = typeof addr === "object" && addr ? addr.port : 0;
      srv.close(() => resolve(port));
    });
    srv.on("error", reject);
  });
}

function loadWasm(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

function hostRootGroup(): string {
  const groupFile = readFileSync("/etc/group", "utf8");
  if (/^root:/m.test(groupFile)) return "root";
  if (/^wheel:/m.test(groupFile)) return "wheel";
  throw new Error("No root or wheel group found in /etc/group");
}

/** Send a raw HTTP request and return the full response. */
function httpGet(
  port: number,
  path: string,
  timeoutMs = 5000,
): Promise<string> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(
      () => reject(new Error("HTTP request timed out")),
      timeoutMs,
    );
    const sock = createConnection({ host: "127.0.0.1", port }, () => {
      sock.write(`GET ${path} HTTP/1.0\r\nHost: localhost\r\n\r\n`);
    });
    let data = "";
    sock.on("data", (chunk) => (data += chunk.toString()));
    sock.on("end", () => {
      clearTimeout(timer);
      resolve(data);
    });
    sock.on("error", (err) => {
      clearTimeout(timer);
      reject(err);
    });
  });
}

describe.skipIf(!nginxWasmPath)(
  "nginx static file serving",
  () => {
    it("serves index.html via HTTP", async () => {
      const testPort = await getFreePort();

      // Write a temporary nginx.conf with the allocated port
      const tmpDir = makeHostScratchTempRoot("nginx-test-");
      const testConf = join(tmpDir, "nginx.conf");
      const confTemplate = readFileSync(join(nginxPrefix, "nginx.conf"), "utf8");
      writeFileSync(
        testConf,
        confTemplate
          .replace(/^user\s+root;\n/m, `user root ${hostRootGroup()};\n`)
          .replace("listen 8080", `listen ${testPort}`),
      );

      const kernelBytes = loadWasm(resolveBinary("kernel.wasm"));
      const programBytes = loadWasm(nginxWasmPath!);
      const ptrWidth = detectPtrWidth(programBytes);
      expect(ptrWidth).toBe(4);
      const workerAdapter = new NodeWorkerAdapter();
      const referenceOwners = new TestProcessReferenceOwners();
      const io = new NodePlatformIO();

      const workers = new Map<number, ReturnType<NodeWorkerAdapter["createWorker"]>>();
      let resolveExit: (status: number) => void;
      const exitPromise = new Promise<number>((r) => (resolveExit = r));
      let masterPid = 0;
      let workerFailure: Error | null = null;

      const recordWorkerFailure = (
        pid: number,
        reason: unknown,
      ): void => {
        // WHY: a process worker reports initialization/replay failures through
        // both the Worker error event and its structured message channel.
        // Recording either path makes the test expose the platform failure
        // instead of waiting for an HTTP timeout after every worker has died.
        workerFailure ??= new Error(
          `nginx worker ${pid} failed: ${
            reason instanceof Error ? reason.message : String(reason)
          }`,
        );
      };

      const kw = new CentralizedKernelWorker(
        { maxWorkers: 8, dataBufferSize: 65536, useSharedMemory: true },
        io,
        {
          onFork: async ({
            parentPid,
            childPid,
            mode,
            parentMemory,
            continuation,
          }) => {
            // WHY: this package harness launches every child through _start
            // and does not retain pthread entry roots. Reject that unsupported
            // shape instead of starting a child that cannot reach its fork site.
            if (continuation.kind !== "main") {
              throw new Error(
                "nginx package harness does not support fork from a pthread-created thread",
              );
            }
            const parentBuf = new Uint8Array(parentMemory.buffer);
            const parentPages = Math.ceil(parentBuf.byteLength / 65536);
            const childMemory = new WebAssembly.Memory({
              initial: parentPages,
              maximum: MAX_PAGES,
              shared: true,
            });
            if (parentPages < MAX_PAGES) {
              childMemory.grow(MAX_PAGES - parentPages);
            }
            new Uint8Array(childMemory.buffer).set(parentBuf);

            const childChannelOffset = (MAX_PAGES - 2) * 65536;
            new Uint8Array(childMemory.buffer, childChannelOffset, CH_TOTAL_SIZE).fill(0);

            kw.registerProcess(childPid, childMemory, [childChannelOffset], {
              ptrWidth,
            });
            kw.inheritProcessSharedMappings(parentPid, childPid);

            const forkBufAddr = continuation.forkBufAddr;
            const childReferenceInit = referenceOwners.fork(
              parentPid,
              childPid,
              parentMemory,
              ptrWidth,
              forkBufAddr,
            );
            const forkReplay = new ForkReplayGateCoordinator(
              `nginx fork child pid=${childPid}`,
            );

            const childInitData: CentralizedWorkerInitMessage = {
              type: "centralized_init",
              syscallSubmit: kw.syscallSubmitModule(),
              pid: childPid,
              programBytes,
              memory: childMemory,
              channelOffset: childChannelOffset,
              secureExec: kw.processSecureExec(childPid),
              isForkChild: true,
              forkMode: mode,
              forkBufAddr,
              forkReplayGate: forkReplay.gate,
              ptrWidth,
              ...childReferenceInit,
            };

            const childWorker = workerAdapter.createWorker(childInitData);
            referenceOwners.attach(childPid, childWorker);
            workers.set(childPid, childWorker);
            childWorker.on("error", (error) => {
              recordWorkerFailure(childPid, error);
              referenceOwners.release(childPid);
              kw.unregisterProcess(childPid);
              workers.delete(childPid);
            });
            childWorker.on("message", (message: unknown) => {
              const event = message as WorkerToHostMessage;
              if (event.type === "error") {
                recordWorkerFailure(childPid, event.message);
                referenceOwners.release(childPid);
              }
            });
            observeForkReplayWorker(
              forkReplay,
              childWorker,
              childPid,
              () => workers.get(childPid) === childWorker,
            );

            try {
              await forkReplay.waitUntilReady();
              if (workers.get(childPid) !== childWorker) {
                throw new Error(
                  `nginx fork child ${childPid} changed generation before commit`,
                );
              }
              forkReplay.commit();
              return [childChannelOffset];
            } catch (error) {
              forkReplay.cancel(error);
              if (workers.get(childPid) === childWorker) {
                workers.delete(childPid);
                referenceOwners.release(childPid);
                kw.unregisterProcess(childPid);
              }
              childWorker.terminate().catch(() => {});
              throw error;
            }
          },
          onExec: async () => -38,
          onExit: (pid, status) => {
            // WHY: onExit runs as a protocol-publication effect. Its kernel
            // capability is revoked while the entry gate drains that effect
            // batch, so a nested kernel export from here is rejected as
            // reentrant -- which would replace the master's real exit with a
            // reentrancy error. Retire the process on the next fresh host
            // turn, as the production hosts and centralized-test-helper do.
            referenceOwners.release(pid);
            workers.delete(pid);
            queueMicrotask(() => {
              if (pid === masterPid) kw.unregisterProcess(pid);
              else kw.deactivateProcess(pid);
            });
            if (pid === masterPid) resolveExit!(status);
          },
        },
      );

      await kw.init(kernelBytes);

      // Create process memory for master
      const memory = new WebAssembly.Memory({
        initial: 17,
        maximum: MAX_PAGES,
        shared: true,
      });
      const channelOffset = (MAX_PAGES - 2) * 65536;
      memory.grow(MAX_PAGES - 17);
      new Uint8Array(memory.buffer, channelOffset, CH_TOTAL_SIZE).fill(0);

      masterPid = kw.createProcess(CAPTURED_STDIO);
      kw.registerProcess(masterPid, memory, [channelOffset], { ptrWidth });
      kw.setCwd(masterPid, nginxPrefix);
      const masterReferenceInit = referenceOwners.start(masterPid);

      const initData: CentralizedWorkerInitMessage = {
        type: "centralized_init",
        syscallSubmit: kw.syscallSubmitModule(),
        pid: masterPid,
        programBytes,
        memory,
        channelOffset,
        secureExec: kw.processSecureExec(masterPid),
        env: ["HOME=/tmp", "PATH=/usr/bin"],
        argv: ["nginx", "-p", nginxPrefix + "/", "-c", testConf],
        ptrWidth,
        ...masterReferenceInit,
      };

      const masterWorker = workerAdapter.createWorker(initData);
      referenceOwners.attach(masterPid, masterWorker);
      workers.set(masterPid, masterWorker);
      masterWorker.on("error", (error) => {
        recordWorkerFailure(masterPid, error);
      });
      masterWorker.on("message", (message: unknown) => {
        const event = message as WorkerToHostMessage;
        if (event.type === "error") {
          recordWorkerFailure(masterPid, event.message);
        }
      });

      // Wait for the TCP listener to be ready (poll until port accepts)
      let ready = false;
      for (let i = 0; i < 80; i++) {
        await new Promise((r) => setTimeout(r, 250));
        if (workerFailure) throw workerFailure;
        try {
          await httpGet(testPort, "/", 3000);
          ready = true;
          break;
        } catch {
          // not ready yet
        }
      }

      try {
        if (workerFailure) throw workerFailure;
        expect(ready).toBe(true);

        // Actual test: request the static page
        const resp = await httpGet(testPort, "/", 15_000);
        expect(resp).toContain("HTTP/1.1 200 OK");
        expect(resp).toContain("Server: nginx");
        expect(resp).toContain("Hello from nginx on WebAssembly!");

        // Browser service-worker requests use this in-kernel injection path:
        // kernel_inject_connection() plus global pipe-table reads/writes.
        // Keep it covered with nginx's master_process on + worker_processes 2.
        const injectedResp = await kw.sendHttpRequest(
          testPort,
          {
            method: "GET",
            url: "/",
            headers: { Host: "localhost" },
            body: null,
          },
          { timeoutMs: 15_000 },
        );
        expect(injectedResp.status).toBe(200);
        expect(injectedResp.headers.Server).toContain("nginx");
        expect(new TextDecoder().decode(injectedResp.body)).toContain(
          "Hello from nginx on WebAssembly!",
        );

        // Request a non-existent path → 404
        const resp404 = await httpGet(testPort, "/nonexistent", 15_000);
        expect(resp404).toContain("404");

        const injected404 = await kw.sendHttpRequest(
          testPort,
          {
            method: "GET",
            url: "/nonexistent",
            headers: { Host: "localhost" },
            body: null,
          },
          { timeoutMs: 15_000 },
        );
        expect(injected404.status).toBe(404);
      } finally {
        // Tear down all workers
        for (const [pid, w] of workers) {
          await w.terminate().catch(() => {});
          kw.unregisterProcess(pid);
        }
        workers.clear();
        referenceOwners.close();
        rmSync(tmpDir, { recursive: true, force: true });
      }
    }, 60_000);
  },
);
