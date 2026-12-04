// SPDX-License-Identifier: GPL-2.0-or-later

import type { NetConnection, NetConnectionEvents } from "unkernel/node";
import { AgentOp, type FileAgent } from "./file-agent";
import { MAX_DATA_BYTES } from "./protocol";

const MAX_CHUNK_BYTES = MAX_DATA_BYTES - 5;
const MAX_PENDING_BYTES = 128 * 1024;
const RETRY_DELAY_MS = 4;
const CONNECT_TIMEOUT_MS = 15_000;

function unsigned(bytes: Uint8Array): number {
  if (bytes.byteLength !== 4) throw socketError("EPROTO");
  return new DataView(bytes.buffer, bytes.byteOffset, 4).getUint32(0, true);
}

function u32(number: number): Uint8Array {
  const bytes = new Uint8Array(4);
  new DataView(bytes.buffer).setUint32(0, number, true);
  return bytes;
}

function socketError(code: string): Error {
  return Object.assign(new Error("Kandelo agent socket " + code), { code });
}

/** Queue only bounded socket chunks on the same control link as file calls. */
export function openAgentSocket(
  agent: FileAgent, address: Uint8Array, port: number, events: NetConnectionEvents,
  onRetired: () => void, preface?: Uint8Array,
): NetConnection {
  const handle = agent.request(AgentOp.NET_OPEN, u32(port), address);
  const closing = new AbortController();
  const wake = () => { resumed?.resolve(); resumed = undefined; };
  let resumed: PromiseWithResolvers<void> | undefined;
  let pending = 0;
  let paused = false;
  let draining = false;
  let receivedEof = false;
  let sentFin = false;
  let finishWriting = false;
  const outbound: Uint8Array[] = [];
  const fail = (error: Error) => {
    if (closing.signal.aborted) return;
    destroy();
    events.onClose(error);
  };
  function destroy() {
    if (closing.signal.aborted) return;
    closing.abort();
    wake();
    outbound.length = 0;
    pending = 0;
    onRetired();
    void handle.then(id => agent.request(AgentOp.CLOSE, id)).catch(() => {});
  }
  function finish() {
    if (receivedEof && sentFin && !closing.signal.aborted) {
      destroy();
      events.onClose(null);
    }
  }
  async function interval() {
    await new Promise<void>(resolve => setTimeout(resolve, RETRY_DELAY_MS));
    closing.signal.throwIfAborted();
  }
  async function whileUnavailable(action: () => Promise<Uint8Array>, deadline = Infinity): Promise<Uint8Array> {
    for (;;) {
      closing.signal.throwIfAborted();
      try { return await action(); }
      catch (error) {
        const code = (error as { code?: string }).code;
        if (code !== "EAGAIN" && code !== "EINTR") throw error;
        if (Date.now() >= deadline) throw socketError("ETIMEDOUT");
        await interval();
      }
    }
  }
  async function writeBytes(id: Uint8Array, bytes: Uint8Array, progress: (count: number) => void) {
    for (let offset = 0; offset < bytes.length;) {
      const chunk = bytes.subarray(offset, offset + MAX_CHUNK_BYTES);
      const count = unsigned(await whileUnavailable(() => agent.request(AgentOp.NET_WRITE, id, chunk)));
      if (count <= 0 || count > chunk.length) throw socketError("EIO");
      closing.signal.throwIfAborted();
      offset += count;
      progress(count);
    }
  }
  const connected = (async () => {
    const id = await handle;
    const deadline = Date.now() + CONNECT_TIMEOUT_MS;
    await whileUnavailable(() => agent.request(AgentOp.NET_CONNECTED, id), deadline);
    if (preface) await writeBytes(id, preface, () => {});
    closing.signal.throwIfAborted();
    events.onConnect();
    return id;
  })();
  void (async () => {
    const id = await connected;
    const limit = u32(MAX_CHUNK_BYTES);
    while (!closing.signal.aborted) {
      if (paused) await (resumed ??= Promise.withResolvers<void>()).promise;
      closing.signal.throwIfAborted();
      let bytes: Uint8Array;
      try { bytes = await agent.request(AgentOp.NET_READ, id, limit); }
      catch (error) {
        const code = (error as { code?: string }).code;
        if (code !== "EAGAIN" && code !== "EINTR") throw error;
        await interval();
        continue;
      }
      closing.signal.throwIfAborted();
      if (bytes.length > MAX_CHUNK_BYTES) throw socketError("EPROTO");
      if (bytes.length === 0) {
        receivedEof = true;
        events.onEnd();
        finish();
        return;
      }
      if (paused) await (resumed ??= Promise.withResolvers<void>()).promise;
      closing.signal.throwIfAborted();
      events.onData(bytes);
    }
  })().catch(fail);
  function drain() {
    if (draining || closing.signal.aborted) return;
    draining = true;
    void (async () => {
      const id = await connected;
      let next: Uint8Array | undefined;
      while ((next = outbound.shift()) !== undefined) {
        await writeBytes(id, next, count => {
          pending -= count;
          events.onDrain();
        });
      }
      if (finishWriting && !sentFin) {
        await agent.request(AgentOp.NET_SHUTDOWN, id);
        closing.signal.throwIfAborted();
        sentFin = true;
        finish();
      }
    })().catch(fail).finally(() => {
      draining = false;
      if (outbound.length || (finishWriting && !sentFin)) drain();
    });
  }
  return {
    write(bytes) {
      if (closing.signal.aborted || finishWriting || !bytes.length) return;
      if (bytes.length > MAX_PENDING_BYTES - pending) { fail(socketError("ENOBUFS")); return; }
      pending += bytes.length;
      outbound.push(bytes.slice());
      drain();
    },
    end() { finishWriting = true; drain(); },
    destroy,
    pause() { paused = true; },
    resume() { paused = false; wake(); },
    get buffered() { return pending; },
  };
}
