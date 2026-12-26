// Occlusion query segments on the kgpu WebGL 2 backend (stream version
// 24), over the WebGL 2 double. No executor: each case calls the backend as
// the executor does around a context's draws (begin a segment, draw, end
// it, then ask for its answer on a later poll), so what it proves is that
// the WebGL 2 calls answer whether a sample passed, no sooner than WebGL 2
// gives a result (between tasks), and that segments are released.
import { describe, expect, it } from 'vitest';
import { EIO, INITIAL_DRAW_STATE } from './support/kgpu-webgl-backend';
import { createWebgl2Backend, type KgpuWebgl2Context } from './support/kgpu-webgl-backend';
import { createWebGL2Context } from './support/kgpu-webgl2-double';

const TRIANGLES = 4, FLOAT = 0x1406, STATIC_DRAW = 0x88e4, OTHER = 0;
const ANY_SAMPLES_PASSED = 0x8c2f, ANY_SAMPLES_PASSED_CONSERVATIVE = 0x8d6a;
// `KgpuBackend.queryResult`'s answers.
const PENDING = 0, NONE = 1, PASSED = 2;

const VS = '#version 300 es\nlayout(location=0) in highp vec4 _kpos;\nlayout(location=1) in highp vec4 _kcol;\n'
  + 'out highp vec4 _kv;\nvoid main() { (_kv = _kcol); (gl_Position = _kpos); }\n';
const FS = '#version 300 es\nprecision mediump float;\nin highp vec4 _kv;\n'
  + 'layout(location=0) out highp vec4 _gFragColor;\nvoid main() { (_gFragColor = _kv); }\n';

/** The next task, when WebGL 2 may first answer a query ended in this
 * one. */
const nextTask = () => new Promise(resolve => setTimeout(resolve, 0));

/** A context drawing into a 4x4 surface, with buffer 1 holding a triangle
 * that covers the surface's lower left half and buffer 2 one wholly
 * outside the viewport; `triangle` points the arrays at one of them. */
function drawing() {
  const double = createWebGL2Context() as unknown as KgpuWebgl2Context & { canvas: EventTarget };
  const gl = double.gl as unknown as { getError(): number };
  const b = createWebgl2Backend(double, () => {});
  expect(b.createContext(1)).toBe(0);
  expect(b.createSurface(1, 1, 4, 4, 0, 0, false)).toBe(0);
  b.bindSurface(1, 1);
  b.viewport(1, 0, 0, 4, 4);
  expect(b.createProgram(1, 5, VS, FS, [[0, '_kpos'], [1, '_kcol']], [])).toBe(0);
  const inside = Float32Array.of(-1, -1, 0, 1, 1, 0, 0, 1, 1, -1, 0, 1, 1, 0, 0, 1, -1, 1, 0, 1, 1, 0, 0, 1);
  const outside = Float32Array.of(2, 2, 0, 1, 1, 0, 0, 1, 3, 2, 0, 1, 1, 0, 0, 1, 2, 3, 0, 1, 1, 0, 0, 1);
  for (const [name, vertices] of [[1, inside], [2, outside]] as const) {
    expect(b.createBuffer(1, name, OTHER)).toBe(0);
    expect(b.bufferData(1, name, OTHER, vertices.byteLength, STATIC_DRAW, new Uint8Array(vertices.buffer))).toBe(0);
  }
  b.attribEnable(1, 0, 1);
  b.attribEnable(1, 1, 1);
  b.useProgram(1, 5);
  b.drawState(1, INITIAL_DRAW_STATE);
  const triangle = (buffer: number) => {
    expect(b.attribPointer(1, 0, buffer, 4, FLOAT, 0, 32, 0)).toBe(0);
    expect(b.attribPointer(1, 1, buffer, 4, FLOAT, 0, 32, 16)).toBe(0);
  };
  triangle(1);
  expect(gl.getError()).toBe(0);
  return { b, gl, triangle, lose: () => double.canvas.dispatchEvent(new Event('kgpu-test-lose')) };
}

describe('kgpu WebGL 2 occlusion queries', () => {
  it('answers whether a segment passed a sample, from the task after its end', async () => {
    const { b, gl, triangle } = drawing();
    expect(b.queryBegin(1, 1, ANY_SAMPLES_PASSED)).toBe(0);
    expect(b.draw(1, TRIANGLES, 0, 3)).toBe(0);
    b.queryEnd(1, ANY_SAMPLES_PASSED);
    triangle(2);
    expect(b.queryBegin(1, 2, ANY_SAMPLES_PASSED)).toBe(0);
    expect(b.draw(1, TRIANGLES, 0, 3)).toBe(0);
    b.queryEnd(1, ANY_SAMPLES_PASSED);
    expect(gl.getError()).toBe(0);
    // Nothing is answered in the task that ended them.
    expect(b.queryResult(1, 1)).toBe(PENDING);
    expect(b.queryResult(1, 2)).toBe(PENDING);
    await nextTask();
    expect(b.queryResult(1, 1)).toBe(PASSED);
    expect(b.queryResult(1, 2)).toBe(NONE);
    b.queryDelete(1, 1);
    b.queryDelete(1, 2);
    expect(gl.getError()).toBe(0);
    // A released segment is one the executor no longer names.
    expect(() => b.queryResult(1, 1)).toThrow(/unknown kgpu query segment 1/);
  });

  it('keeps one segment of each target active at once', async () => {
    const { b, gl } = drawing();
    expect(b.queryBegin(1, 1, ANY_SAMPLES_PASSED)).toBe(0);
    expect(b.queryBegin(1, 2, ANY_SAMPLES_PASSED_CONSERVATIVE)).toBe(0);
    expect(b.draw(1, TRIANGLES, 0, 3)).toBe(0);
    b.queryEnd(1, ANY_SAMPLES_PASSED);
    b.queryEnd(1, ANY_SAMPLES_PASSED_CONSERVATIVE);
    // A new segment of a target whose last one has ended.
    expect(b.queryBegin(1, 3, ANY_SAMPLES_PASSED)).toBe(0);
    b.queryEnd(1, ANY_SAMPLES_PASSED);
    expect(gl.getError()).toBe(0);
    await nextTask();
    expect([1, 2, 3].map(segment => b.queryResult(1, segment))).toEqual([PASSED, PASSED, NONE]);
    // A segment name the context still holds is an executor defect.
    expect(() => b.queryBegin(1, 3, ANY_SAMPLES_PASSED)).toThrow(/segment 3 exists/);
  });

  it('releases a destroyed context\'s segments and answers a lost renderer with EIO', async () => {
    const { b, gl, lose } = drawing();
    expect(b.queryBegin(1, 1, ANY_SAMPLES_PASSED)).toBe(0);
    b.queryEnd(1, ANY_SAMPLES_PASSED);
    b.destroyContext(1);
    expect(gl.getError()).toBe(0);
    expect(() => b.queryResult(1, 1)).toThrow(/unknown kgpu query segment/);

    expect(b.createContext(2)).toBe(0);
    expect(b.queryBegin(2, 1, ANY_SAMPLES_PASSED)).toBe(0);
    b.queryEnd(2, ANY_SAMPLES_PASSED);
    lose();
    await nextTask();
    expect(b.queryResult(2, 1)).toBe(-EIO);
    expect(b.queryBegin(2, 2, ANY_SAMPLES_PASSED)).toBe(-EIO);
    b.queryDelete(2, 1);
  });
});
