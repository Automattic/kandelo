import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/shared/binary-resolver";
import { ABI_SYSCALLS } from "../src/generated/abi";
import type { DirectSyscallCount } from "../src/owner/process-answers";
import { NodeComputer, type NodeMachineOptions, type NodeMachineStartOptions, internals, nodeOptions } from "../src/owner/node/computer";
import {
  DIRECT_FILE_READS_SOURCE, LAZY_FILE, buildDirectFileReadsStorage, fillDirectFileReadsImage,
} from "./fixtures/direct-file-reads";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// Reads of root filesystem files run in the process Worker when the page
// cache (crates/runtime-core/src/page_cache.rs) holds what they need, and on
// the channel otherwise (docs/in-thread-kernel.md). The probe checks every
// byte it reads, and the kernel's counters show which path served it.
// apps/browser-demos/test/direct-file-reads.spec.ts runs it in browsers.

/** Where `/` comes from, and whether its files may be read in-thread. */
const roots = {
  image: { reads: true, paths: true },
  "image file": { reads: true, paths: true },
  "journaled KIFS computer": { reads: true, paths: true },
  "image beside a host mount": { reads: true, paths: true },
} as const;
type Root = keyof typeof roots;

const readCalls = ["Read", "Pread", "Fstat", "Llseek"] as const;
const pathCalls = ["Open", "Stat", "Access", "Getdents64"] as const;

let directory: string;
let probe: ReturnType<typeof compileSdkFixture>;
let kernel: ArrayBuffer;
let storage: Awaited<ReturnType<typeof buildDirectFileReadsStorage>>;

beforeAll(async () => {
  directory = mkdtempSync(join(tmpdir(), "kandelo-direct-reads-"));
  probe = compileSdkFixture(DIRECT_FILE_READS_SOURCE, ["-pthread"], { forkInstrument: true });
  kernel = Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer;
  storage = await buildDirectFileReadsStorage(directory, readFileSync(probe.programPath));
}, 600_000);

afterAll(() => {
  probe?.cleanup();
  if (directory) rmSync(directory, { recursive: true, force: true });
});

/** What a computer with this root starts from. */
function start(root: Root, state: string): NodeMachineStartOptions {
  switch (root) {
    case "image": case "image beside a host mount": return { from: storage.image, kernel };
    case "image file": return { from: { file: join(directory, "image") }, kernel };
    case "journaled KIFS computer":
      return { from: { file: join(directory, "image") }, kernel, savedComputer: { name: join(state, "computer") } };
  }
}

async function run(root: Root, mode: string, extra: NodeMachineOptions = {}, from?: Partial<NodeMachineStartOptions>) {
  const state = mkdtempSync(join(directory, "state-"));
  const output = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
  const host = new NodeComputer(...nodeOptions({
    extraMounts: root === "image beside a host mount" ? [{ mountPoint: "/mnt/session", hostPath: state }] : undefined,
    exchange: { activation: "off" },
    onStdout: (_pid, bytes) => { output.stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { output.stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: diagnostic => {
      output.diagnostics.push(diagnostic);
    },
    ...extra,
  }));
  try {
    await internals(host).start({ ...start(root, state), ...from });
    const { exit } = await host.spawn("/bin/probe", ["probe", mode], { uid: 0, gid: 0 });
    const status = await exit;
    const counts = await internals(host).getDirectSyscallCounts();
    return { ...output, status, counts, files: Object.fromEntries(readdirSync(state).map(name => [name, statSync(join(state, name)).size])) };
  } finally {
    await host.destroy();
    expect(host.getPersistenceShutdownFailure()).toBeNull();
  }
}

/** That `run` kept the changes the way `root` says, so its rules were tested. */
function expectStorage(root: Root, files: Record<string, number>) {
  const names = Object.keys(files);
  const context = `${root}: ${JSON.stringify(files)}`;
  expect(names.some(name => name.endsWith(".volume")), context).toBe(root === "journaled KIFS computer");
}

function counted(counts: DirectSyscallCount[] | null, nr: number): DirectSyscallCount {
  return counts?.find(count => count.nr === nr) ?? { nr, direct: 0, fallback: 0 };
}

describe.each(Object.keys(roots) as Root[])("files on %s", root => {
  it.each([true, false])("read back exactly, with direct syscalls %s", async directSyscalls => {
    const result = await run(root, "check", { directSyscalls });
    expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stdout: "ok\n", stderr: "", diagnostics: [] });
    expectStorage(root, result.files);
    // Not lseek, which the probe also makes on directories of /tmp.
    const direct = [...readCalls, ...pathCalls].filter(name => name !== "Llseek")
      .reduce((total, name) => total + counted(result.counts, ABI_SYSCALLS[name]).direct, 0);
    expect(direct > 0, JSON.stringify(result.counts)).toBe(directSyscalls && roots[root].reads);
  }, 120_000);

  it("are read in the process Worker once cached, where they can be", async () => {
    const result = await run(root, "warm");
    expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stdout: "ok\n", stderr: "", diagnostics: [] });
    expectStorage(root, result.files);
    const check = (name: keyof typeof ABI_SYSCALLS, here: boolean) => {
      const count = counted(result.counts, ABI_SYSCALLS[name]);
      const context = `${name}: ${JSON.stringify(count)}`;
      if (here) {
        // The probe makes 200 of each; only first touches may miss the cache.
        expect(count.direct, context).toBeGreaterThanOrEqual(188);
        expect(count.fallback, context).toBeLessThanOrEqual(12);
      } else {
        expect(count.direct, context).toBe(0);
        expect(count.fallback, context).toBeGreaterThanOrEqual(200);
      }
    };
    for (const name of readCalls) check(name, roots[root].reads);
    for (const name of pathCalls) check(name, roots[root].paths);
  }, 120_000);

  it("are copied in the process Worker, unless the computer is saved", async () => {
    const result = await run(root, "copy");
    expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stdout: "ok\n", stderr: "", diagnostics: [] });
    expectStorage(root, result.files);
    // The probe makes 200 copies, each of at least one call, and as many directories.
    for (const name of ["CopyFileRange", "Mkdir", "Rmdir", "Unlink", "Write"] as const) {
      const count = counted(result.counts, ABI_SYSCALLS[name]);
      const context = `${name}: ${JSON.stringify(count)}`;
      if (root === "journaled KIFS computer") {
        expect(count.fallback, context).toBeGreaterThanOrEqual(200);
        // Only a mkdir that finds the name taken is answered without the disk.
        expect(count.direct, context).toBe(name === "Mkdir" ? 200 : 0);
      } else {
        expect(count.direct, context).toBeGreaterThanOrEqual(188);
        expect(count.fallback, context).toBeLessThanOrEqual(12);
      }
    }
  }, 120_000);
});

it("files on a saved computer read back exactly while its journal goes into the volume", async () => {
  const quiet = await run("journaled KIFS computer", "warm");
  const result = await run("journaled KIFS computer", "churn");
  expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stdout: "ok\n", stderr: "", diagnostics: [] });
  // A read that meets a checkpoint or a change goes to the kernel.
  const reads = counted(result.counts, ABI_SYSCALLS.Pread);
  expect(reads.direct, JSON.stringify(result.counts)).toBeGreaterThan(reads.fallback);
  // Only a checkpoint writes the volume, so the 1 MiB file reached it that way.
  const volumeBytes = (files: Record<string, number>) => {
    const volumes = Object.entries(files).filter(([name]) => name.endsWith(".volume"));
    expect(volumes, JSON.stringify(files)).toHaveLength(1);
    return volumes[0]![1];
  };
  expect(volumeBytes(result.files) - volumeBytes(quiet.files)).toBeGreaterThanOrEqual(1024 * 1024);
}, 180_000);

it("a lazy file downloads through the channel and reads back exactly", async () => {
  const bytes = new TextEncoder().encode(LAZY_FILE.contents);
  const image = KandeloImageFs.create();
  fillDirectFileReadsImage(image, readFileSync(probe.programPath));
  image.registerLazyFile(LAZY_FILE.path, LAZY_FILE.url, bytes.length, 0o644, createHash("sha256").update(bytes).digest("hex"));
  const rootfsImage = await image.saveImage();
  for (const mode of ["lazy", "lazy-private", "lazy-shared"]) {
    for (const directSyscalls of [true, false]) {
      const result = await run("image", mode, { directSyscalls },
        { from: rootfsImage, lazyFiles: { closedAssets: [{ url: LAZY_FILE.url, bytes }] } });
      expect(result, `${mode} ${JSON.stringify(result)}`)
        .toMatchObject({ status: 0, stdout: "ok\n", stderr: "", diagnostics: [] });
    }
  }
}, 120_000);
