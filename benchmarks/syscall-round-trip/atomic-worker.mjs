export async function probe({ buffer, count, mode, side }, send) {
  const status = new Int32Array(buffer, 0, 1);
  const samples = new Float64Array(buffer, 8);
  const now = () => performance.timeOrigin + performance.now();
  if (side === "caller") {
    for (let i = 0; i < count; i++) {
      const offset = i * 6;
      samples[offset] = now();
      Atomics.store(status, 0, 1);
      Atomics.notify(status, 0, 1);
      while (Atomics.load(status, 0) === 1) {
        if (Atomics.wait(status, 0, 1, 5000) === "timed-out") throw Error("Missing reply");
      }
      samples[offset + 5] = now();
    }
    send("done");
    return;
  }

  const turn = new MessageChannel();
  const task = () => new Promise(resolve => {
    turn.port1.onmessage = resolve;
    turn.port2.postMessage(null);
  });
  try {
    for (let i = 0; i < count; i++) {
      const offset = i * 6;
      if (mode === "task" && i > 0) await task();
      let wokeFromWait = false;
      while (Atomics.load(status, 0) === 0) {
        if (mode === "sync") {
          if (i === 0) send("ready");
          if (Atomics.wait(status, 0, 0, 5000) === "timed-out") throw Error("Missing request");
          wokeFromWait = true;
        } else {
          const wait = Atomics.waitAsync(status, 0, 0, mode === "async-bounded" ? 5000 : undefined);
          if (i === 0) send("ready");
          if (wait.async) {
            if (await wait.value === "timed-out") throw Error("Missing async request");
            wokeFromWait = true;
          }
        }
      }
      samples[offset + 1] = now();
      samples[offset + 2] = Number(wokeFromWait);
      if (mode === "task" && wokeFromWait) await task();
      samples[offset + 3] = now();
      Atomics.store(status, 0, 0);
      samples[offset + 4] = now();
      Atomics.notify(status, 0, 1);
    }
    send("done");
  } finally {
    turn.port1.close();
    turn.port2.close();
  }
}

if (typeof self === "undefined") {
  const { parentPort, workerData } = await import("node:worker_threads");
  parentPort.on("message", () => {});
  await probe(workerData, value => parentPort.postMessage(value));
  parentPort.close();
} else {
  self.onmessage = event => {
    probe(event.data, value => self.postMessage(value)).catch(error => {
      self.postMessage({ error: String(error) });
    });
  };
}
