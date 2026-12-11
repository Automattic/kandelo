/**
 * Regression replays (Rust GPU slice 7, ruling J8): the GPU worker's byte
 * moving for a capture and for a replay. Test-only.
 *
 * Ownership: the executor (crates/gpu-executor `replay.rs`) defines the
 * `kgpu-replay` format and decides every byte of a capture and every write
 * of a replay's backing. This file parses none of it. A capture is the
 * concatenation of what the executor's `capture_write` and `capture_copy`
 * imports hand over, in call order, posted in chunks on a BroadcastChannel
 * that the recording spec listens on. A replay's backing is a fresh
 * `WebAssembly.Memory` that stands for the memory group's, sized and filled
 * by the executor's `replay_backing` and `replay_poke` imports.
 *
 * WHY a BroadcastChannel: the GPU worker is started by the kernel worker,
 * not the page, and a capture is test-only; a named channel reaches the
 * spec's page without a port threaded through the session, the kernel host
 * and `KgpuHost` for a production path that never uses it. Capture is off
 * unless a development build's spec hook names a channel
 * (`GpuWorkerInit.capture`).
 */

import { MEMORY_GROUP_MAXIMUM_PAGES } from "../generated/program-extensions.ts";

/** GPU worker -> page: `bytes` continue the capture. */
export const KGPU_CAPTURE_CHUNK = "kandelo.kgpu.capture-chunk.v1" as const;
/** Page -> GPU worker: name the last frame drawn as a present the capture
 * may be packed at, and keep capturing. */
export const KGPU_CAPTURE_MARK = "kandelo.kgpu.capture-mark.v1" as const;
/** GPU worker -> page: every chunk up to the mark (its End record) has
 * been posted. */
export const KGPU_CAPTURE_MARKED = "kandelo.kgpu.capture-marked.v1" as const;

/** Bytes buffered before a chunk is posted. */
const CHUNK_BYTES = 4 << 20;

/** The capture's output: bytes in the order the executor hands them. */
export class CaptureSink {
  readonly #channel: BroadcastChannel;
  #parts: Uint8Array[] = [];
  #buffered = 0;

  constructor(channel: string, onMark: () => void) {
    this.#channel = new BroadcastChannel(channel);
    this.#channel.onmessage = (event: MessageEvent) => {
      if ((event.data as { type?: unknown } | null)?.type === KGPU_CAPTURE_MARK) onMark();
    };
  }

  /** Append a copy of `bytes` (executor memory, which may move later). */
  write(bytes: Uint8Array): void {
    this.#append(bytes.slice());
  }

  /** Append `length` bytes of `group` at `offset`; any part outside it is
   * zero, so the executor's framing holds. */
  copy(group: Uint8Array, offset: number, length: number): void {
    const out = new Uint8Array(length);
    const end = Math.min(offset + length, group.byteLength);
    if (offset < end) out.set(group.subarray(offset, end));
    this.#append(out);
  }

  /** Post what is buffered, then that the mark is in it. */
  marked(): void {
    this.#post();
    this.#channel.postMessage({ type: KGPU_CAPTURE_MARKED });
  }

  #append(bytes: Uint8Array): void {
    this.#parts.push(bytes);
    this.#buffered += bytes.byteLength;
    if (this.#buffered >= CHUNK_BYTES) this.#post();
  }

  #post(): void {
    if (this.#buffered === 0) return;
    const chunk = new Uint8Array(this.#buffered);
    let at = 0;
    for (const part of this.#parts) {
      chunk.set(part, at);
      at += part.byteLength;
    }
    this.#parts = [];
    this.#buffered = 0;
    this.#channel.postMessage({ type: KGPU_CAPTURE_CHUNK, bytes: chunk });
  }
}

/** A replay's backing: what the executor sizes and fills. */
export class ReplayBacking {
  memory: WebAssembly.Memory = new WebAssembly.Memory({ initial: 0, maximum: 0 });

  /** A fresh, zeroed backing of at least `bytes` bytes. It stands in for
   * a group backing, so it is refused (EINVAL) above a memory group's
   * maximum pages: no capture can need more, and the engine would charge
   * the whole declared size. */
  resize(bytes: number): number {
    if (!Number.isSafeInteger(bytes) || bytes < 0) return -22;
    const pages = Math.ceil(bytes / 65536);
    if (pages > MEMORY_GROUP_MAXIMUM_PAGES) return -22;
    try {
      this.memory = new WebAssembly.Memory({ initial: pages, maximum: pages });
    } catch {
      return -12;
    }
    return 0;
  }

  poke(at: number, bytes: Uint8Array): number {
    const view = new Uint8Array(this.memory.buffer);
    if (!Number.isSafeInteger(at) || at < 0 || at + bytes.byteLength > view.byteLength) return -14;
    view.set(bytes, at);
    return 0;
  }
}
