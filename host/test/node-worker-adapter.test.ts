import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { spawnSync } from "node:child_process";
import type { Worker } from "node:worker_threads";
import { describe, expect, it, vi } from "vitest";
import { NodeWorkerAdapter, NodeWorkerHandle, type WorkerHandle } from "../src/worker-adapter";
import { EventEmitter } from "node:events";
import { hostBuildFingerprintBanner } from "../src/compiled-worker-entry";

function waitForMessage(handle: WorkerHandle): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("worker timed out")), 5_000);
    handle.on("message", (message) => {
      clearTimeout(timeout);
      resolve(message);
    });
    handle.on("error", (error) => {
      clearTimeout(timeout);
      reject(error);
    });
    handle.on("exit", (code) => {
      if (code !== 0) {
        clearTimeout(timeout);
        reject(new Error(`worker exited before message: ${code}`));
      }
    });
  });
}

function waitForError(handle: WorkerHandle): Promise<string> {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("worker timed out")), 30_000);
    handle.on("error", (error) => {
      clearTimeout(timeout);
      resolve(error.message);
    });
  });
}

function spareWorkers(adapter: NodeWorkerAdapter): unknown[] {
  return (adapter as unknown as {
    spares: { spares: { worker: unknown }[] };
  }).spares.spares.map((spare) => spare.worker);
}

describe("NodeWorkerAdapter", () => {
  it("posts a later built-in launch's init to a Worker started before the launch", async () => {
    // The built-in entry rejects an unknown init type, which names the init
    // message each Worker actually received.
    const adapter = new NodeWorkerAdapter();
    const handles: WorkerHandle[] = [];
    try {
      const first = adapter.createWorker({ type: "foo" });
      handles.push(first);
      await expect(waitForError(first)).resolves.toBe("Unknown worker init type: foo");
      const [spare] = spareWorkers(adapter) as Worker[];
      expect(spare).toBeDefined();
      // An unused spare is unref'd; the launched process must hold Node open.
      const ref = vi.spyOn(spare, "ref");

      const second = adapter.createWorker({ type: "bar" });
      handles.push(second);
      expect((second as unknown as { worker: unknown }).worker).toBe(spare);
      expect(ref).toHaveBeenCalledOnce();
      await expect(waitForError(second)).resolves.toBe("Unknown worker init type: bar");
      // dispose resolves only after every remaining spare thread has stopped.
      const remaining = spareWorkers(adapter) as Worker[];
      expect(remaining.length).toBeGreaterThan(0);
      await adapter.dispose();
      expect(remaining.every((worker) => worker.threadId === -1)).toBe(true);
    } finally {
      await adapter.dispose();
      await Promise.all(
        handles.map((handle) => handle.terminate().catch(() => undefined)),
      );
    }
  }, 60_000);

  it("does not keep the Node process alive with unused spares", () => {
    const dir = mkdtempSync(join(tmpdir(), "kandelo-spare-worker-test-"));
    const scriptPath = join(dir, "main.mts");
    const adapterUrl = new URL("../src/worker-adapter.ts", import.meta.url).href;
    writeFileSync(scriptPath, [
      `const { NodeWorkerAdapter } = await import(${JSON.stringify(adapterUrl)});`,
      "const adapter = new NodeWorkerAdapter();",
      'const handle = adapter.createWorker({ type: "foo" });',
      'await new Promise((resolve) => handle.on("error", resolve));',
      "await handle.terminate();",
      "await new Promise((resolve) => setTimeout(resolve, 2_000));",
      'if (adapter.spares.spares.length === 0) throw new Error("no spare started");',
    ].join("\n"));
    try {
      const tsx = fileURLToPath(new URL("../node_modules/.bin/tsx", import.meta.url));
      const run = spawnSync(tsx, [scriptPath], { encoding: "utf8", timeout: 30_000 });
      expect(run.signal, run.stderr).toBeNull();
      expect(run.status, run.stderr).toBe(0);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }, 60_000);

  it("ignores a compiled dist entry that does not match the sources", async () => {
    // A source checkout's host/dist is whatever the last build produced.
    // Without a matching build fingerprint it must not run guest processes.
    const dir = mkdtempSync(join(tmpdir(), "kandelo-worker-adapter-stale-"));
    mkdirSync(join(dir, "src"));
    mkdirSync(join(dir, "dist"));
    const entryPath = join(dir, "src", "worker-entry.ts");
    writeFileSync(
      entryPath,
      [
        'import { parentPort } from "node:worker_threads";',
        'parentPort?.postMessage("source");',
      ].join("\n"),
    );
    writeFileSync(
      join(dir, "dist", "worker-entry.js"),
      'import { parentPort } from "node:worker_threads";\nparentPort?.postMessage("stale dist");\n',
    );

    const adapter = new NodeWorkerAdapter(pathToFileURL(entryPath));
    const handle = adapter.createWorker({ pid: 1 });
    let bundledDir: string | undefined;
    try {
      await expect(waitForMessage(handle)).resolves.toBe("source");
      const bundledEntry = (
        adapter as unknown as { _bundledSourceEntry?: URL | false }
      )._bundledSourceEntry;
      if (bundledEntry instanceof URL) bundledDir = dirname(fileURLToPath(bundledEntry));
    } finally {
      await handle.terminate().catch(() => undefined);
      rmSync(dir, { recursive: true, force: true });
      if (bundledDir !== undefined) rmSync(bundledDir, { recursive: true, force: true });
    }
  });

  it("bundles a TypeScript source worker when no compiled entry exists", async () => {
    const dir = mkdtempSync(join(tmpdir(), "kandelo-worker-adapter-test-"));
    const entryPath = join(dir, "worker-entry.ts");
    writeFileSync(
      entryPath,
      [
        'import { parentPort, workerData } from "node:worker_threads";',
        'parentPort?.postMessage({ type: "ready", pid: workerData.pid });',
      ].join("\n"),
    );

    const adapter = new NodeWorkerAdapter(pathToFileURL(entryPath));
    const handles: WorkerHandle[] = [];
    let bundledDir: string | undefined;
    try {
      const first = adapter.createWorker({ pid: 42 });
      handles.push(first);
      await expect(waitForMessage(first)).resolves.toEqual({
        type: "ready",
        pid: 42,
      });

      const bundledEntry = (
        adapter as unknown as { _bundledSourceEntry?: URL | false }
      )._bundledSourceEntry;
      expect(bundledEntry).toBeInstanceOf(URL);
      expect(existsSync(fileURLToPath(bundledEntry as URL))).toBe(true);
      bundledDir = dirname(fileURLToPath(bundledEntry as URL));

      const second = adapter.createWorker({ pid: 43 });
      handles.push(second);
      await expect(waitForMessage(second)).resolves.toEqual({
        type: "ready",
        pid: 43,
      });
      expect(
        (adapter as unknown as { _bundledSourceEntry?: URL | false })
          ._bundledSourceEntry,
      ).toBe(bundledEntry);
    } finally {
      await Promise.all(
        handles.map((handle) => handle.terminate().catch(() => undefined)),
      );
      rmSync(dir, { recursive: true, force: true });
      if (bundledDir !== undefined) {
        rmSync(bundledDir, { recursive: true, force: true });
      }
    }
  });

  it("uses a compiled dist entry only while it matches the host source", () => {
    // Process and thread Workers must not run a stale dist bundle after a
    // host/src edit; the kernel Worker already enforces the same fingerprint.
    const root = mkdtempSync(join(tmpdir(), "kandelo-worker-dist-test-"));
    try {
      for (const file of ["package-lock.json", "package.json", "tsconfig.json", "tsup.config.ts"]) {
        writeFileSync(join(root, file), `${file}\n`);
      }
      mkdirSync(join(root, "src"));
      mkdirSync(join(root, "dist"));
      const entryPath = join(root, "src", "worker-entry.ts");
      const distPath = join(root, "dist", "worker-entry.js");
      writeFileSync(entryPath, "export {};\n");
      const resolve = () =>
        (new NodeWorkerAdapter(pathToFileURL(entryPath)) as unknown as {
          resolveCompiledEntry: () => URL | null;
        }).resolveCompiledEntry();

      writeFileSync(distPath, `${hostBuildFingerprintBanner(root)}\n`);
      expect(resolve()?.href).toBe(pathToFileURL(distPath).href);

      writeFileSync(entryPath, "export const edited = true;\n");
      expect(resolve()).toBeNull();
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("shares one bundle directory among adapters for the same source", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-worker-share-test-"));
    const sourceDir = join(root, "source");
    const entryPath = join(sourceDir, "worker-entry.ts");
    mkdirSync(sourceDir);
    writeFileSync(entryPath, "export const version = 1;\n");

    const previousTmpdir = process.env.TMPDIR;
    process.env.TMPDIR = root;
    try {
      const resolve = () => (
        new NodeWorkerAdapter(pathToFileURL(entryPath)) as unknown as {
          resolveBundledSourceEntry: () => URL | null;
        }
      ).resolveBundledSourceEntry();
      const first = resolve();
      expect(first).not.toBeNull();
      expect(resolve()?.href).toBe(first!.href);
      expect(readFileSync(fileURLToPath(first!), "utf8")).toContain("version = 1");
      expect(readdirSync(root).filter(name => name.startsWith("kandelo-worker-entry-"))).toHaveLength(1);
      expect(readdirSync(dirname(fileURLToPath(first!))).sort()).toEqual(["worker-entry.mjs", "worker-entry.mjs.map"]);
      // Every guest process Worker parses the bundle, so the source map is
      // linked, not inlined into it.
      const bundle = readFileSync(fileURLToPath(first!), "utf8");
      expect(bundle).toContain("//# sourceMappingURL=worker-entry.mjs.map");
      expect(bundle).not.toContain("sourceMappingURL=data:");

      // A file someone else left at the predictable path is replaced, not run.
      writeFileSync(fileURLToPath(first!), "throw new Error('planted');\n");
      expect(resolve()?.href).toBe(first!.href);
      expect(readFileSync(fileURLToPath(first!), "utf8")).toContain("version = 1");

      // Changed source gets its own bundle; the earlier one stays usable.
      writeFileSync(entryPath, "export const version = 2;\n");
      const second = resolve();
      expect(second?.href).not.toBe(first!.href);
      expect(readFileSync(fileURLToPath(second!), "utf8")).toContain("version = 2");
      expect(existsSync(fileURLToPath(first!))).toBe(true);
    } finally {
      if (previousTmpdir === undefined) {
        delete process.env.TMPDIR;
      } else {
        process.env.TMPDIR = previousTmpdir;
      }
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("removes a partial bundle before selecting the tsx fallback", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-worker-failure-test-"));
    const sourceDir = join(root, "source");
    const entryPath = join(sourceDir, "worker-entry.ts");
    mkdirSync(sourceDir);
    writeFileSync(entryPath, 'import "./missing-module";');

    const previousTmpdir = process.env.TMPDIR;
    process.env.TMPDIR = root;
    try {
      const adapter = new NodeWorkerAdapter(pathToFileURL(entryPath));
      const resolved = (
        adapter as unknown as { resolveBundledSourceEntry: () => URL | null }
      ).resolveBundledSourceEntry();
      expect(resolved).toBeNull();
      expect(readdirSync(root)).toEqual(["source"]);
    } finally {
      if (previousTmpdir === undefined) {
        delete process.env.TMPDIR;
      } else {
        process.env.TMPDIR = previousTmpdir;
      }
      rmSync(root, { recursive: true, force: true });
    }
  });
});

/** The Worker surface NodeWorkerHandle uses, without a realm. */
class FakeWorker extends EventEmitter {
  refed = true;
  terminated = 0;
  posted: unknown[] = [];
  unref(): void { this.refed = false; }
  ref(): void { this.refed = true; }
  postMessage(message: unknown): void { this.posted.push(message); }
  async terminate(): Promise<number> {
    this.terminated++;
    this.emit("exit", 1);
    return 1;
  }
}

describe("NodeWorkerHandle", () => {
  it("returns a Worker whose process ended idle and reports its exit", async () => {
    const worker = new FakeWorker();
    const recycled: unknown[] = [];
    const handle = new NodeWorkerHandle(worker as unknown as Worker, (idle) => {
      recycled.push(idle);
      return true;
    });
    const messages: unknown[] = [];
    const exits: number[] = [];
    handle.on("message", (message) => messages.push(message));
    handle.on("exit", (code) => exits.push(code));

    const fence = { type: "memory_quiescent", pid: 7, reusable: true };
    worker.emit("message", fence);
    expect(messages).toEqual([fence]);
    expect(worker.refed).toBe(false);

    await expect(handle.terminate()).resolves.toBe(1);
    expect(recycled).toEqual([worker]);
    expect(worker.terminated).toBe(0);
    expect(exits).toEqual([1]);
    // The old owner no longer hears from or writes to the recycled Worker.
    expect(worker.listenerCount("message")).toBe(0);
    expect(worker.listenerCount("exit")).toBe(0);
    handle.postMessage({ type: "late" });
    expect(worker.posted).toEqual([]);
    await expect(handle.terminate()).resolves.toBe(1);
    expect(exits).toEqual([1]);
  });

  it("terminates a Worker that was not idle or that the pool refused", async () => {
    const busy = new FakeWorker();
    const busyHandle = new NodeWorkerHandle(busy as unknown as Worker, () => true);
    busy.emit("message", { type: "memory_quiescent", pid: 7 });
    await busyHandle.terminate();
    expect(busy.terminated).toBe(1);

    const refused = new FakeWorker();
    const exits: number[] = [];
    const refusedHandle = new NodeWorkerHandle(refused as unknown as Worker, () => false);
    refusedHandle.on("exit", (code) => exits.push(code));
    refused.emit("message", { type: "memory_quiescent", pid: 8, reusable: true });
    await refusedHandle.terminate();
    expect(refused.terminated).toBe(1);
    expect(exits).toEqual([1]);
  });
});
