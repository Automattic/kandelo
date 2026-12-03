export type ShellBootPhase = "seed" | "seed-control" | "legacy" | "upgrade" | "v3" | "verify-entries";

export function savedShellComputer(phase: ShellBootPhase): "original" | "control" {
  return phase === "seed-control" || phase === "legacy" ? "control" : "original";
}

export interface ShellHost {
  getKernelMemoryPages(): Promise<number>;
  getStorageMetadataMemoryUsage(): Promise<unknown>;
  getPersistenceShutdownFailure(): string | null;
  spawn(program: ArrayBuffer, args: string[], options: { uid: number; gid: number }): Promise<number>;
  spawnFromVfs(path: string, args: string[], options: { uid: number; gid: number }): Promise<{ exit: Promise<number> }>;
  destroy(): Promise<void>;
}

interface IoTotals { rootWrites: number; flushes: number; flushMs: number; readCalls: number; readMs: number;
  bytesRead: number; writeCalls: number; writeMs: number; bytesWritten: number;
  nativeStatCalls: number; nativeStatMs: number }

const kifsFlushPhases = ["payload", "firstRoot", "secondRoot", "combined"] as const;
type KifsFlushPhases = Record<typeof kifsFlushPhases[number], { calls: number; ms: number }>;
type PostPayloadReads = { windows: number; calls: number; bytes: number; hostMs: number; ms: number };
interface IoCounts extends IoTotals {
  preparation: IoTotals & { calls: number; ms: number };
  flushPhases: KifsFlushPhases;
  postPayloadReads: PostPayloadReads;
  recentPostPayloadReads: (Omit<PostPayloadReads, "windows"> & { sequence: number; offset: number })[];
}

function postPayloadReadDelta(
  {postPayloadReads: before}: IoCounts,
  {postPayloadReads: after, recentPostPayloadReads}: IoCounts,
) {
  return {
    windows: after.windows - before.windows, calls: after.calls - before.calls,
    bytes: after.bytes - before.bytes, hostMs: after.hostMs - before.hostMs, ms: after.ms - before.ms,
    samples: recentPostPayloadReads.filter(sample => sample.sequence > before.windows),
  };
}

export async function readIo(name: string): Promise<IoCounts> {
  const channel = new BroadcastChannel("kifs-benchmark-" + name);
  try {
    return await new Promise<IoCounts>((resolve, reject) => {
      const timeout = setTimeout(() => reject(new Error("No positioned I/O observer for " + name)), 5000);
      channel.onmessage = ({ data }) => { clearTimeout(timeout); resolve(data); };
      channel.postMessage("read");
    });
  } finally { channel.close(); }
}

async function setNodeMeasurement(
  type: "cpu" | "trace", name: string, action: "start" | "stop", label: string,
): Promise<void> {
  const channel = new BroadcastChannel(`kifs-benchmark-${type}-${name}`);
  try {
    await new Promise<void>((resolve, reject) => {
      const timeout = setTimeout(() => reject(new Error(`No Node ${type} measurement for ${name}`)), 5000);
      channel.onmessage = ({ data }) => {
        clearTimeout(timeout);
        if (data.error) reject(new Error(data.error));
        else resolve();
      };
      channel.postMessage({ action, label });
    });
  } finally { channel.close(); }
}

async function verifyPermissions(
  host: ShellHost,
  diagnostics: { clear: () => void; read: () => string },
) {
  const checks = [
    { uid: 0, script: String.raw`
      mkdir -m 0755 "$1" "$1/guarded"
      printf original > "$1/guarded/file"
      chmod 0600 "$1/guarded/file"
      ln -s guarded "$1/alias"
      mkdir -m 0777 "$1/writable"
    ` },
    { uid: 1142, script: String.raw`
      if : < "$1/guarded/file"; then exit 1; fi
      if printf bad > "$1/guarded/new"; then exit 2; fi
      if printf bad > "$1/alias/new"; then exit 3; fi
      if rm "$1/guarded/file"; then exit 4; fi
      printf allowed > "$1/writable/file"
      rm "$1/writable/file"
    ` },
    { uid: 0, script: String.raw`
      test "$(cat "$1/guarded/file")" = original
      test ! -e "$1/guarded/new"
      test ! -e "$1/writable/file"
      rm -r "$1"
    ` },
  ];
  for (const { uid, script } of checks) {
    diagnostics.clear();
    const process = await host.spawnFromVfs("/bin/bash", [
      "bash", "--noprofile", "--norc", "-ec", script, "permissions", "/home/kifs-permissions",
    ], { uid, gid: uid });
    const status = await process.exit;
    if (status !== 0) throw new Error(`guest permissions check failed for uid ${uid} (${status}): ${diagnostics.read()}`);
  }
}

export async function compareSavedShell(
  program: ArrayBuffer,
  boot: (phase: ShellBootPhase, write: (bytes: Uint8Array) => void) => Promise<ShellHost>,
  diskBytes: (phase: ShellBootPhase) => Promise<number | { total: number; checkpoint: number; journal: number }>,
  entries?: number,
  processResidentBytes?: () => number,
  getProfileName?: (phase: ShellBootPhase) => string,
  measureTmpfs = false,
  profileReads = false,
  reverseOrder = false,
  measureWatchers: boolean | "all" = false,
  profileCpu = false,
  traceBursts = false,
  standalone = false,
  measureOnly?: "legacy" | "v3",
  focus?: string,
) {
  const saved = new Map<"original" | "control", string>();
  let matchingObjects: string | undefined;
  const rounds = [];
  // Seed both computers before timing. The legacy workload mutates its
  // allocation history even though it removes the names it creates.
  // 2026-11-28: The disposable format starts as a separate package image.
  // Seed it independently without sending it through saved-volume upgrade.
  const upgrade: ShellBootPhase[] = standalone ? [] : ["upgrade"];
  // 2026-11-29: A single-format launch seeds only its selected filesystem
  // so the other format never warms this runner or initializes its storage.
  if (measureOnly === "v3" && !standalone) {
    throw new Error("A v3-only launch requires a separately staged image");
  }
  const phases: ShellBootPhase[] = measureOnly === "legacy"
    ? ["seed-control", "legacy"]
    : measureOnly === "v3"
      ? ["seed", "v3"]
      : reverseOrder
        ? ["seed", "seed-control", ...upgrade, "v3", "legacy"]
        : ["seed", "seed-control", "legacy", ...upgrade, "v3"];
  if (entries !== undefined) phases.push("verify-entries");
  const streamProfile = focus === "stream-profile" || focus === "stream-single-profile";
  for (const phase of phases) {
    const seeding = phase === "seed" || phase === "seed-control";
    const profileName = getProfileName?.(phase);
    if (streamProfile && !profileName) throw new Error("Stream profile requires the positioned I/O observer");
    let output = "";
    const decoder = new TextDecoder();
    const start = performance.now();
    const host = await boot(phase, bytes => { output += decoder.decode(bytes); });
    const bootMs = performance.now() - start;
    const bootPages = await host.getKernelMemoryPages();
    const bootRss = processResidentBytes?.();
    const root = { uid: 0, gid: 0 };
    const runOn = async (directory: string, mode: string, ...args: string[]) => {
      output = "";
      const code = await host.spawn(program, ["kifs-capacity", mode, directory, ...args], root);
      if (code !== 0) throw new Error(`guest ${mode} failed (${code}): ${output}`);
      return output;
    };
    const run = (mode: string, ...args: string[]) => runOn("/home", mode, ...args);
    let round;
    try {
      await run(seeding ? "seed-saved" : "check-saved");
      const identity = output.match(/^(saved objects .+?) mtime [0-9.]+$/m);
      const geometry = output.match(/^geometry (\d+) (\d+)$/m);
      const store = savedShellComputer(phase);
      const previous = saved.get(store);
      // 2026-11-28: A standalone image is seeded after import and has its
      // own inode allocator. Compare its exact identity across its own boots.
      if (!identity || !geometry || (!standalone && matchingObjects !== undefined && identity[1] !== matchingObjects)
          || (!seeding && identity[0] !== previous)) throw new Error("saved shell identities: " + output);
      matchingObjects = identity[1];
      saved.set(store, identity[0]);
      const positioned = phase === "v3" || phase === "upgrade" || (standalone && phase === "seed");
      if (!positioned && phase !== "verify-entries" && BigInt(geometry[2]!) === 0n) {
        throw new Error("Expected a fixed inode table in the legacy control: " + output);
      }
      if (positioned && (geometry[1] !== "262144" || geometry[2] !== "0")) {
        throw new Error("unexpected migrated shell geometry: " + output);
      }
      const bash = await host.spawnFromVfs("/bin/bash", ["bash", "--noprofile", "--norc", "-c",
        "test -d /home && test -f /etc/passwd && printf shell-ready"], root);
      if (await bash.exit !== 0 || !output.endsWith("shell-ready")) throw new Error("packaged Bash failed: " + output);
      const samples = [];
      const operationDetails = [];
      const kernelStatNs = [];
      const kernelStatComponents = [];
      const watchSamples: Record<"watched" | "unwatched", number[][]> = { watched: [], unwatched: [] };
      const repeatedWrites = [];
      if (phase === "legacy" || phase === "v3") {
        if (measureWatchers) {
          // 2026-11-28: Measure each syscall pattern with a watch when
          // qualifying the full target. Keep old artifact replays available.
          const modes = measureWatchers === "all" ? fullWriteModes : legacyWriteModes;
          const operations = modes.filter(mode => focus === undefined || focus === mode);
          for (const op of operations) {
            for (let i = 0; i < (focus !== undefined || (profileName && !profileCpu) ? 1 : 3); i++) {
              await run("repeat-seed", op);
              const startPages = await host.getKernelMemoryPages();
              const before = profileName ? await readIo(profileName) : undefined;
              const label = `${phase}-${op}-${i}`;
              const measurement = traceBursts && phase === "v3" && (op === "burst" || op === "burst-watched")
                ? "trace" : profileCpu ? "cpu" : undefined;
              if (measurement && profileName) await setNodeMeasurement(measurement, profileName, "start", label);
              let result: string;
              try { result = await run("repeat-io", op); }
              catch (error) { throw new Error(`${label}: ${String(error)}`, { cause: error }); }
              finally {
                if (measurement && profileName) await setNodeMeasurement(measurement, profileName, "stop", label);
              }
              const match = result.match(/^repeated-write-ns (\d+) (\d+)$/m);
              const after = profileName ? await readIo(profileName) : undefined;
              if (!match) throw new Error("missing repeated-write timing for " + op);
              // Linear memory cannot shrink while this kernel owns the volume.
              const peakPages = await host.getKernelMemoryPages();
              const io = before && after ? {
                writeCalls: after.writeCalls - before.writeCalls,
                writeMs: after.writeMs - before.writeMs,
                bytesWritten: after.bytesWritten - before.bytesWritten,
                readCalls: after.readCalls - before.readCalls,
                readMs: after.readMs - before.readMs,
                bytesRead: after.bytesRead - before.bytesRead,
                nativeStatCalls: after.nativeStatCalls - before.nativeStatCalls,
                nativeStatMs: after.nativeStatMs - before.nativeStatMs,
                flushes: after.flushes - before.flushes,
                flushMs: after.flushMs - before.flushMs,
                rootWrites: after.rootWrites - before.rootWrites,
                postPayloadReads: postPayloadReadDelta(before, after),
                flushPhases: Object.fromEntries(kifsFlushPhases.map(phase => [phase, {
                  calls: after.flushPhases[phase].calls - before.flushPhases[phase].calls,
                  ms: after.flushPhases[phase].ms - before.flushPhases[phase].ms,
                }])),
              } : undefined;
              repeatedWrites.push({ op, guestNs: Number(match[1]), guestSyncNs: Number(match[2]), startPages, peakPages, io });
              await run("repeat-verify", op);
            }
          }
        }
        // Instrumented runs diagnose I/O. Keep the three timing samples in
        // the uninstrumented comparison independent of the observer cost.
        for (let i = 0; (focus === undefined || focus === "companion")
                        && i < (profileName || focus !== undefined ? 1 : 3); i++) {
          const result = await run("compare");
          const components = result.match(/^kernel-component-ns (\d+) (\d+) (\d+) (\d+)$/m);
          if (components) kernelStatComponents.push(components.slice(1).map(Number));
          const measured = result.match(/^kernel-stat-ns (\d+)$/m);
          if (measured) kernelStatNs.push(Number(measured[1]));
          const details = result.match(/^guest-detail-ns (\d+) (\d+) (\d+) (\d+)$/m);
          if (details) operationDetails.push(details.slice(1).map(Number));
          const match = result.match(/^guest-io-ns (\d+) (\d+) (\d+) (\d+) (\d+)$/m);
          if (!match) throw new Error("missing guest timings: " + output);
          samples.push(match.slice(1).map(Number));
        }
        if (measureWatchers && (focus === undefined || focus === "directory-watch")) {
          for (let i = 0; i < (focus === undefined ? 3 : 1); i++) {
            const modes = (i % 2 === 0) !== reverseOrder
              ? ["unwatched", "watched"] as const : ["watched", "unwatched"] as const;
            for (const mode of modes) {
              const result = await run(`compare-${mode}`);
              const match = result.match(/^guest-watch-ns (\d+) (\d+) (\d+)$/m);
              if (!match) throw new Error("missing watcher timings: " + result);
              watchSamples[mode].push(match.slice(1).map(Number));
            }
          }
        }
      }
      const tmpfsSamples = [];
      const tmpfsRepeatedWrites = [];
      const pathControl = [];
      if (measureTmpfs && (phase === "legacy" || phase === "v3")) {
        for (let i = 0; i < 3; i++) {
          output = "";
          const code = await host.spawn(program, ["kifs-capacity", "compare-tmpfs", "/tmp"], root);
          const match = output.match(/^guest-io-ns (\d+) (\d+) (\d+) (\d+) (\d+)$/m);
          if (code !== 0 || !match) throw new Error("tmpfs comparison failed: " + output);
          tmpfsSamples.push(match.slice(1).map(Number));
          const timing = (await run("profile-path")).match(/^path-control-ns (\d+) (\d+) (\d+)$/m);
          if (!timing) throw new Error("missing syscall control timings: " + output);
          pathControl.push(timing.slice(1).map(Number));
        }
        if (measureWatchers) {
          // 2026-12-02: Match the full write workload on tmpfs so watched
          // and spread calls can be compared without positioned storage.
          const operations = measureWatchers === "all" ? fullWriteModes : ["overwrite", "append"];
          for (const op of operations) {
            for (let i = 0; i < 3; i++) {
              await runOn("/tmp", "repeat-seed", op);
              const match = (await runOn("/tmp", "repeat-io", op)).match(/^repeated-write-ns (\d+) (\d+)$/m);
              if (!match) throw new Error("missing tmpfs repeated-write timing for " + op);
              await runOn("/tmp", "repeat-verify", op);
              tmpfsRepeatedWrites.push({ op, guestNs: Number(match[1]), guestSyncNs: Number(match[2]) });
            }
          }
        }
      }
      const profile = [];
      if ((focus === undefined || streamProfile) && profileName && (phase === "legacy" || phase === "v3")) {
        const streamOp = focus === "stream-single-profile" ? "stream-single" : "stream";
        const operations = profileReads || streamProfile
          ? ["empty", "write", "stat", streamOp, "sync", "read", "unlink"]
          : ["empty", "write", "stream", "sync", "unlink"];
        for (const op of operations) {
          const before = await readIo(profileName);
          const match = (await run("profile-" + op)).match(/^profile-ns (\d+)$/m);
          if (!match) throw new Error("missing profile timing for " + op);
          const after = await readIo(profileName);
          profile.push({ op, guestMs: Number(match[1]) / 1e6, flushes: after.flushes - before.flushes,
            flushMs: after.flushMs - before.flushMs, writeCalls: after.writeCalls - before.writeCalls,
            writeMs: after.writeMs - before.writeMs, readMs: after.readMs - before.readMs,
            readCalls: after.readCalls - before.readCalls, bytesRead: after.bytesRead - before.bytesRead,
            bytesWritten: after.bytesWritten - before.bytesWritten,
            rootWrites: after.rootWrites - before.rootWrites,
            postPayloadReads: postPayloadReadDelta(before, after),
            ...(after.preparation.calls !== before.preparation.calls ? { preparation: {
              rootWrites: after.preparation.rootWrites - before.preparation.rootWrites,
              calls: after.preparation.calls - before.preparation.calls,
              ms: after.preparation.ms - before.preparation.ms,
              bytesRead: after.preparation.bytesRead - before.preparation.bytesRead,
              bytesWritten: after.preparation.bytesWritten - before.preparation.bytesWritten,
              readMs: after.preparation.readMs - before.preparation.readMs,
              writeMs: after.preparation.writeMs - before.preparation.writeMs,
              flushes: after.preparation.flushes - before.preparation.flushes,
              flushMs: after.preparation.flushMs - before.preparation.flushMs,
            } } : {}) });
        }
      }
      let entryWorkload;
      if (phase === "v3" && entries !== undefined) {
        const started = performance.now();
        const result = await run("entries", String(entries));
        entryWorkload = { elapsedMs: performance.now() - started, result };
      }
      if (phase === "verify-entries") {
        const count = entries!;
        const indexes = new Set([0, Math.min(1, count - 1), Math.floor(count / 2), Math.max(0, count - 2), count - 1]);
        for (const index of indexes) {
          const path = "/home/capacity-test/entry-" + String(index).padStart(8, "0");
          output = "";
          const check = await host.spawnFromVfs("/usr/bin/od", ["od", "-An", "-v", "-tu1", "--", path], root);
          const status = await check.exit;
          if (status !== 0 || output.trim() !== String(index % 256)) {
            throw new Error(`fresh boot could not verify byte ${index % 256} in ${path} (${status}): ${output}`);
          }
        }
      }
      const checkPermissions = phase === "legacy" || phase === "v3";
      if (checkPermissions) await verifyPermissions(host, { clear: () => { output = ""; }, read: () => output });
      round = { phase, bootMs, bootPages, finalPages: await host.getKernelMemoryPages(),
        ...(bootRss === undefined ? {} : { bootRss, finalRss: processResidentBytes!() }),
        ...(standalone ? { savedObjects: identity[0] } : {}),
        transport: await host.getStorageMetadataMemoryUsage(), geometry: geometry.slice(1),
        samples, operationDetails, ...(kernelStatNs.length ? { kernelStatNs } : {}), ...(kernelStatComponents.length ? { kernelStatComponents } : {}), ...(measureTmpfs ? { tmpfsSamples, tmpfsRepeatedWrites, pathControl } : {}), ...(checkPermissions ? { permissionsVerified: true } : {}),
        ...(measureWatchers ? { watchSamples, repeatedWrites } : {}), profile, entryWorkload };
    } finally { await host.destroy(); }
    const failure = host.getPersistenceShutdownFailure();
    if (failure !== null) throw new Error(String(failure));
    // Shutdown waits for generation retirement. A live listing can lose a
    // file between reading its directory entry and measuring its size.
    const disk = await diskBytes(phase);
    rounds.push({ ...round, physicalBytes: typeof disk === "number" ? disk : disk.total,
      ...(typeof disk === "number" ? {} : { checkpointBytes: disk.checkpoint, journalBytes: disk.journal }),
      diskSample: "after-shutdown" });
  }
  return rounds;
}

const legacyWriteModes = ["overwrite", "append", "burst", "spread", "spread-watched"] as const;
const fullWriteModes = [...legacyWriteModes, "overwrite-watched", "append-watched", "burst-watched"] as const;

/** Check one independent, uninstrumented saved computer on its own host. */
export function requireSavedShellSpeedTarget(
  rounds: Awaited<ReturnType<typeof compareSavedShell>>, requireRepeatedWrites = false,
) {
  const operations = ["create", "random stat", "write and sync", "verified read", "delete"];
  function medians(phase: ShellBootPhase) {
    const round = rounds.find(entry => entry.phase === phase);
    if (!round || round.samples.length !== 3 || round.profile.length || round.tmpfsSamples || round.kernelStatNs || round.kernelStatComponents) {
      throw new Error("Qualification requires three uninstrumented samples per mount");
    }
    return operations.map((_, i) => {
      const values = round.samples.map(sample => sample[i]!);
      if (values.some(ns => !Number.isSafeInteger(ns) || ns <= 0)) throw new Error("Missing guest elapsed time");
      return values.sort((a, b) => a - b)[1]!;
    });
  }
  const legacy = medians("legacy");
  const v3 = medians("v3");
  const failures = operations.flatMap((name, i) => {
    const ratio = v3[i]! / legacy[i]!;
    return ratio <= 0.75 ? [] : [`${name} ${(v3[i]! / 1e6).toFixed(2)} ms / ${(legacy[i]! / 1e6).toFixed(2)} ms = ${ratio.toFixed(3)}×`];
  });
  if (requireRepeatedWrites) {
    const median = (phase: ShellBootPhase, op: typeof fullWriteModes[number]) => {
      const samples = rounds.find(round => round.phase === phase)?.repeatedWrites?.filter(sample => sample.op === op);
      if (samples?.length !== 3 || samples.some(sample => sample.io !== undefined
          || !Number.isSafeInteger(sample.guestNs) || sample.guestNs <= 0)) {
        throw new Error(`Repeated-write qualification requires three uninstrumented samples for ${phase} ${op}`);
      }
      return samples.map(sample => sample.guestNs).sort((a, b) => a - b)[1]!;
    };
    for (const name of fullWriteModes) {
      const prior = median("legacy", name);
      const current = median("v3", name);
      if (current / prior > 0.75) {
        failures.push(`${name} ${(current / 1e6).toFixed(2)} ms / ${(prior / 1e6).toFixed(2)} ms = ${(current / prior).toFixed(3)}×`);
      }
    }
  }
  if (failures.length) throw new Error("KIFS v3 exceeded 75% of v2 elapsed time\n" + failures.join("\n"));
}
