import { copyFileSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/binary-resolver";
import { ABI_SYSCALLS } from "../src/generated/abi";
import type { DirectSyscallCount } from "../src/kernel-protocol-shared";
import { NodeKernelHost, type NodeKernelHostOptions } from "../src/node-kernel-host";
import { DEFAULT_MOUNT_SPEC } from "../src/vfs/default-mounts";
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
  "image in the older format": { reads: true, paths: true },
  "image file": { reads: true, paths: true },
  "KIFS volume": { reads: true, paths: true },
  "journaled KIFS computer": { reads: true, paths: true },
  // A path might name the host mount, but an open image file does not.
  "image beside a host mount": { reads: true, paths: false },
  // Journals each change to host storage as it happens. Only an image in the
  // older format can start one: any other becomes a journaled KIFS computer.
  "legacy saved computer": { reads: false, paths: false },
} as const;
type Root = keyof typeof roots;

const readCalls = ["Read", "Pread", "Fstat", "Llseek"] as const;
// Listing a directory asks the host about any mount below it.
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

function options(root: Root, state: string): NodeKernelHostOptions {
  switch (root) {
    case "image": return { rootfsImage: storage.image };
    case "image in the older format": return { rootfsImage: storage.olderImage };
    case "image file": return { rootfsImageFile: join(directory, "image") };
    case "image beside a host mount": return {
      rootfsImage: storage.image,
      rootfsMountSpec: [...DEFAULT_MOUNT_SPEC, { path: "/mnt/session", source: "scratch" }],
    };
    case "legacy saved computer": return {
      rootfsImage: storage.olderImage, kifsUpgradeProfile: "legacy",
      experimentalResizablePersistencePath: join(state, "computer"),
    };
    case "KIFS volume":
      // The program changes the volume, so each run has its own.
      copyFileSync(join(directory, "volume"), join(state, "volume"));
      return { rootfsImageFile: join(state, "volume"), experimentalKifsV3Identity: storage.volumeIdentity };
    case "journaled KIFS computer": return {
      rootfsImageFile: join(directory, "checked"),
      rootfsPersistentImageBinding: { identitySha256: storage.checkedIdentity, dataCachePages: 1, indexCachePages: 1 },
      experimentalResizablePersistencePath: join(state, "computer"),
      kifsUpgradeProfile: "development", journalEnabled: true,
    };
  }
}

async function run(root: Root, mode: string, extra: NodeKernelHostOptions = {}) {
  const state = mkdtempSync(join(directory, "state-"));
  const output = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
  const host = new NodeKernelHost({
    ...options(root, state), exchange: { activation: "off" },
    onStdout: (_pid, bytes) => { output.stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { output.stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: diagnostic => {
      // Making a new computer's first volume reports its steps.
      if (diagnostic.source !== "Filesystem upgrade") output.diagnostics.push(diagnostic);
    },
    ...extra,
  });
  try {
    await host.init(kernel);
    const { exit } = await host.spawnFromVfs("/bin/probe", ["probe", mode], { uid: 0, gid: 0 });
    const status = await exit;
    const counts = await host.getDirectSyscallCounts();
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
  // The legacy overlay's journal has the computer's own name.
  expect(names.includes("computer"), context).toBe(root === "legacy saved computer");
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
});

it("files on a saved computer read back exactly while its journal is compacted", async () => {
  const quiet = await run("journaled KIFS computer", "warm");
  const result = await run("journaled KIFS computer", "churn");
  expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stdout: "ok\n", stderr: "", diagnostics: [] });
  expect(counted(result.counts, ABI_SYSCALLS.Pread).direct, JSON.stringify(result.counts)).toBeGreaterThan(1000);
  // Only compaction writes the volume, so the 1 MiB file reached it that way.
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
  for (const directSyscalls of [true, false]) {
    const result = await run("image", "lazy", { rootfsImage, directSyscalls,
      rootfsLazyAssets: [{ url: LAZY_FILE.url, bytes, size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") }] });
    expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stdout: "ok\n", stderr: "", diagnostics: [] });
  }
}, 120_000);
