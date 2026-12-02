onmessage = ({ data: port }) => {
  const source = new OffscreenCanvas(1280, 612);
  const gl = source.getContext('webgl2', { antialias: false, premultipliedAlpha: false, depth: true, stencil: true, preserveDrawingBuffer: true });
  if (!gl) throw new Error('WebGL2 is unavailable');
  let phase = 0;
  let busy = false;
  source.addEventListener('webglcontextlost', event => event.preventDefault());
  source.addEventListener('webglcontextrestored', () => {
    phase = 1;
    source.height = 613;
    gl.viewport(0, 0, source.width, source.height);
    postMessage('restored');
  });
  const sample = new OffscreenCanvas(1, 1).getContext('2d', { willReadFrequently: true });
  port.onmessage = () => { busy = false; };
  setInterval(async () => {
    if (busy || gl.isContextLost()) return;
    busy = true;
    try {
      gl.clearColor(1 - phase, phase, 0, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
      try {
        const frame = await createImageBitmap(source);
        sample.clearRect(0, 0, 1, 1);
        sample.drawImage(frame, 0, 0, 1, 1, 0, 0, 1, 1);
        const green = Array.from(sample.getImageData(0, 0, 1, 1).data).join() === '0,255,0,255';
        port.postMessage({frame, green}, [frame]);
      } catch (error) {
        busy = false;
        if (!gl.isContextLost()) postMessage({ error: String(error) });
      }
    } catch (error) {
      busy = false;
      postMessage({ error: String(error) });
    }
  }, 60);
};
