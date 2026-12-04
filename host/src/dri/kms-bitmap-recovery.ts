// [RUNTIME-WORKAROUND: CHROMIUM-OFFSCREEN-BITMAP-RECOVERY]
// [RUNTIME-WORKAROUND: CHROMIUM-WEBGL-SNAPSHOT-RECOVERY]
// Both failures were observed in Chromium on macOS. The worker has a user
// agent but no Window or browser-specific globals for identifying the engine.
export function useChromiumKmsBitmapRecovery(): boolean {
  const userAgent = globalThis.navigator?.userAgent ?? "";
  return /\bMacintosh\b/.test(userAgent) && /\b(?:Chrome|Chromium|HeadlessChrome)\//.test(userAgent);
}

// [RUNTIME-WORKAROUND: CHROMIUM-WEBGL-SNAPSHOT-RECOVERY] A restored canvas
// can produce transparent createImageBitmap snapshots even with valid pixels
// in its default framebuffer. Read those pixels without consuming the buffer.
export function readRestoredKmsPixels(
  gl: WebGL2RenderingContext,
  image: ImageData,
): boolean {
  const framebuffer = gl.getParameter(gl.READ_FRAMEBUFFER_BINDING) as WebGLFramebuffer | null;
  const buffer = gl.getParameter(gl.PIXEL_PACK_BUFFER_BINDING) as WebGLBuffer | null;
  const packing = [
    [gl.PACK_ALIGNMENT, 4],
    [gl.PACK_ROW_LENGTH, 0],
    [gl.PACK_SKIP_PIXELS, 0],
    [gl.PACK_SKIP_ROWS, 0],
  ];
  // Native queries can start returning null before Chromium dispatches its
  // loss event. In particular, coercing a lost PACK_ALIGNMENT to zero would
  // raise INVALID_VALUE while unwinding the read.
  const previous = packing.map(([parameter]) => gl.getParameter(parameter) as number | null);
  if (!previous.every(value => value !== null)) return false;

  let readBuffer: number | null = null;
  gl.bindFramebuffer(gl.READ_FRAMEBUFFER, null);
  try {
    readBuffer = gl.getParameter(gl.READ_BUFFER) as number | null;
    if (readBuffer === null) return false;
    gl.bindBuffer(gl.PIXEL_PACK_BUFFER, null);
    gl.readBuffer(gl.BACK);
    for (const [parameter, value] of packing) gl.pixelStorei(parameter, value);
    const bytes = new Uint8Array(image.data.buffer, image.data.byteOffset, image.data.byteLength);
    gl.readPixels(0, 0, image.width, image.height, gl.RGBA, gl.UNSIGNED_BYTE, bytes);
    return !gl.isContextLost();
  } finally {
    if (readBuffer !== null) gl.readBuffer(readBuffer);
    gl.bindFramebuffer(gl.READ_FRAMEBUFFER, framebuffer);
    gl.bindBuffer(gl.PIXEL_PACK_BUFFER, buffer);
    for (const [index, [parameter]] of packing.entries()) gl.pixelStorei(parameter, previous[index]);
  }
}

// [RUNTIME-WORKAROUND: CHROMIUM-WEBGL-SNAPSHOT-RECOVERY] A read can fail
// while the GPU is shutting down, before isContextLost or the loss event
// reports it. Defer the frame only when there really was a context loss.
export function confirmLossAfterCaptureError(
  canvas: OffscreenCanvas,
  gl: WebGL2RenderingContext,
  error: unknown,
): Promise<null> {
  return new Promise((resolve, reject) => {
    const onLoss = () => finish(true);
    const timer = setTimeout(() => finish(gl.isContextLost()), 500);
    const finish = (lost: boolean) => {
      clearTimeout(timer);
      canvas.removeEventListener("webglcontextlost", onLoss);
      if (lost) resolve(null);
      else reject(error);
    };
    canvas.addEventListener("webglcontextlost", onLoss, { once: true });
  });
}
