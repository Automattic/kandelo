onmessage = ({ data: { target, port, mode } }) => {
  const context = target.getContext(mode);
  if (!context) throw new Error(`${mode} is unavailable`);
  port.onmessage = ({ data: {frame, green} }) => {
    try {
      if (target.width !== frame.width) target.width = frame.width;
      if (target.height !== frame.height) target.height = frame.height;
      if (mode === 'bitmaprenderer') {
        context.transferFromImageBitmap(frame);
      } else {
        context.globalCompositeOperation = 'copy';
        context.drawImage(frame, 0, 0);
      }
      if (green) postMessage('green');
      port.postMessage('displayed');
    } finally {
      frame.close();
    }
  };
};
