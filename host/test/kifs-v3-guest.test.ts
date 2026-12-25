import { closeSync, copyFileSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, rmSync, statSync, writeSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeKernelHost } from "../src/node-kernel-host";
import { buildKifsGuestFixture, capacityProgram, kifsGuestPath, kifsGuestProgram, kifsGuestSuccess } from "./fixtures/kifs-v3-guest";

import { compareSavedShell, requireSavedShellSpeedTarget, savedShellComputer, type ShellBootPhase } from "./fixtures/kifs-saved-shell-workload";
import { readSavedShellPrograms, savedLibraryKifsFormat, shellMeasurementFormat, shellWatchComparison,
  shellWorkloadCount, shellWorkloadFocus, stagePartialShell, writeCheckedPartialShell } from "./fixtures/kifs-v3-shell";
import { compareWarmSavedStat } from "./fixtures/kifs-warm-stat-workload";

it("boots a Kandelo disk exported from a positioned KIFS v3 volume", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-portable-"));
  const fixture = buildKifsGuestFixture(directory);
  const { kernel } = readSavedShellPrograms(capacityProgram);
  const kernelBytes = Uint8Array.from(kernel).buffer;
  const path = join(directory, "snapshot.kandelo-disk");
  const source = new NodeKernelHost({
    rootfsImageFile: fixture.path, experimentalKifsV3Identity: fixture.identity, rootfsLazyAssets: fixture.assets,
  });
  const restored = new NodeKernelHost({ rootfsImageFile: path, rootfsLazyAssets: fixture.assets });
  try {
    await source.init(kernelBytes);
    await source.writeFileToVfs("/opt/captured", new Uint8Array([7]));
    const exported = await source.exportBootableImage(path);
    expect(exported.length).toBe(statSync(path).size);
    await source.writeFileToVfs("/opt/captured", new Uint8Array([8]));
    await restored.init(kernelBytes);
    await expect(restored.readFileFromVfs("/opt/captured")).resolves.toEqual(new Uint8Array([7]));
    const member = await restored.readFileFromVfs("/opt/deferred/member");
    expect(new TextDecoder().decode(member ?? undefined)).toBe("deferred KIFS guest file\n");
    expect(await restored.statVfsPath("/opt/kifs-guest/link")).not.toBeNull();
  } finally {
    await Promise.all([source.destroy(), restored.destroy()]);
    rmSync(directory, { recursive: true, force: true });
  }
});

it("preserves guest file and directory identities across namespace changes and restart on a KIFS v3 Node volume", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-guest-"));
  try {
    const fixture = buildKifsGuestFixture(directory);
    const inputs = readSavedShellPrograms(capacityProgram);
    const kernel = Uint8Array.from(inputs.kernel).buffer;
    const snapshot = join(directory, "snapshot.kifs");
    // The computer's disk has an identity. What it exports is an image, which
    // another computer starts from.
    const boot = async (path: string, ...args: string[]) => {
      const output: string[] = [];
      const decoder = new TextDecoder();
      const host = new NodeKernelHost({
        rootfsImageFile: path,
        rootfsLazyAssets: fixture.assets,
        ...(path === snapshot
          ? { experimentalResizablePersistencePath: join(directory, "copy") }
          : { experimentalKifsV3Identity: fixture.identity }),
        exchange: { activation: "off" },
        onStdout: (_pid, bytes) => output.push(decoder.decode(bytes)),
        onStderr: (_pid, bytes) => output.push(decoder.decode(bytes)),
      });
      try {
        await host.init(kernel);
        if (args[0] === "snapshot") {
          const exported = await host.exportRootfsImageToFile(snapshot);
          expect(exported.length).toBe(statSync(snapshot).size);
          expect(exported.length).toBeLessThan(statSync(path).size);
          expect(Buffer.from(await host.exportRootfsImage())).toEqual(readFileSync(snapshot));
        } else if (args[0] === "fill") {
          const code = await host.spawn(Uint8Array.from(inputs.guest).buffer,
            ["kifs-capacity", "fill", "/opt"], { uid: 0, gid: 0 });
          expect(code, output.join("")).toBe(0);
        } else {
          const { exit } = await host.spawnFromVfs(kifsGuestPath, [kifsGuestPath, ...args], { uid: 0, gid: 0 });
          const status = await exit;
          expect(status, output.join("")).toBe(0);
        }
      } finally {
        await host.destroy();
      }
      expect(host.getPersistenceShutdownFailure()).toBeNull();
      return output.join("").trim();
    };
    expect(await boot(fixture.path, "fill")).toContain("capacity exhaustion passed");
    const created = await boot(fixture.path, "create");
    expect(created).toContain(kifsGuestSuccess);
    expect(created).toContain("KIFS v3 guest directory descriptors passed");
    const inode = created.match(/^KIFS v3 guest persisted inode ([0-9]+)$/m)?.[1];
    if (inode === undefined) {
      throw new Error(`Missing guest inode from create run: ${created}`);
    }
    await boot(fixture.path, "snapshot");
    for (const path of [snapshot, fixture.path]) {
      expect(await boot(path, "verify", inode)).toBe(`KIFS v3 guest verified attributes of linked inode ${inode}`);
    }
    console.info("KIFS v3 Node guest", { imageSha256: fixture.sha256, imageBytes: fixture.image.length, inode });
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, 120_000);

it("reports the native allocation of a far-offset write on a Node directory mount", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-host-blocks-"));
  try {
    const { kernel } = readSavedShellPrograms(capacityProgram);
    const nativePath = join(directory, "sparse");
    const fd = openSync(nativePath, "wx");
    try {
      writeSync(fd, new Uint8Array([9]), 0, 1, 1024 * 1024);
    } finally {
      closeSync(fd);
    }
    const native = statSync(nativePath, { bigint: true });
    const image = KandeloImageFs.create();
    let rootfsImage: Uint8Array;
    try {
      image.ensureDirRecursive(kifsGuestPath);
      image.writeFile(kifsGuestPath, readFileSync(kifsGuestProgram), 0o755);
      rootfsImage = await image.saveImage();
    } finally {
      image.reset();
    }
    const host = new NodeKernelHost({
      rootfsImage,
      extraMounts: [{ mountPoint: "/foreign", hostPath: directory }],
    });
    try {
      await host.init(Uint8Array.from(kernel).buffer);
      const { exit } = await host.spawnFromVfs(kifsGuestPath, [
        kifsGuestPath, "native-blocks", "/foreign/sparse",
        String(native.blksize), String(native.blocks),
      ], { uid: 0, gid: 0 });
      expect(await exit).toBe(0);
    } finally {
      await host.destroy();
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, 30_000);

const count = shellWorkloadCount();
it.skipIf(count === undefined)("creates small files on a 1 GiB staged package shell and reopens it", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-shell-"));
  try {
    const fixture = stagePartialShell(directory);
    const initialBytes = statSync(fixture.path).size;
    const inputs = readSavedShellPrograms(capacityProgram);
    const kernel = Uint8Array.from(inputs.kernel).buffer;
    const program = Uint8Array.from(inputs.guest).buffer;
    const snapshot = join(directory, "snapshot.kifs");
    for (const round of ["create", "restart", "snapshot"]) {
      const initial = round === "create";
      const path = round === "snapshot" ? snapshot : fixture.path;
      const decoder = new TextDecoder();
      let output = "";
      const write = (_pid: number, bytes: Uint8Array) => { output += decoder.decode(bytes); };
      const host = new NodeKernelHost({ rootfsImageFile: path,
        experimentalKifsV3Identity: round === "snapshot" ? undefined : fixture.identity,
        exchange: { activation: "off" }, onStdout: write, onStderr: write });
      try {
        const start = performance.now();
        await host.init(kernel);
        const bootMs = performance.now() - start;
        const bootPages = await host.getKernelMemoryPages();
        if (round === "restart") {
          const started = performance.now();
          const result = await host.exportRootfsImageToFile(snapshot);
          console.info("KIFS shell snapshot", { bytes: result.length, imageSha256: result.imageSha256,
            compactMs: performance.now() - started, pages: await host.getKernelMemoryPages() });
        }
        const running = performance.now();
        const last = `/home/capacity-test/entry-${String(count! - 1).padStart(8, "0")}`;
        const status = initial
          ? await host.spawn(program, ["kifs-capacity", "entries", "/home", String(count)], { uid: 0, gid: 0 })
          : await (await host.spawnFromVfs("/bin/bash", ["bash", "--noprofile", "--norc", "-c",
            'test -s "$1" && test -s /home/capacity-test/entry-00000000 && echo restart-passed', "bash", last])).exit;
        expect(status, output).toBe(0);
        expect(output).toContain(initial ? `capacity entries=${count} ` : "restart-passed");
        console.info("KIFS shell capacity", { round, source: fixture.identity, initialBytes, output: output.trim(),
          bootMs, bootPages, workloadMs: performance.now() - running, finalPages: await host.getKernelMemoryPages(),
          transportMemory: await host.getStorageMetadataMemoryUsage(), fileBytes: statSync(path).size });
      } finally {
        await host.destroy();
      }
      expect(host.getPersistenceShutdownFailure()).toBeNull();
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, 40 * 60_000);

it.skipIf(process.env.KANDELO_KIFS_COMPARE !== "1")("compares a saved package shell before and after shared KIFS upgrade", async () => {
  const reverseOrder = process.env.KANDELO_KIFS_V3_FIRST === "1";
  const warmStat = process.env.KANDELO_KIFS_WARM_STAT === "1";
  const requireSpeed = process.env.KANDELO_KIFS_REQUIRE_SPEED_TARGET === "1";
  const profileCpu = Boolean(process.env.KANDELO_KIFS_CPU_PROFILE_DIR);
  const measureWatchers = shellWatchComparison();
  const measureOnly = shellMeasurementFormat();
  const library = savedLibraryKifsFormat();
  if (library && measureOnly !== "v3") throw new Error("Library timing uses one saved v3 volume");
  const focus = shellWorkloadFocus();
  const entries = shellWorkloadCount();
  if (measureOnly && (warmStat || requireSpeed || entries !== undefined)) {
    throw new Error("Single-format timing uses the ordinary saved-shell workloads");
  }
  if (warmStat && requireSpeed) throw new Error("Warm stat diagnostic cannot qualify the saved-shell speed target");
  if (profileCpu && (warmStat || requireSpeed || !measureWatchers || process.env.KANDELO_KIFS_IO_PROFILE !== "1")) {
    throw new Error("Node CPU profiling requires the repeated-write and positioned I/O observers");
  }
  const directory = mkdtempSync(join(tmpdir(), "kifs-saved-shell-"));
  const controlDirectory = join(directory, basename(directory) + "-control");
  const stateDirectory = (phase: ShellBootPhase) =>
    savedShellComputer(phase) === "control" ? controlDirectory : directory;
  try {
    mkdirSync(controlDirectory);
    const checked = await writeCheckedPartialShell(directory);
    const controlBase = join(controlDirectory, "base.img");
    if (warmStat) copyFileSync(checked.path, controlBase);
    const inputs = readSavedShellPrograms(capacityProgram);
    const kernel = Uint8Array.from(inputs.kernel).buffer;
    const program = Uint8Array.from(inputs.guest).buffer;
    const boot = async (phase: ShellBootPhase, write: (bytes: Uint8Array) => void) => {
      const seeding = phase === "seed" || phase === "seed-control";
      const host = new NodeKernelHost({
        rootfsImageFile: warmStat && savedShellComputer(phase) === "control" ? controlBase : checked.path,
        rootfsPersistentImageBinding: { identitySha256: checked.identity, dataCachePages: 1, indexCachePages: 1 },
        experimentalResizablePersistencePath: join(stateDirectory(phase), "computer"),
        requireExistingRootfsPersistence: !seeding,
        kifsUpgradeProfile: phase === "upgrade" || library && seeding
          ? "development" : seeding || phase === "legacy" ? "legacy" : undefined,
        journalEnabled: library === "journaled" && seeding,
        exchange: { activation: "off" }, onStdout: (_pid, bytes) => write(bytes), onStderr: (_pid, bytes) => write(bytes),
        onHostDiagnostic(diagnostic) {
          if (diagnostic.source === "Persistent rootfs") console.info(`KIFS host diagnostic: ${diagnostic.message}`);
        } });
      try { await host.init(kernel); return host; }
      catch (error) { await host.destroy(); throw error; }
    };
    const observer = process.env.KANDELO_KIFS_IO_PROFILE === "1" ? (phase: ShellBootPhase) => basename(stateDirectory(phase)) : undefined;
    if (warmStat) {
      const result = await compareWarmSavedStat(program, boot, reverseOrder, observer);
      console.info("KIFS warm saved stat " + JSON.stringify({ source: checked.source, ...inputs.digests, ...result }));
      return;
    }
    const rounds = await compareSavedShell(program, boot, async phase => {
      const dir = stateDirectory(phase);
      const bytes = (name: string) => statSync(join(dir, name)).size;
      const backing = readdirSync(dir)
        .filter(name => name === "computer" || name.startsWith("computer.") && !name.endsWith(".lock"))
        .filter(name => statSync(join(dir, name)).isFile());
      const total = backing.reduce((sum, name) => sum + bytes(name), 0);
      if (library) {
        const sum = (suffix: string) => backing.filter(name => name.endsWith(suffix))
          .reduce((size, name) => size + bytes(name), 0);
        const journal = sum(".volume-redo");
        expect(journal > 0).toBe(library === "journaled");
        return { total, checkpoint: sum(".volume"), journal };
      }
      return total;
    }, entries, process.memoryUsage.rss,
      observer,
      process.env.KANDELO_KIFS_TMPFS_CONTROL === "1", process.env.KANDELO_KIFS_PROFILE_READS === "1", reverseOrder,
      measureWatchers, profileCpu, Boolean(process.env.KANDELO_KIFS_BURST_TRACE_DIR), Boolean(library), measureOnly, focus);
    console.info("KIFS saved shell IO " + JSON.stringify({ source: checked.source, ...inputs.digests,
      ...(measureOnly ? { measureOnly } : {}),
      ...(focus ? { focus } : {}),
      ...(library ? { format: library, authority: "library" } : {}),
      peakProcessRssBytes: process.resourceUsage().maxRSS * 1024, rounds }));
    if (requireSpeed) requireSavedShellSpeedTarget(rounds, measureWatchers === "all");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, shellWorkloadCount() === undefined ? 900_000 : 3_600_000);
