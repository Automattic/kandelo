/**
 * The display end of a kgpu display machine (Rust GPU slice 5 Task 8b,
 * ruling G2): the embedder's canvas shows the frames the GPU worker's
 * presenter draws.
 *
 * Ownership: the executor decides every frame; `KgpuHost` relays each one
 * from the GPU worker to `BrowserKernelOptions.gpuDisplay.port`. The sink
 * only shows them: it checks that each frame is newer than the last,
 * shows it with a `bitmaprenderer` context (`transferFromImageBitmap`,
 * which takes the bitmap without a copy), and acknowledges it, so the
 * presenter may draw the next. A frame older than the one shown (a
 * reordered or stale relay) is closed unseen and still acknowledged.
 *
 * WHY the acknowledgement: at most one frame is in flight between the GPU
 * worker and the screen. A sink that falls behind (a busy main thread)
 * makes the presenter skip frames instead of queueing bitmaps (review
 * focus 4).
 */
import { KGPU_FRAME, KGPU_FRAME_ACK, type KgpuFrameAck, type KgpuFrameMessage } from "./protocol.ts";

export interface KgpuDisplaySinkOptions {
  /** Each newer frame, called in the task that shows it: its sequence,
   * size, the CRTC's mode and the rectangle of the frame it fills (the
   * message's, so a page can pair the pixels on the canvas with their own
   * geometry), whether it carried a bitmap the canvas now shows, the
   * executor's draw time, and how long it took from capture in the GPU
   * worker to being shown, in ms (Open decision 3's relay cost). */
  onFrame?: (frame: {
    sequence: number; width: number; height: number;
    mode: [number, number]; viewport: [number, number, number, number];
    shown: boolean; drawUs: number; relayMs: number;
  }) => void;
}

/** Show the frames `port` carries on `canvas` until the returned function
 * detaches the sink. */
export function attachKgpuDisplaySink(canvas: HTMLCanvasElement | OffscreenCanvas, port: MessagePort,
  options: KgpuDisplaySinkOptions = {}): () => void {
  const context = (canvas as OffscreenCanvas).getContext("bitmaprenderer") as ImageBitmapRenderingContext | null;
  if (!context) throw new Error("kgpu display sink: the canvas has no bitmaprenderer context");
  let last = -1;
  const onMessage = (event: MessageEvent) => {
    const m = event.data as Partial<KgpuFrameMessage> | null;
    if (!m || m.type !== KGPU_FRAME || !Number.isInteger(m.sequence)) return;
    const sequence = m.sequence!;
    const bitmap = m.bitmap ?? null;
    // Sequences increase by one per relayed frame (mod 2^32); anything not
    // after the last is stale.
    const newer = last < 0 || (((sequence - last) >>> 0) < 0x8000_0000 && sequence !== last);
    if (newer) {
      last = sequence;
      if (bitmap) {
        if (canvas.width !== bitmap.width) canvas.width = bitmap.width;
        if (canvas.height !== bitmap.height) canvas.height = bitmap.height;
        context.transferFromImageBitmap(bitmap);
      }
      options.onFrame?.({
        sequence, width: m.width ?? 0, height: m.height ?? 0,
        mode: m.mode ?? [0, 0], viewport: m.viewport ?? [0, 0, 0, 0],
        shown: bitmap !== null, drawUs: m.drawUs ?? 0,
        relayMs: (performance.timeOrigin + performance.now()) - (m.capturedAt ?? 0),
      });
    } else {
      bitmap?.close();
    }
    const ack: KgpuFrameAck = { type: KGPU_FRAME_ACK, sequence };
    port.postMessage(ack);
  };
  port.addEventListener("message", onMessage);
  port.start();
  // Detaching stops showing and acknowledging frames. The presenter then
  // keeps its one unacknowledged frame outstanding and skips every later
  // one, so the display pauses until a sink acknowledges again. A frame
  // that arrives after detaching reaches no listener and is not closed
  // here: the port drops it, and its bitmap is freed when collected. Not
  // closing it leaves a sink attached later to the same port free to
  // receive frames without a closed-bitmap race against this one.
  return () => {
    port.removeEventListener("message", onMessage);
  };
}
