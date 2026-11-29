import { useChromiumKmsBitmapRecovery } from "./kms-bitmap-recovery";

function createBitmapPlane(canvas: OffscreenCanvas, useRecovery: boolean) {
  if (useRecovery) {
    // [RUNTIME-WORKAROUND: CHROMIUM-OFFSCREEN-BITMAP-RECOVERY] A transferred
    // bitmaprenderer can keep accepting frames while its canvas stays blank
    // after a GPU restart. Keep the software replacement in this worker.
    const context = canvas.getContext("2d", { willReadFrequently: true });
    if (!context) throw new Error("KMS bitmap recovery requires a 2D context");
    return {
      draw(frame: ImageBitmap) {
        context.globalCompositeOperation = "copy";
        context.drawImage(frame, 0, 0);
      },
      clear() { context.clearRect(0, 0, canvas.width, canvas.height); },
    };
  }
  const context = canvas.getContext("bitmaprenderer");
  if (!context) throw new Error("KMS bitmap display requires bitmaprenderer");
  return {
    draw: (frame: ImageBitmap) => context.transferFromImageBitmap(frame),
    clear: () => context.transferFromImageBitmap(null),
  };
}

/** Disposable browser display. Its port admits only bounded independent device
 * images. A retirement acknowledgement follows every consumed frame and clears
 * both display surfaces before the parent terminates this realm. */
export function attachKmsBitmapDisplay(canvases: OffscreenCanvas[], port: MessagePort): void {
  if (canvases.length < 1 || canvases.length > 2) throw new Error('Invalid KMS bitmap planes');
  const useRecovery = useChromiumKmsBitmapRecovery();
  const contexts = canvases.map(canvas => createBitmapPlane(canvas, useRecovery));
  let last = 0;
  port.onmessage = event => {
    const value = event.data;
    if (value?.type === 'retire') {
      if (value.sequence !== last) throw new Error('Invalid KMS bitmap retirement sequence');
      for (const context of contexts) context.clear();
      port.postMessage({ type: 'retired', sequence: last });
      port.onmessage = null;
      port.onmessageerror = null;
      port.close();
      return;
    }
    const frames: unknown[] = Array.isArray(value?.frames) ? value.frames : [];
    try {
      const { type, sequence, planes } = value ?? {};
      if (type !== 'frame' || !Number.isSafeInteger(sequence) || sequence !== last + 1
          || !frames.length || frames.length > contexts.length
          || !Array.isArray(planes) || planes.length !== frames.length
          || new Set(planes).size !== planes.length
          || planes.some(plane => !Number.isInteger(plane) || plane < 0 || plane >= contexts.length)) {
        throw new Error('Invalid KMS bitmap frame');
      }
      // Validate the whole bundle before consuming any plane.
      for (const frame of frames) {
        if (!(frame instanceof ImageBitmap) || frame.width < 1 || frame.width > 3840
            || frame.height < 1 || frame.height > 2160) throw new Error('Invalid KMS bitmap extent');
      }
      for (let i = 0; i < frames.length; i++) {
        const frame = frames[i] as ImageBitmap;
        const plane = planes[i];
        if (canvases[plane].width !== frame.width) canvases[plane].width = frame.width;
        if (canvases[plane].height !== frame.height) canvases[plane].height = frame.height;
        contexts[plane].draw(frame);
      }
      last = sequence;
      port.postMessage({ type: 'ack', sequence });
    } finally {
      // Also close malformed/unconsumed siblings. Native transfer consumes an
      // image; closing a consumed image is harmless.
      for (const frame of frames) if (frame instanceof ImageBitmap) frame.close();
    }
  };
  port.onmessageerror = () => { throw new Error('Invalid KMS bitmap display message'); };
  port.start();
  // [RUNTIME-WORKAROUND: FIREFOX-BITMAP-PORT-STARTUP] The producer waits
  // until both native contexts and the receiving port are initialized.
  port.postMessage({ type: 'ready' });
}
