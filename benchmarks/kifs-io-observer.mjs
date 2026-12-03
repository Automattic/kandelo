// Test workers expose cumulative positioned I/O counts for one disposable computer.
export function observeComputer(name) {
  const counts = { flushes: 0, flushMs: 0, readCalls: 0, readMs: 0, bytesRead: 0,
    writeCalls: 0, writeMs: 0, bytesWritten: 0, rootWrites: 0, nativeStatCalls: 0, nativeStatMs: 0 };
  const flushPhases = { payload: { calls: 0, ms: 0 }, firstRoot: { calls: 0, ms: 0 },
    secondRoot: { calls: 0, ms: 0 }, combined: { calls: 0, ms: 0 } };
  const postPayloadReads = { windows: 0, calls: 0, bytes: 0, hostMs: 0, ms: 0 };
  const recentPostPayloadReads = [];
  const preparation = { ...counts, calls: 0, ms: 0 };
  let staging;
  const channel = new BroadcastChannel("kifs-benchmark-" + name);
  channel.onmessage = ({ data }) => {
    if (data === "read") channel.postMessage({ ...counts, preparation, flushPhases, postPayloadReads, recentPostPayloadReads });
  };
  channel.unref?.();
  const observer = {
    beginPreparation() {
      if (staging) throw new Error("Overlapping KIFS staging intervals");
      staging = { before: { ...counts }, start: performance.now() };
    },
    endPreparation() {
      if (!staging) return;
      preparation.calls++;
      preparation.ms += performance.now() - staging.start;
      for (const key of Object.keys(counts)) preparation[key] += counts[key] - staging.before[key];
      staging = undefined;
    },
    isPreparing() {
      return staging !== undefined;
    },
    flush(operation, phase) {
      const start = performance.now();
      try { return operation(); }
      finally {
        const elapsed = performance.now() - start;
        counts.flushMs += elapsed;
        counts.flushes++;
        if (phase !== undefined) {
          flushPhases[phase].calls++;
          flushPhases[phase].ms += elapsed;
        }
      }
    },
    // 2026-11-27: Separate host call time from guest latency when deciding
    // whether to reduce positioned I/O or optimize the filesystem's CPU work.
    read(operation) {
      const start = performance.now();
      const bytes = operation();
      counts.readMs += performance.now() - start;
      counts.readCalls++;
      counts.bytesRead += bytes;
      return bytes;
    },
    write(operation) {
      const start = performance.now();
      const bytes = operation();
      counts.writeMs += performance.now() - start;
      counts.writeCalls++;
      counts.bytesWritten += bytes;
      return bytes;
    },
    // 2026-11-28: Record Node backing-file metadata calls independently of
    // positioned I/O. They are outside the observer's read and write timers.
    nativeStat(operation) {
      const start = performance.now();
      try { return operation(); }
      finally {
        counts.nativeStatCalls++;
        counts.nativeStatMs += performance.now() - start;
      }
    },
    // 2026-11-28: Track the phase per volume handle to keep staging and
    // active I/O separate. Either physical slot may be written first.
    volume() {
      let pendingRoot = false;
      let nextRoot = "firstRoot";
      let reads;
      return {
        read(operation, offset) {
          if (!reads) return observer.read(operation);
          const start = performance.now();
          const bytes = observer.read(operation);
          if (bytes === 0) return bytes;
          if (!Number.isSafeInteger(offset) || offset < 8192 ||
              (reads.end !== undefined && offset !== reads.end)) {
            reads = undefined;
            return bytes;
          }
          if (reads.start === undefined) {
            reads.start = start;
            reads.offset = offset;
          }
          reads.end = offset + bytes;
          reads.calls++;
          reads.bytes += bytes;
          reads.hostMs += performance.now() - start;
          return bytes;
        },
        write(operation, position) {
          const readRun = reads;
          reads = undefined;
          const rootSlot = position === 0 || position === 4096;
          const elapsed = rootSlot && readRun?.start !== undefined ? performance.now() - readRun.start : undefined;
          const bytes = observer.write(operation);
          // 2026-11-28: KIFX slots share one host flush. Separate that call
          // from classic KIFS phase counts by descriptor width and alignment.
          if (bytes === 280 && (rootSlot || position === 8192 || position === 12288)) {
            pendingRoot = "combined";
            counts.rootWrites++;
          }
          if (rootSlot && bytes === 168) {
            pendingRoot = true;
            counts.rootWrites++;
            // 2026-11-28: A contiguous read run between the payload flush
            // and first root write includes its streaming digest work.
            if (elapsed !== undefined) {
              postPayloadReads.windows++;
              postPayloadReads.calls += readRun.calls;
              postPayloadReads.bytes += readRun.bytes;
              postPayloadReads.hostMs += readRun.hostMs;
              postPayloadReads.ms += elapsed;
              if (recentPostPayloadReads.length === 128) recentPostPayloadReads.shift();
              recentPostPayloadReads.push({
                sequence: postPayloadReads.windows, offset: readRun.offset,
                calls: readRun.calls, bytes: readRun.bytes, hostMs: readRun.hostMs, ms: elapsed,
              });
            }
          }
          return bytes;
        },
        flush(operation) {
          const phase = pendingRoot === "combined" ? "combined" : pendingRoot ? nextRoot : "payload";
          pendingRoot = false;
          nextRoot = phase === "firstRoot" ? "secondRoot" : "firstRoot";
          reads = undefined;
          const result = observer.flush(() => operation(phase), phase);
          if (phase === "payload" && !observer.isPreparing()) {
            reads = { start: undefined, offset: undefined, end: undefined, calls: 0, bytes: 0, hostMs: 0 };
          }
          return result;
        },
      };
    },
  };
  return observer;
}
