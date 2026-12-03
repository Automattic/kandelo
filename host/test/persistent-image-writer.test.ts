import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { Worker } from "node:worker_threads";
import { pathToFileURL } from "node:url";
import { createRequire } from "node:module";
import { upgradeCuts, exerciseOwnerLoss, exerciseLibraryJournalBootLoss, exerciseLibraryJournalCheckpointQuota, libraryJournalCuts,
  findActiveBlockOffset, type OwnerAction, type OwnerResult } from "./fixtures/kifs-upgrade-cuts";
import { replayPowerCut, type DiskImage, type StorageEvent, type UnflushedWrites } from "./fixtures/kifs-power-loss";
import { writeCheckedUpgradeSource } from "./fixtures/kifs-upgrade-source";
import { tmpdir } from "node:os";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import type { PositionedImageTarget } from "../../images/vfs/lib/positioned-image-targets";
import { resolveBinary } from "../src/binary-resolver";
import { ERRNO } from "../src/generated/abi";
import { HostFileSystem } from "../src/vfs/host-fs";
import { NodeKernelHost } from "../src/node-kernel-host";
import { CentralizedKernelWorker } from "../src/kernel-worker";
import { NodePlatformIO } from "../src/platform/node";
import { DESKTOP_MEMORY_PROFILE } from "../src/runtime-memory-profile";
import { capacityProgram } from "./fixtures/kifs-v3-guest";
import { NodeImageReader } from "../src/vfs/node-image-reader";
import { OverlayStorageFile } from "../src/vfs/overlay-storage";
import { bootStandaloneKifsJournal, type StandaloneKifsJournalFiles } from "../src/vfs/standalone-kifs-journal";

const moduleBytes = () => new Uint8Array(readFileSync(resolveBinary("kandelo_image_module_positioned32.wasm")));

type TracedOwner = { result: OwnerResult; trace: StorageEvent[] };

function upgradeWorker(directory: string, identity: string) {
  const loader = pathToFileURL(createRequire(import.meta.url).resolve("tsx/esm/api")).href;
  const fixture = new URL("./fixtures/kifs-upgrade-node-worker.ts", import.meta.url).href;
  const entry = new URL("data:text/javascript," + encodeURIComponent(
    `import { tsImport } from ${JSON.stringify(loader)}; await tsImport(${JSON.stringify(fixture)}, ${JSON.stringify(import.meta.url)});`,
  ));
  const kernelPath = process.env.KANDELO_KIFS_BENCH_KERNEL ?? resolveBinary("kernel.wasm");
  function boot(action: OwnerAction): Promise<OwnerResult>;
  function boot(action: OwnerAction, traceStorage: true): Promise<TracedOwner>;
  async function boot(action: OwnerAction, traceStorage = false): Promise<OwnerResult | TracedOwner> {
    const worker = new Worker(entry, { workerData: { action, directory, identity, kernelPath, traceStorage }, execArgv: [] });
    try {
      return await new Promise<OwnerResult | TracedOwner>((resolve, reject) => {
        worker.once("message", resolve);
        worker.once("error", reject);
        worker.once("exit", code => reject(new Error(`upgrade worker exited before reporting (${code})`)));
      });
    } finally { await worker.terminate(); }
  }
  return boot;
}

function snapshot(directory: string): DiskImage {
  return new Map(readdirSync(directory).filter(name => name !== "base.img")
    .map(name => [name, new Uint8Array(readFileSync(join(directory, name)))]));
}

function restore(directory: string, image: DiskImage) {
  for (const name of readdirSync(directory)) {
    if (name !== "base.img") rmSync(join(directory, name));
  }
  for (const [name, bytes] of image) writeFileSync(join(directory, name), bytes);
}

async function temporary(operation: (directory: string, filesystem: KandeloImageFs, open: (name: string) => OverlayStorageFile) => Promise<void>) {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-image-writer-"));
  const filesystem = KandeloImageFs.createPositioned(moduleBytes());
  const owned: OverlayStorageFile[] = [];
  try {
    await operation(directory, filesystem, name => {
      const target = OverlayStorageFile.open(new HostFileSystem(directory), `/${name}`);
      owned.push(target);
      return target;
    });
  } finally {
    filesystem.reset();
    for (const target of owned) target.close();
    rmSync(directory, { recursive: true, force: true });
  }
}

describe("Rust persistent image writer through real Wasm and Node files", () => {
  it.each(libraryJournalCuts)("recovers a journaled Library boot interrupted at %s", async cut => {
    const directory = mkdtempSync(join(tmpdir(), "kifs-library-first-cut-"));
    try {
      const { identity } = await writeCheckedUpgradeSource(directory);
      await exerciseLibraryJournalBootLoss(cut, upgradeWorker(directory, identity));
    } finally { rmSync(directory, { recursive: true, force: true }); }
  }, 90_000);

  it("recovers an acknowledged journaled Library write after checkpoint quota and owner loss", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kifs-library-checkpoint-quota-"));
    try {
      const { identity } = await writeCheckedUpgradeSource(directory);
      await exerciseLibraryJournalCheckpointQuota(upgradeWorker(directory, identity));
    } finally { rmSync(directory, { recursive: true, force: true }); }
  }, 90_000);

  it.each(upgradeCuts)("recovers a real saved volume after worker termination at %s", async cut => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-upgrade-cut-"));
    try {
      const { identity } = await writeCheckedUpgradeSource(directory);
      await exerciseOwnerLoss(cut, upgradeWorker(directory, identity), process.env.KANDELO_KIFS_EXPECT_INDEX_QUOTA === "1");
    } finally { rmSync(directory, { recursive: true, force: true }); }
  }, 90_000);

  it.skipIf(process.platform !== "linux" && process.platform !== "darwin")(
    "retries a staged upgrade when the directory flush is refused before activation", async () => {
      const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-directory-quota-"));
      try {
        const { identity } = await writeCheckedUpgradeSource(directory);
        const boot = upgradeWorker(directory, identity);
        const initial = await boot("seed-sealed");
        await boot("recover");
        const before = snapshot(directory);
        const { result, trace } = await boot("directory-quota", true);
        expect(result).toMatchObject({ volume: false, generation: initial.generation });
        expect(trace.some(event => event.kind === "write" && event.file.startsWith("legacy.activation"))).toBe(false);
        expect(snapshot(directory).get("legacy.activation0")).toEqual(before.get("legacy.activation0"));
        expect(await boot("verify-deferred")).toMatchObject({ volume: false, value: 83 });
        expect(await boot("retry")).toMatchObject({ volume: true, generation: initial.generation! + 1, value: 83 });
        expect(await boot("verify-deferred")).toMatchObject({ volume: true, value: 83 });
      } finally { rmSync(directory, { recursive: true, force: true }); }
    }, 90_000,
  );

  // 2026-11-30: Each cut starts a fresh Wasm worker. Allow slower hosts
  // to finish the full sweep under CI load.
  it.each(["active root", "staged upgrade", "live compaction"] as const)("replays power cuts during %s publication", async scope => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-power-cut-"));
    try {
      const { identity } = await writeCheckedUpgradeSource(directory);
      const boot = upgradeWorker(directory, identity);
      let predecessor = await boot("seed-sealed");
      await boot("recover"); // Also sync a file created after the checkpoint.
      const active = scope === "active root";
      if (scope !== "staged upgrade") predecessor = await boot("retry");
      if (active) await boot("seed-active-boundary");
      const initial = snapshot(directory);
      const action = active ? "publish-active-boundary" : scope === "staged upgrade" ? "retry" : "compact";
      const { result, trace } = await boot(action, true);
      const publicationWrites = trace.flatMap((event, index) => {
        if (event.kind !== "write") return [];
        const publishes = active
          ? event.file.endsWith(".volume") && event.offset < 8192
          : /^legacy\.activation[01]$/.test(event.file);
        return publishes ? [{ index, file: event.file }] : [];
      });
      expect(publicationWrites).toHaveLength(2);
      const first = publicationWrites[0];
      const firstFlush = trace.findIndex((event, index) => index > first.index
        && event.kind === "flush" && event.file === first.file);
      expect(firstFlush).toBeGreaterThan(first.index);
      expect(firstFlush).toBeLessThan(publicationWrites[1].index);
      const second = publicationWrites[1];
      const secondFlush = trace.findIndex((event, index) => index > second.index
        && event.kind === "flush" && event.file === second.file);
      expect(secondFlush).toBeGreaterThan(second.index);
      if (active) {
        const writeAck = trace.findIndex(event => event.kind === "ack" && event.phase === "write");
        const syncAck = trace.findIndex(event => event.kind === "ack" && event.phase === "sync");
        expect(writeAck).toBeGreaterThan(0);
        expect(syncAck).toBeGreaterThan(secondFlush);
        expect(trace.slice(writeAck + 1, first.index).some(event => event.kind === "write")).toBe(true);
      }
      const final = snapshot(directory);
      if (scope === "staged upgrade") {
        for (const { file } of publicationWrites) {
          expect(Buffer.from(final.get(file)!).readUInt32LE(4)).toBe(2);
        }
        const revisionOf = (suffix: string) => [...final].filter(([name]) => name.endsWith(suffix))
          .map(([, bytes]) => Buffer.from(bytes).readUInt32LE(4));
        expect(revisionOf(".volume")).toEqual([4]);
        expect(revisionOf(".volume-seal")).toEqual([2]);
      }
      const directorySupported = process.platform === "linux" || process.platform === "darwin";
      if (directorySupported && !active) {
        const lastNewName = trace.findLastIndex((event, index) => index < first.index && event.kind === "create");
        expect(lastNewName).toBeGreaterThanOrEqual(0);
        expect(trace.slice(lastNewName + 1, first.index).some(event => event.kind === "directory-flush")).toBe(true);
      }
      expect(replayPowerCut(initial, trace, "discard", directorySupported)).toEqual(final);
      const finalOwner = await boot(active ? "inspect-power-boundary" : "inspect-generation-power");
      if (!active) expect(finalOwner.generation).toBe(predecessor.generation! + 1);
      let trials = 0;
      for (const [index, event] of trace.entries()) {
        const choices: UnflushedWrites[] = ["discard", "complete"];
        if (event.kind === "write" && event.bytes.length > 1) {
          choices.push("torn-prefix", "torn-suffix", "last-write");
        }
        for (const choice of choices) {
          const label = `${scope}, I/O ${index} (${event.kind}), ${choice}`;
          const image = replayPowerCut(initial, trace.slice(0, index + 1), choice, directorySupported);
          restore(directory, image);
          const published = index >= firstFlush
            || (choice === "complete" && index >= first.index)
            || (choice === "last-write" && index === first.index);
          const recovered = await boot(active ? "inspect-power-boundary" : "inspect-generation-power");
          expect(recovered, label).toMatchObject(active
            ? { value: published ? 42 : 41 }
            : { value: 83, volume: published || predecessor.volume,
              generation: published ? finalOwner.generation : predecessor.generation });
          trials++;
        }
      }
      if (active) {
        expect(result.value).toBe(42);
        // 2026-11-28: Find a block of the synced value even when buffered
        // storage first sends the payload after the guest's write returns.
        let dataOffset: number | undefined;
        for (const event of trace.slice(0, first.index)) {
          if (event.kind !== "write" || event.file !== first.file || event.offset < 8192) continue;
          const block = findActiveBlockOffset(event.bytes, 42);
          if (block !== undefined) dataOffset = event.offset + block;
        }
        if (dataOffset === undefined) throw new Error("missing a positioned write of the synced data");
        const image = new Map(final);
        const damaged = final.get(first.file)!.slice();
        // Keep both new roots while losing data from an acknowledged flush.
        expect(damaged[dataOffset]).toBe(42);
        damaged[dataOffset] ^= 1;
        image.set(first.file, damaged);
        restore(directory, image);
        await expect(boot("inspect-power-boundary")).rejects.toThrow(/errno 5|incomplete publication/i);

        // 2026-11-27: Model a device losing both acknowledged root writes
        // while retaining the appended extent. Only the external log knows
        // that recovery of the earlier, consistent state lost a newer sync.
        expect(second.file).toBe(first.file);
        const old = initial.get(first.file)!;
        const lostRoots = final.get(first.file)!.slice();
        for (const root of publicationWrites) {
          const event = trace[root.index];
          if (event.kind !== "write") throw new Error("missing root write");
          lostRoots.set(old.subarray(event.offset, event.offset + event.bytes.length), event.offset);
        }
        image.set(first.file, lostRoots);
        restore(directory, image);
        expect(await boot("inspect-power-boundary")).toMatchObject({ value: 41 });
      } else if (scope === "staged upgrade") {
        // File-content flushes alone do not model durability of a new name.
        // An acknowledged control with a missing successor must fail closed.
        const successorFiles = [...final.keys()].filter(name => /\.volume(?:-seal)?$/.test(name));
        if (directorySupported) {
          // File flushes and both controls can survive even when the name
          // acknowledgement is lost. The modeled image must reproduce that.
          const nameAck = trace.findLastIndex((event, index) => index < first.index && event.kind === "directory-flush");
          const missingNames = replayPowerCut(initial,
            trace.slice(0, secondFlush + 1).filter((_, index) => index !== nameAck), "discard", true);
          for (const name of successorFiles) expect(missingNames.has(name)).toBe(false);
          restore(directory, missingNames);
          await expect(boot("inspect-generation-power")).rejects.toThrow(/no valid journal generation/i);
        }
        expect(successorFiles).toHaveLength(2);
        for (const missing of successorFiles) {
          const image = new Map(final);
          image.delete(missing);
          restore(directory, image);
          await expect(boot("recover"), missing).rejects.toThrow(/no valid journal generation/i);
        }
      }
      console.log(`KIFS simulated power cuts during ${scope}: ${trials}`);
    } finally { rmSync(directory, { recursive: true, force: true }); }
  }, 360_000);

  it("refuses damaged active KIFS authority while the old journal is still readable", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kifs-authority-"));
    try {
      const checked = await writeCheckedUpgradeSource(directory);
      const kernel = Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer;
      const journal = join(directory, "computer");
      const boot = async (phase: "seed" | "upgrade" | "recover", identity = checked.identity) => {
        const host = new NodeKernelHost({ rootfsImageFile: checked.path,
          rootfsPersistentImageBinding: { identitySha256: identity, dataCachePages: 1, indexCachePages: 1 },
          experimentalResizablePersistencePath: journal, requireExistingRootfsPersistence: phase !== "seed",
          kifsUpgradeProfile: phase === "upgrade" ? "development" : phase === "seed" ? "legacy" : undefined });
        try {
          await host.init(kernel);
          if (phase === "seed") await host.writeFileToVfs("/saved", Uint8Array.of(1), 0o600);
          if (phase === "upgrade") await host.writeFileToVfs("/saved", Uint8Array.of(2), 0o600);
          return await host.readFileFromVfs("/saved");
        } finally { await host.destroy(); }
      };
      await boot("seed");
      const source = readFileSync(journal);
      await boot("upgrade");
      expect(existsSync(journal)).toBe(false);
      // Simulate storage restored from a stale backup after activation.
      writeFileSync(journal, source);
      const files = ["activation0", "activation1", "g0.volume", "g0.volume-seal"] as const;
      const path = (file: typeof files[number]) => journal + "." + file;
      const saved = new Map(files.map(file => [file, readFileSync(path(file))]));
      for (const damage of ["missing controls", "corrupt controls", "missing volume", "wrong seal", "wrong base"]) {
        if (damage.endsWith("controls")) {
          for (const replica of ["activation0", "activation1"] as const) {
            if (damage === "missing controls") rmSync(path(replica));
            else writeFileSync(path(replica), Buffer.alloc(128, 9));
          }
        } else if (damage === "missing volume") rmSync(path("g0.volume"));
        else if (damage === "wrong seal") {
          const bytes = Buffer.from(saved.get("g0.volume-seal")!);
          bytes[bytes.length - 1] ^= 1;
          writeFileSync(path("g0.volume-seal"), bytes);
        }
        await expect(boot("recover", damage === "wrong base" ? "00".repeat(32) : checked.identity), damage).rejects.toThrow();
        expect(readFileSync(journal), damage).toEqual(source);
        for (const [file, bytes] of saved) writeFileSync(path(file), bytes);
        expect(await boot("recover"), damage).toEqual(Uint8Array.of(2));
      }
    } finally { rmSync(directory, { recursive: true, force: true }); }
  }, 90_000);

  it("initializes, rotates, and reopens a saved journaled Library computer", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kifs-saved-journal-"));
    try {
      const checked = await writeCheckedUpgradeSource(directory);
      const kernel = Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer;
      const guest = Uint8Array.from(readFileSync(capacityProgram)).buffer;
      const journal = join(directory, "library");
      const run = async (mode: "create" | "reopen") => {
        let output = "";
        const collect = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
        const host = new NodeKernelHost({
          rootfsImageFile: checked.path,
          rootfsPersistentImageBinding: { identitySha256: checked.identity, dataCachePages: 1, indexCachePages: 1 },
          experimentalResizablePersistencePath: journal,
          requireExistingRootfsPersistence: mode === "reopen",
          ...(mode === "create" ? { kifsUpgradeProfile: "development", journalEnabled: true } as const : {}),
          onStdout: collect, onStderr: collect,
        });
        try {
          await host.init(kernel);
          const action = mode === "create" ? "sustain-journal" : "verify-journal";
          expect(await host.spawn(guest, ["kifs-capacity", action, "/"], { uid: 0, gid: 0 }), output).toBe(0);
          return output.match(/^journal rollover inode=\d+ links=2 bytes=\d+$/m)?.[0];
        } finally {
          await host.destroy();
          expect(host.getPersistenceShutdownFailure()).toBeNull();
        }
      };
      const saved = await run("create");
      expect(saved).toMatch(/bytes=229376$/);
      expect(await run("reopen")).toBe(saved);
      const names = readdirSync(directory);
      const log = names.find(name => name.endsWith(".volume-redo"));
      const seal = names.find(name => name.endsWith(".volume-seal"));
      expect(log).toBeDefined();
      expect(seal).toBeDefined();
      expect(readFileSync(join(directory, seal!)).readUInt32LE(4)).toBe(5);
      expect(readFileSync(join(directory, log!)).subarray(0, 8)).toEqual(Buffer.from("KIFSWAL\x02"));
      const missingLog = join(directory, log!);
      const bytes = readFileSync(missingLog);
      rmSync(missingLog);
      await expect(run("reopen")).rejects.toThrow(/no valid journal generation/);
      expect(existsSync(missingLog)).toBe(false);
      writeFileSync(missingLog, bytes);
      expect(await run("reopen")).toBe(saved);
    } finally { rmSync(directory, { recursive: true, force: true }); }
  }, 120_000);

  it.each(["development", "custom"] as const)("upgrades a checked saved %s computer and boots its activated volume", async profile => {
    await temporary(async (directory, filesystem, open) => {
      filesystem.setImageCapacity(8 * 1024 * 1024);
      filesystem.writeFile("/base-file", new TextEncoder().encode("checked base"), 0o644);
      const checked = await filesystem.exportPersistentImageTo(open("base.img"), "sha256");
      const journal = join(directory, "computer");
      const kernel = Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer;
      const guest = Uint8Array.from(readFileSync(capacityProgram)).buffer;
      let objects: string | undefined;
      let legacyBlocks: string | undefined;
      for (const phase of ["seed", "upgrade", "reopen"]) {
        let output = "";
        const diagnostics: string[] = [];
        const write = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
        const host = new NodeKernelHost({
          rootfsImageFile: join(directory, "base.img"),
          rootfsPersistentImageBinding: { identitySha256: checked.identitySha256, dataCachePages: 1, indexCachePages: 1 },
          experimentalResizablePersistencePath: journal, requireExistingRootfsPersistence: phase !== "seed",
          kifsUpgradeProfile: phase === "upgrade" ? profile : undefined,
          onHostDiagnostic: event => diagnostics.push(event.message), onStdout: write, onStderr: write,
        });
        try {
          await host.init(kernel);
          expect(new TextDecoder().decode((await host.readFileFromVfs("/base-file"))!)).toBe("checked base");
          const code = await host.spawn(guest, ["kifs-capacity", phase === "seed" ? "seed-saved" : "check-saved", "/"], { uid: 0, gid: 0 });
          expect(code, output).toBe(0);
          const ids = output.match(/^saved objects .+$/m)?.[0];
          const geometry = output.match(/^geometry (\d+) (\d+)$/m);
          expect(ids).toBeDefined();
          expect(geometry).not.toBeNull();
          if (phase === "seed") {
            objects = ids;
            legacyBlocks = geometry![1];
            expect(Number(geometry![2])).toBeGreaterThan(0);
          } else {
            expect(ids).toBe(objects);
            expect(geometry!.slice(1)).toEqual([profile === "development" ? "262144" : legacyBlocks, "0"]);
            if (phase === "upgrade") {
              await host.writeFileToVfs("/after-upgrade", Uint8Array.of(83), 0o600);
            } else {
              expect(await host.readFileFromVfs("/after-upgrade")).toEqual(Uint8Array.of(83));
            }
          }
          expect(diagnostics.filter(message => message.includes("Upgrading the saved filesystem"))).toHaveLength(phase === "upgrade" ? 1 : 0);
        } finally { await host.destroy(); }
        expect(host.getPersistenceShutdownFailure()).toBeNull();
      }
    });
  }, 120_000);

  it("stages and verifies a standalone KIFS v3 volume in a positioned file", async () => {
    await temporary(async (directory, filesystem, open) => {
      filesystem.writeFile("/source", new TextEncoder().encode("content"));
      filesystem.symlink("source", "/alias");
      filesystem.registerLazyFile("/deferred", "https://example.invalid/v3-deferred.wasm", 32_768, 0o755);
      filesystem.setImageMetadata({ version: 1, createdBy: "KIFS v3 staging fixture" });
      const identity = new Uint8Array(32).fill(19);
      const target = open("volume.kifs");
      const length = filesystem.stageKifsV3To(target, 262_144, identity);
      expect(length).toBe(target.len());
      expect(length).toBeLessThan(64 * 1024);
      const bytes = readFileSync(join(directory, "volume.kifs"));
      expect(bytes.subarray(0, 4).toString()).toBe("KIFS");
      expect(bytes.readUInt32LE(4)).toBe(4);
      expect(bytes.readBigUInt64LE(24)).toBe(262_144n);
      expect(bytes.subarray(96, 128)).toEqual(Buffer.from(identity));
      expect(bytes.includes(Buffer.from("https://example.invalid/v3-deferred.wasm"))).toBe(true);
      expect(bytes.includes(Buffer.from("KIFS v3 staging fixture"))).toBe(true);
      expect(bytes.subarray(4096, 4096 + 168)).toEqual(bytes.subarray(0, 168));
      expect(() => filesystem.stageKifsV3To(target, 262_144, identity))
        .toThrow(expect.objectContaining({ errno: ERRNO.EEXIST }));
      expect(readFileSync(join(directory, "volume.kifs"))).toEqual(bytes);
    });
  });

  it.each(["retry", "uncertain"] as const)("hands off a mounted KIFS journal over three host slots (%s)", async outcome => {
    await temporary(async (directory, filesystem, open) => {
      const startingIdentity = new Uint8Array(32).fill(19);
      let current = open("source.kifs");
      let currentLog = open("source.redo");
      filesystem.writeFile("/source", Uint8Array.of(1));
      filesystem.stageKifsV3To(current, 262_144, startingIdentity);
      const artifact = readFileSync(process.env.KANDELO_KIFS_BENCH_KERNEL ?? resolveBinary("kernel.wasm"));
      const boot = async (checkpoint: OverlayStorageFile, log: OverlayStorageFile, identity: Uint8Array, initialize: boolean) => {
        const worker = new CentralizedKernelWorker(
          { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true,
            kernelMaxPages: outcome === "retry" ? DESKTOP_MEMORY_PROFILE.kernelMaxPages : 1024 },
          new NodePlatformIO(),
        );
        worker.configureKifsV3Root(checkpoint, Buffer.from(identity).toString("hex"), false, { storage: log, initialize });
        await worker.init(Uint8Array.from(artifact).buffer);
        return worker;
      };
      const worker = await boot(current, currentLog, startingIdentity, true);
      const source = new Uint8Array(224 * 1024);
      const write = (value: number) => {
        source.fill(value);
        worker.rootfsWriteFile("/source", source, 0o640);
        worker.syncRootfsPersistence();
      };
      const targetIdentity = new Uint8Array(32).fill(83);
      const target = open("target.kifs");
      const targetLog = open("target.redo");
      const selector = open("selector");
      const backend = new HostFileSystem(directory);
      const select = () => {
        // The real owner still supplies its authority format. This fixture
        // records the selection before either live handle switches.
        if (process.platform === "linux" || process.platform === "darwin") backend.flushRootDirectory();
        selector.writeAllAt(0, targetIdentity);
        selector.flush();
      };
      const identity = Buffer.from(targetIdentity).toString("hex");
      if (outcome === "uncertain") {
        write(7);
        const acknowledgementLost = new Error("activation acknowledgement lost");
        expect(() => worker.rotateKifsJournal(target, targetLog, identity, () => {
          select();
          throw acknowledgementLost;
        })).toThrow(acknowledgementLost);
        expect(() => worker.rootfsWriteFile("/source", Uint8Array.of(2), 0o640)).toThrow(/publication is unconfirmed/);
        expect(current.len()).toBeGreaterThan(0);
        expect(currentLog.len()).toBeGreaterThan(8192);
        const reopened = await boot(target, targetLog, new Uint8Array(readFileSync(join(directory, "selector"))), false);
        expect(reopened.rootfsReadFile("/source")).toEqual(source);
        return;
      }

      write(7);
      const refused = open("quota.redo");
      const quota = Object.assign(new Error("successor log quota"), { code: "ENOSPC" });
      refused.flush = () => { throw quota; };
      expect(() => worker.rotateKifsJournal(open("quota.kifs"), refused, identity,
        () => { throw new Error("refused preparation must stop before publication"); })).toThrow(quota);
      expect(worker.rootfsReadFile("/source")).toEqual(source);
      for (let value = 8; value <= 21; value++) write(value);
      expect(worker.kifsCompactionNeeded()).toBe(true);
      const before = currentLog.len();
      worker.rotateKifsJournal(target, targetLog, identity, () => {
        const codec = worker.overlayActivationCodec();
        expect(codec.compareGenerations({ slot: "g1", generation: 1 }, { slot: "g2", generation: 2 })).toBeLessThan(0);
        select();
        return true;
      });
      expect(worker.kifsCompactionNeeded()).toBe(false);
      current.truncate(0);
      current.flush();
      currentLog.truncate(0);
      currentLog.flush();
      current = target;
      currentLog = targetLog;
      expect(worker.rootfsReadFile("/source")).toEqual(source);
      console.log("KIFS journal handoff " + JSON.stringify({ journalBytesBefore: before,
        journalBytesAfter: currentLog.len(), checkpointBytes: current.len() }));
      write(22);
      const reopened = await boot(current, currentLog, new Uint8Array(readFileSync(join(directory, "selector"))), false);
      expect(reopened.rootfsReadFile("/source")).toEqual(source);
    });
  }, 90_000);

  it.each(["quota", "lost acknowledgement", "a torn bootstrap anchor"] as const)("recovers standalone journal maintenance after %s", async fault => {
    await temporary(async (directory, filesystem, open) => {
      const identity = new Uint8Array(32).fill(45);
      const checkpoint = open("legacy.checkpoint");
      filesystem.writeFile("/source", Uint8Array.of(1));
      filesystem.stageKifsV3To(checkpoint, 262_144, identity);
      checkpoint.close();
      const backend = new HostFileSystem(directory);
      const artifact = readFileSync(process.env.KANDELO_KIFS_BENCH_KERNEL ?? resolveBinary("kernel.wasm"));
      const bytes = Uint8Array.from(artifact).buffer;
      const quota = Object.assign(new Error("successor log quota"), { code: "ENOSPC" });
      const lost = new Error("activation acknowledgement lost");
      const torn = new Error("activation write stopped after three bytes");
      let inject = true;
      let replicaFlushes = 0;
      let repairBlocked = false;
      let retirementBlocked = false;
      let retirementFlushes = 0;
      const boot = async (mode: "create" | "open") => {
        const handles: OverlayStorageFile[] = [];
        const files: StandaloneKifsJournalFiles = {
          async open(file, create) {
            if (!create && !existsSync(join(directory, file))) return null;
            const storage = open(file);
            handles.push(storage);
            const flush = storage.flush.bind(storage);
            const write = storage.writeAllAt.bind(storage);
            storage.writeAllAt = (offset, bytes) => {
              if (repairBlocked && file === "activation1") throw quota;
              if (inject && fault === "a torn bootstrap anchor" && file === "activation0") {
                write(offset, bytes.subarray(0, 3));
                flush();
                throw torn;
              }
              write(offset, bytes);
            };
            storage.flush = () => {
              if (!inject && file === "legacy.log") {
                retirementFlushes++;
                if (retirementBlocked) throw quota;
              }
              if (inject && fault === "quota" && file === "g0.log") {
                inject = false;
                throw quota;
              }
              flush();
              if (inject && fault === "lost acknowledgement" && file === "activation0" && ++replicaFlushes === 2) {
                throw lost;
              }
            };
            return storage;
          },
          flushDirectory: () => backend.flushRootDirectory(),
        };
        const worker = new CentralizedKernelWorker({ maxWorkers: 1, dataBufferSize: 65536,
          useSharedMemory: true, kernelMaxPages: DESKTOP_MEMORY_PROFILE.kernelMaxPages }, new NodePlatformIO());
        await worker.init(bytes, true);
        const maintenance = await bootStandaloneKifsJournal(worker, files, Buffer.from(identity).toString("hex"),
          false, mode, () => {}, () => {});
        return { worker, maintenance, close: () => { for (const handle of handles) handle.close(); } };
      };
      const active = await boot("create");
      const committed = Uint8Array.of(7, 8, 9);
      active.worker.rootfsWriteFile("/source", committed, 0o640);
      active.worker.syncRootfsPersistence();
      const oldLog = readFileSync(join(directory, "legacy.log"));
      if (fault === "quota") {
        await expect(active.maintenance.compactNow()).rejects.toBe(quota);
        expect(readFileSync(join(directory, "legacy.log"))).toEqual(oldLog);
        expect(readFileSync(join(directory, "g0.checkpoint"))).toHaveLength(0);
        expect(readFileSync(join(directory, "g0.log"))).toHaveLength(0);
        expect(active.worker.rootfsReadFile("/source")).toEqual(committed);
        await active.maintenance.compactNow();
        expect(readFileSync(join(directory, "legacy.log"))).toHaveLength(0);
      } else if (fault === "lost acknowledgement") {
        await expect(active.maintenance.compactNow()).rejects.toMatchObject({ cause: lost });
        expect(readFileSync(join(directory, "legacy.log"))).toEqual(oldLog);
        expect(() => active.worker.rootfsWriteFile("/source", Uint8Array.of(1), 0o640)).toThrow(/publication is unconfirmed/);
      } else {
        await expect(active.maintenance.compactNow()).rejects.toMatchObject({ cause: torn });
        expect(readFileSync(join(directory, "legacy.log"))).toEqual(oldLog);
        expect(readFileSync(join(directory, "activation0"))).toHaveLength(3);
        expect(existsSync(join(directory, "g0.log"))).toBe(false);
      }
      await active.maintenance.stop();
      active.close();
      inject = false;
      const reopened = await boot("open");
      expect(reopened.worker.rootfsReadFile("/source")).toEqual(committed);
      if (fault === "a torn bootstrap anchor") {
        await reopened.maintenance.compactNow();
        expect(readFileSync(join(directory, "legacy.log"))).toHaveLength(0);
        expect(reopened.worker.rootfsReadFile("/source")).toEqual(committed);
      } else if (fault === "lost acknowledgement") {
        repairBlocked = true;
        await expect(reopened.maintenance.compactNow()).rejects.toBe(quota);
        expect(readFileSync(join(directory, "legacy.log"))).toEqual(oldLog);
        expect(existsSync(join(directory, "g1.log"))).toBe(false);
        expect(reopened.worker.rootfsReadFile("/source")).toEqual(committed);

        repairBlocked = false;
        retirementBlocked = true;
        await expect(reopened.maintenance.compactNow()).rejects.toBe(quota);
        expect(readFileSync(join(directory, "activation0"))).toEqual(readFileSync(join(directory, "activation1")));
        expect(readFileSync(join(directory, "legacy.log"))).toHaveLength(0);
        expect(retirementFlushes).toBe(1);
        expect(existsSync(join(directory, "g1.log"))).toBe(false);

        retirementBlocked = false;
        await reopened.maintenance.compactNow();
        expect(retirementFlushes).toBe(2);
        expect(readFileSync(join(directory, "g1.log")).length).toBeGreaterThan(0);
        expect(reopened.worker.rootfsReadFile("/source")).toEqual(committed);
      }
      await reopened.maintenance.stop();
      reopened.close();
      if (fault === "lost acknowledgement") {
        const final = await boot("open");
        expect(final.worker.rootfsReadFile("/source")).toEqual(committed);
        expect(readFileSync(join(directory, "legacy.log"))).toHaveLength(0);
        await final.maintenance.stop();
        final.close();
      }
    });
  }, 90_000);

  it.each([false, true])("checks positioned import bytes with native SHA-256 before parsing (short reads: %s)", async shortReads => {
    await temporary(async (_directory, filesystem) => {
      filesystem.writeFile("/source", Uint8Array.from({ length: 256 * 1024 + 19 }, (_, index) => index % 251));
      const source = filesystem.exportImage();
      const digest = createHash("sha256").update(source).digest("hex");
      let largest = 0;
      const readAt = (offset: number, destination: Uint8Array) => {
        largest = Math.max(largest, destination.length);
        const bytes = source.subarray(offset, offset + Math.min(destination.length, shortReads ? 137 : destination.length));
        destination.set(bytes);
        return bytes.length;
      };
      const loaded = KandeloImageFs.createFromPositionedImage(moduleBytes(), source.length, readAt, undefined, digest);
      try { expect(loaded.readFile("/source")).toEqual(filesystem.readFile("/source")); }
      finally { loaded.reset(); }
      expect(largest).toBeLessThanOrEqual(65536);
      let observed = 0;
      expect(() => KandeloImageFs.createFromPositionedImage(moduleBytes(), source.length, (offset, destination) => {
        observed += destination.length;
        return readAt(offset, destination);
      }, undefined, "00".repeat(32))).toThrow(/verifyPositionedSource/);
      expect(observed).toBeGreaterThanOrEqual(source.length);
      expect(() => KandeloImageFs.createFromPositionedImage(moduleBytes(), source.length, () => -12, undefined, digest))
        .toThrow(expect.objectContaining({ errno: 12 }));
      expect(() => KandeloImageFs.createFromPositionedImage(moduleBytes(), source.length, () => 0, undefined, digest))
        .toThrow(expect.objectContaining({ errno: 5 }));
    });
  });

  it.each(["crc32c", "sha256"] as const)("exports, checks and derives a demand-verified %s base", async policy => {
    await temporary(async (directory, filesystem, open) => {
      const content = new Uint8Array(512 * 1024 + 17);
      for (let index = 0; index < content.length; index++) content[index] = index % 251;
      filesystem.writeFile("/large", content);
      filesystem.symlink("large", "/link");
      const target = open("base.img");
      let largestWrite = 0;
      let largestRead = 0;
      const progress: Array<{ phase: string; bytes: number; total: number }> = [];
      const monitored: PositionedImageTarget = {
        len: target.len.bind(target), truncate: target.truncate.bind(target), flush: target.flush.bind(target),
        writeAllAt: (offset, bytes) => { largestWrite = Math.max(largestWrite, bytes.length); target.writeAllAt(offset, bytes); },
        readExactAt: (offset, bytes) => { largestRead = Math.max(largestRead, bytes.length); target.readExactAt(offset, bytes); },
      };
      const result = await filesystem.exportPersistentImageTo(monitored, policy, { onProgress: update => { progress.push(update); } });
      expect(result.integrityPolicy).toBe(policy);
      expect(result.identitySha256).toMatch(/^[0-9a-f]{64}$/);
      expect(result.physicalLength).toBe(target.len());
      expect(largestWrite).toBeLessThanOrEqual(65536);
      expect(largestRead).toBeLessThanOrEqual(65536);
      expect(progress.filter(update => update.phase === "write").at(-1)?.bytes).toBe(result.payloadLength);
      expect(progress.filter(update => update.phase === "verify").at(-1)?.bytes).toBe(result.payloadLength);
      const reader = NodeImageReader.open(join(directory, "base.img"), undefined, true);
      const binding = { identitySha256: result.identitySha256, dataCachePages: 1, indexCachePages: 1 };
      let inspectedBytes = 0;
      expect(KandeloImageFs.inspectPersistentImage(moduleBytes(), reader.length, (offset, destination) => {
        inspectedBytes += destination.length;
        return reader.readAt(offset, destination);
      }, result.identitySha256, policy)).toBe(result.payloadLength);
      expect(inspectedBytes).toBe(128);
      const inspected = KandeloImageFs.inspectPersistentImageState(moduleBytes(), reader.length,
        (offset, destination) => reader.readAt(offset, destination), result.identitySha256, policy);
      expect(inspected.payloadLength).toBe(result.payloadLength);
      expect(inspected.memoryPages).toBeGreaterThan(0);
      expect(inspected.memoryPages * 65536).toBeLessThanOrEqual(64 * 1024 * 1024);
      expect(() => KandeloImageFs.inspectPersistentImage(moduleBytes(), reader.length,
        (offset, destination) => reader.readAt(offset, destination), result.identitySha256,
        policy === "crc32c" ? "sha256" : "crc32c")).toThrow(expect.objectContaining({ errno: ERRNO.EINVAL }));
      const wrongIdentity = (result.identitySha256[0] === "0" ? "1" : "0") + result.identitySha256.slice(1);
      expect(() => KandeloImageFs.inspectPersistentImage(moduleBytes(), reader.length,
        (offset, destination) => reader.readAt(offset, destination), wrongIdentity, policy)).toThrow();
      let startupRead = 0;
      const derived = KandeloImageFs.createFromPositionedImage(moduleBytes(), reader.length, (offset, destination) => {
        startupRead += destination.length;
        return reader.readAt(offset, destination);
      }, binding);
      try {
        expect(startupRead).toBeLessThan(result.physicalLength / 2);
        expect(derived.readlink("/link")).toBe("large");
        expect(derived.readFile("/large")).toEqual(content);
        derived.writeFile("/new", new Uint8Array([17, 23]));
        const next = await derived.exportPersistentImageTo(open("derived.img"), policy);
        expect(next.identitySha256).not.toBe(result.identitySha256);
        const nextReader = NodeImageReader.open(join(directory, "derived.img"), undefined, true);
        const restored = KandeloImageFs.createFromPositionedImage(moduleBytes(), nextReader.length,
          (offset, destination) => nextReader.readAt(offset, destination), { ...binding, identitySha256: next.identitySha256 });
        try {
          expect(restored.readFile("/new")).toEqual(new Uint8Array([17, 23]));
          expect(restored.readFile("/large")).toEqual(content);
        } finally { restored.reset(); nextReader.close(); }
      } finally { derived.reset(); reader.close(); }
    });
  }, 60_000);

  it("rejects corruption introduced into stored bytes after flush instead of publishing an identity", async () => {
    await temporary(async (_directory, filesystem, open) => {
      const target = open("damaged.img");
      const damaged: PositionedImageTarget = {
        len: target.len.bind(target), truncate: target.truncate.bind(target),
        readExactAt: target.readExactAt.bind(target), writeAllAt: target.writeAllAt.bind(target),
        flush: () => {
          target.flush();
          const byte = new Uint8Array(1);
          target.readExactAt(135, byte);
          byte[0] ^= 1;
          target.writeAllAt(135, byte);
          target.flush();
        },
      };
      await expect(filesystem.writePersistentImageTo(damaged, 31, "sha256", [new Uint8Array(31)]))
        .rejects.toMatchObject({ errno: ERRNO.EIO });
      await expect(filesystem.writePersistentImageTo(open("retry.img"), 31, "sha256", [new Uint8Array(31)]))
        .resolves.toMatchObject({ payloadLength: 31 });
    });
  });

  it("preserves ENOSPC, refuses incomplete input and never erases a nonempty target", async () => {
    await temporary(async (_directory, filesystem, open) => {
      const target = open("quota.img");
      const limited: PositionedImageTarget = {
        len: target.len.bind(target), truncate: target.truncate.bind(target), flush: target.flush.bind(target),
        readExactAt: target.readExactAt.bind(target),
        writeAllAt: (offset, bytes) => {
          if (Number(offset) >= 128) throw Object.assign(new Error("quota"), { code: "ENOSPC" });
          target.writeAllAt(offset, bytes);
        },
      };
      await expect(filesystem.writePersistentImageTo(limited, 31, "crc32c", [new Uint8Array(31).fill(7)]))
        .rejects.toMatchObject({ errno: ERRNO.ENOSPC });
      const incomplete = open("incomplete.img");
      await expect(filesystem.writePersistentImageTo(incomplete, 31, "crc32c", [new Uint8Array(17)]))
        .rejects.toMatchObject({ errno: ERRNO.EINVAL });
      const existing = open("existing.img");
      existing.writeAllAt(0, new Uint8Array([17, 23]));
      await expect(filesystem.writePersistentImageTo(existing, 31, "sha256", [new Uint8Array(31)]))
        .rejects.toMatchObject({ errno: ERRNO.EINVAL });
      const bytes = new Uint8Array(2);
      existing.readExactAt(0, bytes);
      expect(Array.from(bytes)).toEqual([17, 23]);
    });
  });

  it("keeps a target bound across asynchronous progress, cancellation and refused replacement", async () => {
    await temporary(async (_directory, filesystem, open) => {
      const first = open("first.img");
      const other = open("other.img");
      const controller = new AbortController();
      let announce!: () => void;
      let release!: () => void;
      const entered = new Promise<void>(resolve => { announce = resolve; });
      const blocked = new Promise<void>(resolve => { release = resolve; });
      const pending = filesystem.writePersistentImageTo(first, 31, "sha256", [new Uint8Array(31)], {
        signal: controller.signal,
        onProgress: async () => { announce(); await blocked; },
      });
      await entered;
      await expect(filesystem.writePersistentImageTo(other, 31, "sha256", [new Uint8Array(31)]))
        .rejects.toThrow(/busy/);
      controller.abort();
      await expect(pending).rejects.toMatchObject({ name: "AbortError" });
      expect(other.len()).toBe(0);
      const header = new Uint8Array(128);
      first.readExactAt(0, header);
      expect(header.every(byte => byte === 0)).toBe(true);
      await expect(filesystem.writePersistentImageTo(other, 31, "crc32c", [new Uint8Array(31)]))
        .resolves.toMatchObject({ payloadLength: 31 });
      release();
      await blocked;
    });
  });

  it("aborts while a producer next call is pending and ignores its late result after target reuse", async () => {
    await temporary(async (_directory, filesystem, open) => {
      const first = open("pending.img");
      const nextTarget = open("after-abort.img");
      const controller = new AbortController();
      let announce!: () => void;
      let release!: (result: IteratorResult<Uint8Array>) => void;
      const entered = new Promise<void>(resolve => { announce = resolve; });
      const blocked = new Promise<IteratorResult<Uint8Array>>(resolve => { release = resolve; });
      let returned = 0;
      const input: AsyncIterable<Uint8Array> = {
        [Symbol.asyncIterator]: () => ({
          next: () => { announce(); return blocked; },
          return: async () => { returned++; return { done: true, value: undefined }; },
        }),
      };
      const pending = filesystem.writePersistentImageTo(first, 31, "sha256", input, { signal: controller.signal });
      await entered;
      controller.abort();
      await expect(pending).rejects.toMatchObject({ name: "AbortError" });
      expect(returned).toBe(1);
      await filesystem.writePersistentImageTo(nextTarget, 31, "crc32c", [new Uint8Array(31)]);
      const before = new Uint8Array(nextTarget.len());
      nextTarget.readExactAt(0, before);
      release({ done: false, value: new Uint8Array(31).fill(73) });
      await blocked;
      const after = new Uint8Array(nextTarget.len());
      nextTarget.readExactAt(0, after);
      expect(after).toEqual(before);
      const header = new Uint8Array(128);
      first.readExactAt(0, header);
      expect(header.every(byte => byte === 0)).toBe(true);
    });
  });

  it("does not cancel an export plan started by a verification-progress observer", async () => {
    await temporary(async (_directory, filesystem, open) => {
      filesystem.writeFile("/state", new Uint8Array([17, 23]));
      const native = Reflect.get(filesystem, "exports") as { sm_export_image_cancel(): void };
      let cancellations = 0;
      Reflect.set(filesystem, "exports", { ...native, sm_export_image_cancel: () => {
        cancellations++;
        native.sm_export_image_cancel();
      } });
      let observer: IterableIterator<Uint8Array> | undefined;
      let observedCancellations = -1;
      await filesystem.exportPersistentImageTo(open("base.img"), "sha256", {
        onProgress: progress => {
          if (progress.phase !== "verify" || progress.bytes !== 0) return;
          observer = filesystem.exportImageChunks(4096);
          expect(observer.next().done).toBe(false);
          observedCancellations = cancellations;
        },
      });
      expect(observedCancellations).toBeGreaterThanOrEqual(0);
      expect(cancellations).toBe(observedCancellations);
      expect(observer!.next().done).toBe(false);
      observer!.return?.();
      expect(cancellations).toBe(observedCancellations + 1);
    });
  });

  it("honors an abort between the final progress continuation and identity publication", async () => {
    await temporary(async (_directory, filesystem, open) => {
      const controller = new AbortController();
      await expect(filesystem.writePersistentImageTo(open("final-abort.img"), 31, "crc32c", [new Uint8Array(31)], {
        signal: controller.signal,
        onProgress: progress => {
          if (progress.phase === "verify" && progress.bytes === progress.total) {
            queueMicrotask(() => queueMicrotask(() => queueMicrotask(() => controller.abort())));
          }
        },
      })).rejects.toMatchObject({ name: "AbortError" });
      await expect(filesystem.writePersistentImageTo(open("after-final-abort.img"), 31, "crc32c", [new Uint8Array(31)]))
        .resolves.toMatchObject({ payloadLength: 31 });
    });
  });

  it("releases a superseded native export plan when replacement scratch allocation fails", async () => {
    await temporary(async (_directory, filesystem) => {
      const native = Reflect.get(filesystem, "exports") as { sm_alloc(length: number): number; sm_export_image_cancel(): void };
      let refuse = false;
      let cancellations = 0;
      Reflect.set(filesystem, "exports", { ...native,
        sm_alloc: (length: number) => refuse ? 0 : native.sm_alloc(length),
        sm_export_image_cancel: () => { cancellations++; native.sm_export_image_cancel(); },
      });
      const original = filesystem.exportImageChunks(4096);
      expect(original.next().done).toBe(false);
      refuse = true;
      const refused = filesystem.exportImageChunks(4096);
      expect(() => refused.next()).toThrow(/allocation failed/);
      expect(cancellations).toBe(1);
      original.return?.();
      expect(cancellations).toBe(1);
      refuse = false;
      const retry = filesystem.exportImageChunks(4096);
      expect(retry.next().done).toBe(false);
      retry.return?.();
      expect(cancellations).toBe(2);
    });
  });

  it("gets export geometry from Rust without leaving an ownerless native plan or cancelling a live iterator", async () => {
    await temporary(async (_directory, filesystem) => {
      filesystem.writeFile("/state", new Uint8Array([17, 23]));
      const length = filesystem.exportImageLength();
      expect(filesystem.exportImage().length).toBe(length);
      const active = filesystem.exportImageChunks(4096);
      expect(active.next().done).toBe(false);
      expect(() => filesystem.exportImageLength()).toThrow(/busy/);
      expect(active.next().done).toBe(false);
      active.return?.();
      expect(filesystem.exportImageLength()).toBe(length);
    });
  });
});
