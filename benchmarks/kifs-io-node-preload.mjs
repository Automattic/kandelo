// Use --import for the measured Node process and its worker_threads.
import fs from "node:fs";
import { createHash } from "node:crypto";
import { Session } from "node:inspector";
import { basename, dirname, join, resolve } from "node:path";
import { createRequire, syncBuiltinESMExports } from "node:module";
import { BroadcastChannel, isMainThread } from "node:worker_threads";
import { observeComputer } from "./kifs-io-observer.mjs";

function observeCpu(name, directory) {
  const session = new Session();
  session.connect();
  const post = (method, params = {}) => new Promise((resolve, reject) => {
    session.post(method, params, (error, result) => error ? reject(error) : resolve(result));
  });
  const channel = new BroadcastChannel("kifs-benchmark-cpu-" + name);
  channel.unref();
  // 2026-11-28: Profile only the kernel worker around each repeated-write
  // guest process. Keep seeding, verification and timing-only runs separate.
  channel.onmessage = async ({ data: { action, label } }) => {
    try {
      if (action === "start") {
        await post("Profiler.enable");
        await post("Profiler.setSamplingInterval", { interval: 100 });
        await post("Profiler.start");
      } else {
        const { profile } = await post("Profiler.stop");
        await post("Profiler.disable");
        fs.writeFileSync(join(directory, label + ".cpuprofile"), JSON.stringify(profile));
      }
      channel.postMessage({});
    } catch (error) {
      channel.postMessage({ error: String(error) });
    }
  };
}

function observeBurstTrace(name, directory, files, traces) {
  const channel = new BroadcastChannel("kifs-benchmark-trace-" + name);
  channel.unref();
  // 2026-11-28: Copy the seeded volume outside the guest interval, then
  // capture only the real backing writes and flushes for disposable replay.
  channel.onmessage = ({ data: { action, label } }) => {
    try {
      if (!/^v3-burst(?:-watched)?-\d+$/.test(label)) throw new Error("Invalid KIFS burst label");
      const stem = join(directory, label);
      if (action === "start") {
        const paths = new Set([...files.values()]
          .filter(file => file.name === name && file.kind === "volume").map(file => file.path));
        if (traces.has(name) || paths.size !== 1) throw new Error("Expected one active KIFS burst volume");
        const [path] = paths;
        if (fs.statSync(path).size > 32 * 1024 * 1024) throw new Error("Expected a disposable benchmark volume");
        fs.copyFileSync(path, stem + ".before", fs.constants.COPYFILE_EXCL);
        traces.set(name, { label, path, events: [], bytes: 0 });
      } else if (action === "stop") {
        const trace = traces.get(name);
        traces.delete(name);
        if (!trace || trace.label !== label || trace.error) {
          throw new Error(trace?.error ?? "Missing KIFS burst trace");
        }
        if (fs.statSync(trace.path).size > 32 * 1024 * 1024) throw new Error("KIFS burst exceeded volume bound");
        const final = fs.readFileSync(trace.path);
        fs.writeFileSync(stem + ".json", JSON.stringify({ label, events: trace.events,
          finalBytes: final.length, finalSha256: createHash("sha256").update(final).digest("hex") }), { flag: "wx" });
      } else {
        throw new Error("Invalid KIFS burst trace action");
      }
      channel.postMessage({});
    } catch (error) {
      channel.postMessage({ error: String(error) });
    }
  };
}

if (!isMainThread) {
  const files = new Map();
  const computers = new Map();
  const traces = new Map();
  const cpuProfileDirectory = process.env.KANDELO_KIFS_CPU_PROFILE_DIR;
  const burstTraceDirectory = process.env.KANDELO_KIFS_BURST_TRACE_DIR;
  const orderAddon = process.env.KANDELO_KIFS_DARWIN_ORDER_ADDON;
  if (burstTraceDirectory && orderAddon) throw new Error("KIFS burst traces require unmodified host flushes");
  const order = orderAddon ? createRequire(import.meta.url)(resolve(orderAddon)).order : undefined;
  const { openSync, closeSync, fstatSync, fsyncSync, ftruncateSync, readSync, writeSync } = fs;
  fs.openSync = function (path, ...args) {
    const fd = openSync(path, ...args);
    const match = typeof path === "string" && /^computer(?:\.g[01]\.(volume|volume-seal|volume-redo|volume\.redo|journal))?$/.exec(basename(path));
    // 2026-11-30: Count replacement checkpoint, log and authority writes
    // in the same computer as its immutable seed.
    const rolled = typeof path === "string" && basename(dirname(path)) === "computer.g0.volume.redo.d"
      && /^(?:g[01]\.(checkpoint|log)|activation[01])$/.exec(basename(path));
    if (match || rolled) {
      const name = basename(rolled ? dirname(dirname(path)) : dirname(path));
      if (name.startsWith("kifs-saved-shell-")) {
        if (!computers.has(name)) {
          computers.set(name, observeComputer(name));
          if (cpuProfileDirectory) observeCpu(name, cpuProfileDirectory);
          if (burstTraceDirectory) observeBurstTrace(name, burstTraceDirectory, files, traces);
        }
        const observer = computers.get(name);
        const kind = rolled ? (rolled[1] === "checkpoint" ? "volume" : "journal") : match[1];
        files.set(fd, { observer, io: kind === "volume" ? observer.volume() : observer, kind, name, path });
      }
    }
    return fd;
  };
  fs.closeSync = function (fd) {
    const file = files.get(fd);
    if (file?.kind === "volume-seal") file.observer.endPreparation();
    files.delete(fd);
    return closeSync(fd);
  };
  fs.fstatSync = function (fd, ...args) {
    const file = files.get(fd);
    return file && file.kind !== "volume-seal"
      ? file.observer.nativeStat(() => fstatSync(fd, ...args))
      : fstatSync(fd, ...args);
  };
  fs.ftruncateSync = function (fd, length) {
    ftruncateSync(fd, length);
    const file = files.get(fd);
    if (file?.kind === "volume-seal" && length === 0) file.observer.beginPreparation();
    const trace = burstTraceDirectory && file?.kind === "volume" && traces.get(file.name);
    if (trace) trace.error = "KIFS burst changed the volume length through truncate";
  };
  fs.fsyncSync = function (fd) {
    const file = files.get(fd);
    return file && file.kind !== "volume-seal" ? file.io.flush(phase => {
      // 2026-11-28: Isolate ordering cost in this disposable benchmark.
      // Keep the final full flush, and leave generation staging on libuv.
      if (order !== undefined && file.kind === "volume" && !file.observer.isPreparing()
          && (phase === "payload" || phase === "firstRoot")) return order(fd);
      const result = fsyncSync(fd);
      const trace = burstTraceDirectory && file.kind === "volume" && traces.get(file.name);
      if (trace && !trace.error) {
        if (trace.path === file.path) trace.events.push({ kind: "flush", phase });
        else trace.error = "KIFS burst flushed a different volume";
      }
      return result;
    }) : fsyncSync(fd);
  };
  fs.readSync = function (fd, ...args) {
    const file = files.get(fd);
    return file && file.kind !== "volume-seal"
      ? file.io.read(() => readSync(fd, ...args), args[3]) : readSync(fd, ...args);
  };
  fs.writeSync = function (fd, ...args) {
    const file = files.get(fd);
    if (file?.kind === "volume-seal") file.observer.endPreparation();
    if (file && file.kind !== "volume-seal") {
      const position = args[3];
      const accepted = file.io.write(() => writeSync(fd, ...args), position);
      const trace = burstTraceDirectory && file.kind === "volume" && traces.get(file.name);
      if (trace && !trace.error) {
        const [source, start, requested] = args;
        if (file.path !== trace.path || !Number.isSafeInteger(position) || accepted !== requested
          || trace.bytes + accepted > 2 * 1024 * 1024) {
          trace.error = "KIFS burst exceeded the expected positioned write shape";
        } else {
          trace.bytes += accepted;
          trace.events.push({ kind: "write", position,
            data: Buffer.from(source.subarray(start, start + accepted)).toString("base64") });
        }
      }
      return accepted;
    }
    return writeSync(fd, ...args);
  };
  syncBuiltinESMExports();
}
