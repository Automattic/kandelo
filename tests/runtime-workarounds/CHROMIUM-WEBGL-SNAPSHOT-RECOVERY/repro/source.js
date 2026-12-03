const surface = new OffscreenCanvas(1280, 612);
const gl = surface.getContext('webgl2', { antialias: false, premultipliedAlpha: false, depth: true, stencil: true, preserveDrawingBuffer: true });
const copy = new OffscreenCanvas(1, 1).getContext('2d', { willReadFrequently: true });
let phase = 0;
let busy = false;
const direct = new Uint8Array(4);
surface.addEventListener('webglcontextlost', e => e.preventDefault());
surface.addEventListener('webglcontextrestored', () => {
  if (++phase === 1) surface.height++;
  gl.viewport(0, 0, surface.width, surface.height);
});
setInterval(async () => {
  if (busy || !gl || gl.isContextLost()) return;
  busy = true;
  const generation = phase;
  try {
    gl.clearColor(+(generation === 0), +(generation === 1), +(generation === 2), 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    const bitmap = await createImageBitmap(surface);
    try {
      if (gl.isContextLost() || generation !== phase) return;
      copy.clearRect(0, 0, 1, 1);
      copy.drawImage(bitmap, 0, 0, 1, 1, 0, 0, 1, 1);
      gl.readPixels(0, surface.height - 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, direct);
      postMessage({ phase: generation, direct: [...direct], bitmap: [...copy.getImageData(0, 0, 1, 1).data] });
    } finally { bitmap.close(); }
  } catch (error) {
    if (!gl.isContextLost() && phase === generation) postMessage({ error: String(error) });
  } finally { busy = false; }
}, 75);
