import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, truncateSync, unlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import type { OpfsImageIntegrity } from "../src/vfs/image-integrity";
import { buildKifsGuestFixture, capacityProgram, kifsGuestPath, kifsGuestSuccess } from "./fixtures/kifs-v3-guest";

import { compareSavedShell, requireSavedShellSpeedTarget, savedShellComputer, type ShellBootPhase } from "./fixtures/kifs-saved-shell-workload";
import { readSavedShellPrograms, savedLibraryKifsFormat, shellMeasurementFormat, shellWatchComparison,
  shellWorkloadCount, shellWorkloadFocus, stagePartialShell, standaloneKifsExperiment, writeCheckedPartialShell } from "./fixtures/kifs-v3-shell";
import { compareWarmSavedStat } from "./fixtures/kifs-warm-stat-workload";

it("exports a journaled KIFS snapshot that opens without the source journal", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kifs-journal-snapshot-"));
  try {
    const fixture = stagePartialShell(directory, "journaled");
    const inputs = readSavedShellPrograms(capacityProgram);
    const kernel = Uint8Array.from(inputs.kernel).buffer;
    const guest = Uint8Array.from(inputs.guest).buffer;
    const snapshot = join(directory, "snapshot.kifs");
    let snapshotIntegrity: OpfsImageIntegrity | undefined;
    const boot = async (path: string, journal?: "create" | "open", exportSnapshot = false) => {
      let output = "";
      const decoder = new TextDecoder();
      const write = (_pid: number, bytes: Uint8Array) => { output += decoder.decode(bytes); };
      const host = new NodeKernelHost({ rootfsImageFile: path, experimentalKifsV3Identity: fixture.identity,
        experimentalKifsV3Journal: journal, exchange: { activation: "off" }, onStdout: write, onStderr: write });
      try {
        await host.init(kernel);
        if (exportSnapshot) {
          snapshotIntegrity = await host.exportRootfsImageToFile(snapshot);
          expect(snapshotIntegrity.length).toBe(statSync(snapshot).size);
          expect(Buffer.from(await host.exportRootfsImage())).toEqual(readFileSync(snapshot));
        } else {
          const action = journal === "create" ? "seed-saved" : "check-saved";
          expect(await host.spawn(guest, ["kifs-capacity", action, "/home"], { uid: 0, gid: 0 }), output).toBe(0);
        }
      } finally { await host.destroy(); }
      expect(host.getPersistenceShutdownFailure()).toBeNull();
      return output.trim();
    };
    const written = await boot(fixture.path, "create");
    expect(written).toMatch(/^saved objects \d+ \d+ \d+ size 8199 mtime \d+\.\d+\ngeometry \d+ \d+$/);
    await boot(fixture.path, "open", true);
    expect(await boot(snapshot)).toBe(written);
    expect(await boot(fixture.path, "open")).toBe(written);
    console.info("KIFS journaled snapshot " + JSON.stringify({
      host: "node", seedSha256: fixture.imageSha256, snapshotIntegrity, verified: written,
    }));
  } finally { rmSync(directory, { recursive: true, force: true }); }
}, 120_000);

it("automatically rotates a standalone KIFS journal and reopens its selected generation", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kifs-automatic-handoff-"));
  try {
    const fixture = stagePartialShell(directory, "journaled");
    const inputs = readSavedShellPrograms(capacityProgram);
    const kernel = Uint8Array.from(inputs.kernel).buffer;
    const guest = Uint8Array.from(inputs.guest).buffer;
    const boot = async (mode?: "create" | "open") => {
      let output = "";
      const decoder = new TextDecoder();
      const write = (_pid: number, bytes: Uint8Array) => { output += decoder.decode(bytes); };
      const host = new NodeKernelHost({ rootfsImageFile: fixture.path, experimentalKifsV3Identity: fixture.identity,
        experimentalKifsV3Journal: mode, exchange: { activation: "off" }, onStdout: write, onStderr: write });
      try {
        await host.init(kernel);
        expect(await host.spawn(guest, ["kifs-capacity", mode === "create" ? "sustain-journal" : "verify-journal", "/home"],
          { uid: 0, gid: 0 }), output).toBe(0);
      } finally { await host.destroy(); }
      expect(host.getPersistenceShutdownFailure()).toBeNull();
      return output.trim();
    };
    const written = await boot("create");
    expect(written).toMatch(/^journal rollover inode=\d+ links=2 bytes=229376$/);
    const sidecars = `${fixture.path}.redo.d`;
    const pairs = ["g0", "g1"].map(slot => ({ slot,
      checkpoint: statSync(join(sidecars, `${slot}.checkpoint`)).size,
      journal: statSync(join(sidecars, `${slot}.log`)).size,
    }));
    expect(pairs.filter(pair => pair.checkpoint > 0 && pair.journal >= 8192)).toHaveLength(1);
    expect(pairs.filter(pair => pair.checkpoint === 0 && pair.journal === 0)).toHaveLength(1);
    expect(readFileSync(join(sidecars, "activation0"))).toEqual(readFileSync(join(sidecars, "activation1")));
    expect(statSync(`${fixture.path}.redo`).size).toBe(0);
    const refusal = /checkpoint has a redo journal. Reopen it in journal mode/;
    await expect(boot()).rejects.toThrow(refusal);
    // The generation directory alone must also block the classic path.
    unlinkSync(`${fixture.path}.redo`);
    await expect(boot()).rejects.toThrow(refusal);
    // 2026-11-30: Lose one replica to exercise authority selection on reboot.
    truncateSync(join(sidecars, "activation0"), 0);
    expect(await boot("open")).toBe(written);
    expect(await boot("open")).toBe(written);
    const selected = pairs.find(pair => pair.journal >= 8192)!;
    truncateSync(join(sidecars, `${selected.slot}.log`), 0);
    await expect(boot("open")).rejects.toThrow(/refused the KIFS v3 root volume/);
    console.info("KIFS automatic handoff " + JSON.stringify({ host: "node", pairs, verified: written, classicRefusals: 2 }));
  } finally { rmSync(directory, { recursive: true, force: true }); }
}, 180_000);

it("preserves guest file and directory identities across namespace changes and restart on a KIFS v3 Node volume", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-guest-"));
  try {
    const fixture = buildKifsGuestFixture(directory);
    const inputs = readSavedShellPrograms(capacityProgram);
    const kernel = Uint8Array.from(inputs.kernel).buffer;
    const snapshot = join(directory, "snapshot.kifs");
    const boot = async (path: string, ...args: string[]) => {
      const output: string[] = [];
      const decoder = new TextDecoder();
      const host = new NodeKernelHost({
        rootfsImageFile: path,
        rootfsLazyAssets: fixture.assets,
        experimentalKifsV3Identity: fixture.identity,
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
      const host = new NodeKernelHost({ rootfsImageFile: path, experimentalKifsV3Identity: fixture.identity,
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
  const format = measureOnly === "legacy" ? undefined : standaloneKifsExperiment();
  const library = savedLibraryKifsFormat();
  if (library && (format || measureOnly !== "v3")) throw new Error("Library timing uses one saved v3 volume");
  const focus = shellWorkloadFocus();
  const entries = shellWorkloadCount();
  if (measureOnly && (warmStat || requireSpeed || entries !== undefined)) {
    throw new Error("Single-format timing uses the ordinary saved-shell workloads");
  }
  if (format && (warmStat || process.env.KANDELO_KIFS_BURST_TRACE_DIR)) {
    throw new Error("The standalone experiment uses the saved-shell workload and its own I/O measurement");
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
    const staged = format ? stagePartialShell(directory, format) : undefined;
    const controlBase = join(controlDirectory, "base.img");
    if (warmStat) copyFileSync(checked.path, controlBase);
    const inputs = readSavedShellPrograms(capacityProgram);
    const kernel = Uint8Array.from(inputs.kernel).buffer;
    const program = Uint8Array.from(inputs.guest).buffer;
    const boot = async (phase: ShellBootPhase, write: (bytes: Uint8Array) => void) => {
      const seeding = phase === "seed" || phase === "seed-control";
      const standalone = savedShellComputer(phase) === "original" ? staged : undefined;
      const host = new NodeKernelHost({ ...(standalone ? {
        rootfsImageFile: standalone.path, experimentalKifsV3Identity: standalone.identity,
        experimentalKifsV3Journal: format === "journaled" ? (seeding ? "create" : "open") : undefined,
      } : {
        rootfsImageFile: warmStat && savedShellComputer(phase) === "control" ? controlBase : checked.path,
        rootfsPersistentImageBinding: { identitySha256: checked.identity, dataCachePages: 1, indexCachePages: 1 },
        experimentalResizablePersistencePath: join(stateDirectory(phase), "computer"),
        requireExistingRootfsPersistence: !seeding,
        kifsUpgradeProfile: phase === "upgrade" || library && seeding
          ? "development" : seeding || phase === "legacy" ? "legacy" : undefined,
        journalEnabled: library === "journaled" && seeding,
      }),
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
      let total = backing.reduce((sum, name) => sum + bytes(name), 0);
      if (library) {
        const sum = (suffix: string) => backing.filter(name => name.endsWith(suffix))
          .reduce((size, name) => size + bytes(name), 0);
        const journal = sum(".volume-redo");
        expect(journal > 0).toBe(library === "journaled");
        return { total, checkpoint: sum(".volume"), journal };
      }
      if (format !== "journaled" || dir !== directory) return total;
      const generations = "computer.g0.volume.redo.d";
      let checkpoint = bytes("computer.g0.volume");
      let journal = bytes("computer.g0.volume.redo");
      if (existsSync(join(dir, generations))) {
        let successor = 0;
        for (const file of readdirSync(join(dir, generations))) {
          const length = bytes(`${generations}/${file}`);
          total += length;
          if (file.endsWith(".checkpoint")) successor += length;
          if (file.endsWith(".log")) journal += length;
        }
        if (successor !== 0) checkpoint = successor;
      }
      return { total, checkpoint, journal };
    }, entries, process.memoryUsage.rss,
      observer,
      process.env.KANDELO_KIFS_TMPFS_CONTROL === "1", process.env.KANDELO_KIFS_PROFILE_READS === "1", reverseOrder,
      measureWatchers, profileCpu, Boolean(process.env.KANDELO_KIFS_BURST_TRACE_DIR), Boolean(staged || library), measureOnly, focus);
    console.info("KIFS saved shell IO " + JSON.stringify({ source: checked.source, ...inputs.digests,
      ...(measureOnly ? { measureOnly } : {}),
      ...(focus ? { focus } : {}),
      ...(staged ? { format, imageSha256: staged.imageSha256, imageModuleSha256: staged.imageModuleSha256 } : {}),
      ...(library ? { format: library, authority: "library" } : {}),
      peakProcessRssBytes: process.resourceUsage().maxRSS * 1024, rounds }));
    if (requireSpeed) requireSavedShellSpeedTarget(rounds, measureWatchers === "all");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, shellWorkloadCount() === undefined ? 900_000 : 3_600_000);
