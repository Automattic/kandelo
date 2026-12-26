// Transform feedback on the kgpu WebGL 2 backend (stream version 24), over
// the WebGL 2 double. No executor: each case calls the backend as the
// executor's `FeedbackDraw` does (bind each range, draw, unbind), so what
// it proves is that the WebGL 2 calls capture what the guest driver
// planned, with ANGLE's refusals of a capture buffer bound anywhere else
// modeled by the double.
import { describe, expect, it } from 'vitest';
import { INITIAL_DRAW_STATE } from './support/kgpu-webgl-backend';
import { createWebgl2Backend, type KgpuWebgl2Context } from './support/kgpu-webgl-backend';
import { createWebGL2Context, type DoubleBuffer } from './support/kgpu-webgl2-double';

const POINTS = 0, TRIANGLES = 4, FLOAT = 0x1406, STATIC_DRAW = 0x88e4, STREAM_READ = 0x88e1;
const INTERLEAVED_ATTRIBS = 0x8c8c, SEPARATE_ATTRIBS = 0x8c8d, TRANSFORM_FEEDBACK_BUFFER = 0x8c8e;
const OTHER = 0;

// As the GLSL emitter writes a capturing vertex stage: the guest's main
// renamed, then the hidden outputs copied before the depth range folds
// into gl_Position.
const VS = '#version 300 es\nlayout(location=0) in highp vec4 _kpos;\nlayout(location=1) in highp vec4 _kcol;\n'
  + 'uniform highp vec4 _gDepth;\nout highp vec4 _kv;\nout highp vec4 _gXfbPosition;\n'
  + 'void _kmain() { (_kv = _kcol); (gl_Position = _kpos); }\n'
  + 'void main() {\n  _kmain();\n  _gXfbPosition = gl_Position;\n  gl_Position.z *= _gDepth.w;\n}\n';
const FS = '#version 300 es\nprecision mediump float;\nin highp vec4 _kv;\n'
  + 'layout(location=0) out highp vec4 _gFragColor;\nvoid main() { (_gFragColor = _kv); }\n';

interface FeedbackGl {
  getError(): number;
  buffers(): DoubleBuffer[];
  draws(): { mode: number; count: number; rasterized: boolean }[];
  bindings(): { buffers: [number, DoubleBuffer][] };
  enable(capability: number): void;
  isEnabled?(capability: number): boolean;
}

/** A context drawing into a 4x4 surface, with array buffer 1 holding
 * three vertices of position then color, arrays 0 and 1 reading it, and
 * capture buffers 2 and 3 of 128 bytes each. */
function capturing(varyings: string[], mode: number) {
  const double = createWebGL2Context() as unknown as KgpuWebgl2Context;
  const gl = double.gl as unknown as FeedbackGl;
  const b = createWebgl2Backend(double, () => {});
  expect(b.createContext(1)).toBe(0);
  expect(b.createSurface(1, 1, 4, 4, 0, 0, false)).toBe(0);
  b.bindSurface(1, 1);
  b.viewport(1, 0, 0, 4, 4);
  expect(b.createProgram(1, 5, VS, FS, [[0, '_kpos'], [1, '_kcol']], [], varyings, mode)).toBe(0);
  const vertices = Float32Array.of(
    -1, -1, 0, 1, 0.1, 0.2, 0.3, 0.4,
    1, -1, 0.5, 1, 0.5, 0.6, 0.7, 0.8,
    -1, 1, -0.5, 1, 0.9, 1.0, 1.1, 1.2,
  );
  expect(b.createBuffer(1, 1, OTHER)).toBe(0);
  expect(b.bufferData(1, 1, OTHER, vertices.byteLength, STATIC_DRAW, new Uint8Array(vertices.buffer))).toBe(0);
  for (const name of [2, 3]) {
    expect(b.createBuffer(1, name, OTHER)).toBe(0);
    expect(b.bufferData(1, name, OTHER, 128, STREAM_READ, null)).toBe(0);
  }
  expect(b.attribPointer(1, 0, 1, 4, FLOAT, 0, 32, 0)).toBe(0);
  expect(b.attribPointer(1, 1, 1, 4, FLOAT, 0, 32, 16)).toBe(0);
  b.attribEnable(1, 0, 1);
  b.attribEnable(1, 1, 1);
  b.useProgram(1, 5);
  b.drawState(1, INITIAL_DRAW_STATE);
  expect(gl.getError()).toBe(0);
  /** What the executor's `FeedbackDraw` sends: each range, the draw,
   * each range unbound. */
  const capture = (ranges: [buffer: number, offset: number, size: number][], drawMode: number, first: number,
    count: number, instances = 1, discard = 0): number => {
    ranges.forEach(([buffer, offset, size], i) => expect(b.feedbackRange(1, i, buffer, offset, size)).toBe(0));
    const drawn = b.feedbackDraw(1, drawMode, first, count, instances, discard);
    ranges.forEach((_, i) => expect(b.feedbackRange(1, i, 0, 0, 0)).toBe(0));
    return drawn;
  };
  /** Buffer `name`'s floats, read back as the executor reads them. */
  const floats = (name: number, offset: number, count: number): number[] => {
    const out = new Uint8Array(count * 4);
    expect(b.readBuffer(1, name, OTHER, offset, out)).toBe(0);
    return [...new Float32Array(out.buffer)].map(v => Math.round(v * 100) / 100);
  };
  return { b, gl, capture, floats };
}

describe('kgpu WebGL 2 backend: transform feedback', () => {
  it('captures_separate_varyings_into_their_ranges', () => {
    const { gl, capture, floats } = capturing(['_gXfbPosition', '_kv'], SEPARATE_ATTRIBS);
    // A triangle: three vertices of 16 bytes at each point, the second
    // range starting 16 bytes in, as a session's earlier writes place it.
    expect(capture([[2, 0, 48], [3, 16, 48]], TRIANGLES, 0, 3)).toBe(0);
    expect(gl.getError()).toBe(0);
    // gl_Position as the shader wrote it: the depth fold came after.
    expect(floats(2, 0, 12)).toEqual([-1, -1, 0, 1, 1, -1, 0.5, 1, -1, 1, -0.5, 1]);
    expect(floats(3, 0, 16)).toEqual([0, 0, 0, 0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1, 1.1, 1.2]);
    expect(gl.draws().map(d => [d.mode, d.count])).toEqual([[TRIANGLES, 3]]);
  });

  it('captures_interleaved_varyings_per_instance', () => {
    const { gl, capture, floats } = capturing(['_kv', '_gXfbPosition'], INTERLEAVED_ATTRIBS);
    // Points 1 and 2, twice: four vertices of two varyings each.
    expect(capture([[2, 0, 128]], POINTS, 1, 2, 2)).toBe(0);
    expect(gl.getError()).toBe(0);
    const vertex1 = [0.5, 0.6, 0.7, 0.8, 1, -1, 0.5, 1], vertex2 = [0.9, 1, 1.1, 1.2, -1, 1, -0.5, 1];
    expect(floats(2, 0, 32)).toEqual([...vertex1, ...vertex2, ...vertex1, ...vertex2]);
  });

  it('captures_with_the_rasterizer_discarding_only_for_that_draw', () => {
    const { gl, capture, floats } = capturing(['_gXfbPosition'], SEPARATE_ATTRIBS);
    expect(capture([[2, 0, 48]], TRIANGLES, 0, 3, 1, 1)).toBe(0);
    expect(gl.getError()).toBe(0);
    expect(floats(2, 32, 4)).toEqual([-1, 1, -0.5, 1]);
    // Captured but not rasterized; the next draw rasterizes again.
    expect(capture([[2, 48, 48]], TRIANGLES, 0, 3)).toBe(0);
    expect(gl.draws().map(d => d.rasterized)).toEqual([false, true]);
  });

  it('releases_scratch_bindings_that_webgl_refuses_during_capture', () => {
    const { b, gl, capture, floats } = capturing(['_gXfbPosition'], SEPARATE_ATTRIBS);
    // A read-back leaves buffer 2 at COPY_READ_BUFFER and attribPointer
    // leaves buffer 1 at ARRAY_BUFFER; WebGL 2 refuses a capture into a
    // buffer bound at any other target, so the draw unbinds them first.
    floats(2, 0, 1);
    expect(gl.bindings().buffers.map(([, buffer]) => buffer)).toContain(gl.buffers()[1]);
    expect(capture([[2, 0, 48]], TRIANGLES, 0, 3)).toBe(0);
    expect(gl.getError()).toBe(0);
    expect(floats(2, 0, 4)).toEqual([-1, -1, 0, 1]);
    // An array reading the capture buffer is detached by the executor
    // (`AttribDetach`) before the capture; without it WebGL refuses.
    expect(b.attribPointer(1, 2, 3, 4, FLOAT, 0, 0, 0)).toBe(0);
    expect(capture([[3, 0, 48]], TRIANGLES, 0, 3)).toBe(0);
    expect(gl.getError()).toBe(0x0502);
    b.attribDetach(1, 2);
    expect(capture([[3, 0, 48]], TRIANGLES, 0, 3)).toBe(0);
    expect(gl.getError()).toBe(0);
    expect(floats(3, 16, 4)).toEqual([1, -1, 0.5, 1]);
    expect(gl.bindings().buffers.filter(([target]) => target === TRANSFORM_FEEDBACK_BUFFER)).toEqual([]);
  });
});

describe('the WebGL 2 double', () => {
  it('refuses_what_webgl_2_refuses_during_capture', () => {
    const { gl, capture } = capturing(['_gXfbPosition', '_kv'], SEPARATE_ATTRIBS);
    // One buffer at two points a draw writes: ANGLE refuses the draw.
    expect(capture([[2, 0, 48], [2, 64, 48]], TRIANGLES, 0, 3)).toBe(0);
    expect(gl.getError()).toBe(0x0502);
    // The capture's program is installed now; the double's own calls.
    const raw = gl as unknown as Record<string, (...args: unknown[]) => void>;
    const [, two, three] = gl.buffers();
    raw.bindBufferRange!(TRANSFORM_FEEDBACK_BUFFER, 0, two, 0, 32);
    raw.bindBufferBase!(TRANSFORM_FEEDBACK_BUFFER, 1, three);
    raw.beginTransformFeedback!(TRIANGLES);
    expect(gl.getError()).toBe(0);
    // Another mode, an indexed draw, too little room, a program change and
    // a rebinding are each refused while the capture runs (ES 3.0.6
    // §2.15.2), and End twice is too.
    raw.drawArrays!(POINTS, 0, 3);
    expect(gl.getError()).toBe(0x0502);
    raw.drawArrays!(TRIANGLES, 0, 3);
    expect(gl.getError()).toBe(0x0502);
    raw.useProgram!(null);
    expect(gl.getError()).toBe(0x0502);
    raw.bindBufferBase!(TRANSFORM_FEEDBACK_BUFFER, 0, three);
    expect(gl.getError()).toBe(0x0502);
    raw.endTransformFeedback!();
    raw.endTransformFeedback!();
    expect(gl.getError()).toBe(0x0502);
    expect(gl.draws()).toEqual([]);
  });
});
