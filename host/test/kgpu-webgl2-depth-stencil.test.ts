// Uploads of FLOAT_32_UNSIGNED_INT_24_8_REV texels on the kgpu WebGL 2
// backend (`depthStencilSubImage`). WebGL 2 takes no data of that type, so
// the backend draws the texels into the image; the executor has split
// them into depths and stencil indices (crates/gpu-executor
// `depth_stencil.rs`). The WebGL 2 double renders no shaders, so these
// cases record the calls the pass makes and check their order and
// arguments, and what the pass leaves behind for the next caller: the
// texture's level range, nothing bound, and fixed-function state the next
// draw applies again. Browsers verify the pixels.
import { describe, expect, it } from 'vitest';
import { createWebgl2Backend, INITIAL_DRAW_STATE, type KgpuWebgl2Context } from './support/kgpu-webgl-backend';

const FRAMEBUFFER = 0x8d40, DRAW_FRAMEBUFFER_BINDING = 0x8ca6, READ_FRAMEBUFFER_BINDING = 0x8caa;
const DRAW_FRAMEBUFFER = 0x8ca9, READ_FRAMEBUFFER = 0x8ca8, FRAMEBUFFER_COMPLETE = 0x8cd5;
const TEXTURE_2D = 0x0de1, TEXTURE_2D_ARRAY = 0x8c1a, TEXTURE_CUBE_MAP = 0x8513, CUBE_NEGATIVE_Y = 0x8518;
const TEXTURE_BASE_LEVEL = 0x813c, TEXTURE_MAX_LEVEL = 0x813d, DEPTH_STENCIL_ATTACHMENT = 0x821a;
const R32F = 0x822e, R8UI = 0x8232, RED = 0x1903, RED_INTEGER = 0x8d94, FLOAT = 0x1406, UNSIGNED_BYTE = 0x1401;
const STENCIL = 0x1802, ALWAYS = 0x0207, KEEP = 0x1e00, REPLACE = 0x1e01, FRONT_AND_BACK = 0x0408;
const DEPTH_TEST = 0x0b71, STENCIL_TEST = 0x0b90, SCISSOR_TEST = 0x0c11, TRIANGLES = 0x0004;

type Recorded = [name: string, args: unknown[]];

/** A WebGL 2 context that records every call and answers as a working
 * renderer would: objects for create*, the framebuffer bindings it was
 * given, `status` for every completeness check, and success for
 * compiles and links. */
function recordingGl(status = FRAMEBUFFER_COMPLETE) {
  const calls: Recorded[] = [];
  const textures: unknown[] = [];
  let next = 0;
  const bound = new Map<number, unknown>();
  const answer = (name: string, args: unknown[]): unknown => {
    if (name.startsWith('create')) {
      const object = { id: ++next, kind: name.slice(6) };
      if (name === 'createTexture') textures.push(object);
      return object;
    }
    switch (name) {
      case 'bindFramebuffer': {
        const [target, framebuffer] = args as [number, unknown];
        if (target !== READ_FRAMEBUFFER) bound.set(DRAW_FRAMEBUFFER_BINDING, framebuffer);
        if (target !== DRAW_FRAMEBUFFER) bound.set(READ_FRAMEBUFFER_BINDING, framebuffer);
        return undefined;
      }
      case 'getParameter': return bound.get(args[0] as number) ?? null;
      case 'checkFramebufferStatus': return status;
      case 'getProgramParameter': case 'getShaderParameter': return true;
      case 'getUniformLocation': return `location:${String(args[1])}`;
      case 'isContextLost': return false;
      case 'getError': return 0;
      default: return undefined;
    }
  };
  const gl = new Proxy({}, {
    get: (_, name) => (...given: unknown[]) => {
      // A view is recorded as what it shows now: it may be of memory the
      // renderer uses again, and a uniform's names its part of one.
      const [location, values, from, length] = given;
      const args = String(name).startsWith('uniform') && ArrayBuffer.isView(values)
        ? [location, (values as Int32Array).slice(from as number, (from as number) + (length as number))]
        : given.map(arg => ArrayBuffer.isView(arg) ? (arg as Uint8Array).slice() : arg);
      calls.push([String(name), args]);
      return answer(String(name), args);
    },
  });
  return { gl, calls, textures };
}

function backend(status?: number) {
  const { gl, calls, textures } = recordingGl(status);
  const b = createWebgl2Backend({ gl } as unknown as KgpuWebgl2Context, () => {});
  expect(b.createContext(1)).toBe(0);
  return { b, calls, textures };
}

const named = (calls: Recorded[], name: string) => calls.filter(([n]) => n === name).map(([, args]) => args);
const index = (calls: Recorded[], name: string, from = 0) => calls.findIndex(([n], i) => i >= from && n === name);
const lastIndex = (calls: Recorded[], name: string) => calls.map(([n]) => n).lastIndexOf(name);

describe('kgpu WebGL 2 backend: depth-stencil texels', () => {
  it('draws_depth_then_each_stencil_bit_into_an_array_layer', () => {
    const { b, calls, textures } = backend();
    expect(b.createTexture(1, 5, TEXTURE_2D_ARRAY)).toBe(0);
    expect(b.textureParam(1, 5, TEXTURE_BASE_LEVEL, 1)).toBe(0);
    expect(b.textureParam(1, 5, TEXTURE_MAX_LEVEL, 4)).toBe(0);
    const texture = textures.at(-1);
    calls.length = 0;
    const depth = Float32Array.of(0.25, 1), stencil = Uint8Array.of(5, 0x80);
    expect(b.depthStencilSubImage(1, 5, TEXTURE_2D_ARRAY, 2, 3, 4, 1, 2, 1, depth, stencil)).toBe(0);
    // The depths and stencil indices as R32F and R8UI scratch textures.
    expect(named(calls, 'texImage2D')).toEqual([
      [TEXTURE_2D, 0, R32F, 2, 1, 0, RED, FLOAT, depth],
      [TEXTURE_2D, 0, R8UI, 2, 1, 0, RED_INTEGER, UNSIGNED_BYTE, stencil],
    ]);
    // Layer 1 of level 2, its texture's level range narrowed to it for the
    // draw, then given back what the executor set.
    const destination = named(calls, 'framebufferTextureLayer')[0]!;
    expect(destination).toEqual([FRAMEBUFFER, DEPTH_STENCIL_ATTACHMENT, expect.anything(), 2, 1]);
    expect(destination[2]).toBe(texture);
    const levels = calls.filter(([n, a]) => n === 'texParameteri'
      && (a[1] === TEXTURE_BASE_LEVEL || a[1] === TEXTURE_MAX_LEVEL)).map(([, a]) => a);
    expect(levels).toEqual([
      [TEXTURE_2D_ARRAY, TEXTURE_BASE_LEVEL, 2], [TEXTURE_2D_ARRAY, TEXTURE_MAX_LEVEL, 2],
      [TEXTURE_2D_ARRAY, TEXTURE_BASE_LEVEL, 1], [TEXTURE_2D_ARRAY, TEXTURE_MAX_LEVEL, 4],
    ]);
    const attach = index(calls, 'framebufferTextureLayer');
    expect(index(calls, 'texParameteri')).toBeLessThan(attach);
    // Only the rectangle: the viewport and the scissor box.
    expect(named(calls, 'viewport')).toEqual([[3, 4, 2, 1]]);
    expect(named(calls, 'scissor')).toEqual([[3, 4, 2, 1]]);
    expect(calls).toContainEqual(['enable', [SCISSOR_TEST]]);
    expect(named(calls, 'uniform2iv')).toEqual([['location:uOrigin', Int32Array.of(3, 4)]]);
    // One draw of the depths through the depth test with ALWAYS, then one
    // per stencil bit through that bit's writemask, after a clear of the
    // rectangle's stencil to 0.
    const draws = calls.flatMap(([n], i) => n === 'drawArrays' ? [i] : []);
    expect(draws).toHaveLength(9);
    expect(named(calls, 'drawArrays')).toEqual(Array(9).fill([TRIANGLES, 0, 3]));
    const bits = named(calls, 'uniform1iv').filter(([location]) => location === 'location:uBit')
      .map(([, v]) => (v as Int32Array)[0]);
    expect(bits).toEqual([-1, 0, 1, 2, 3, 4, 5, 6, 7]);
    const beforeDepth = calls.slice(0, draws[0]);
    expect(beforeDepth).toContainEqual(['enable', [DEPTH_TEST]]);
    expect(beforeDepth).toContainEqual(['depthFunc', [ALWAYS]]);
    expect(beforeDepth).toContainEqual(['depthMask', [true]]);
    expect(beforeDepth).toContainEqual(['disable', [STENCIL_TEST]]);
    const clear = index(calls, 'clearBufferiv');
    expect(calls[clear]).toEqual(['clearBufferiv', [STENCIL, 0, new Int32Array(4)]]);
    expect(clear).toBeGreaterThan(draws[0]!);
    expect(clear).toBeLessThan(draws[1]!);
    const beforeStencil = calls.slice(draws[0]!, draws[1]);
    expect(beforeStencil).toContainEqual(['disable', [DEPTH_TEST]]);
    expect(beforeStencil).toContainEqual(['depthMask', [false]]);
    expect(beforeStencil).toContainEqual(['enable', [STENCIL_TEST]]);
    expect(beforeStencil).toContainEqual(['stencilFuncSeparate', [FRONT_AND_BACK, ALWAYS, 0xff, 0xff]]);
    expect(beforeStencil).toContainEqual(['stencilOpSeparate', [FRONT_AND_BACK, KEEP, KEEP, REPLACE]]);
    expect(named(calls, 'stencilMask')).toEqual([[0xff], [1], [2], [4], [8], [16], [32], [64], [128]]);
    // Everything is unbound after the last draw, the scratch textures go,
    // and the image is detached.
    const after = calls.slice(draws[8]!);
    expect(after).toContainEqual(['useProgram', [null]]);
    expect(after).toContainEqual(['bindVertexArray', [null]]);
    expect(after).toContainEqual(
      ['framebufferTexture2D', [FRAMEBUFFER, DEPTH_STENCIL_ATTACHMENT, TEXTURE_2D, null, 0]]);
    expect(named(calls, 'deleteTexture')).toHaveLength(2);
    expect(lastIndex(calls, 'deleteTexture')).toBeGreaterThan(draws[8]!);
    const binds = named(calls, 'bindFramebuffer');
    expect(binds.at(-1)![1]).not.toBe(named(calls, 'framebufferTextureLayer')[0]);
    expect(binds.at(-1)![1]).not.toBe(binds[0]![1]);
  });

  it('attaches_a_2d_image_or_cube_face_by_its_face', () => {
    for (const [target, face] of [[TEXTURE_2D, TEXTURE_2D], [TEXTURE_CUBE_MAP, CUBE_NEGATIVE_Y]] as const) {
      const { b, calls } = backend();
      expect(b.createTexture(1, 5, target)).toBe(0);
      calls.length = 0;
      expect(b.depthStencilSubImage(1, 5, face, 0, 0, 0, 0, 1, 1, Float32Array.of(0.5), Uint8Array.of(1))).toBe(0);
      expect(named(calls, 'framebufferTexture2D')[0]).toEqual(
        [FRAMEBUFFER, DEPTH_STENCIL_ATTACHMENT, face, expect.anything(), 0]);
      expect(named(calls, 'framebufferTextureLayer')).toEqual([]);
      // The texture object's own initial level range afterwards.
      const levels = named(calls, 'texParameteri')
        .filter(([, p]) => p === TEXTURE_BASE_LEVEL || p === TEXTURE_MAX_LEVEL);
      expect(levels.slice(2)).toEqual([[target, TEXTURE_BASE_LEVEL, 0], [target, TEXTURE_MAX_LEVEL, 1000]]);
    }
  });

  it('writes_nothing_into_an_image_it_cannot_attach', () => {
    const { b, calls } = backend(0x8cd6);
    expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    calls.length = 0;
    const ENOTSUP = 95;
    expect(b.depthStencilSubImage(1, 5, TEXTURE_2D, 1, 0, 0, 0, 1, 1, Float32Array.of(0), Uint8Array.of(0)))
      .toBe(-ENOTSUP);
    expect(named(calls, 'drawArrays')).toEqual([]);
    expect(named(calls, 'clearBufferiv')).toEqual([]);
    // The level range is given back all the same.
    expect(named(calls, 'texParameteri').filter(([, p]) => p === TEXTURE_BASE_LEVEL).at(-1))
      .toEqual([TEXTURE_2D, TEXTURE_BASE_LEVEL, 0]);
  });

  it('refuses_a_texture_it_does_not_hold_or_mismatched_planes', () => {
    const { b } = backend();
    const ENOENT = 2, EINVAL = 22;
    expect(b.depthStencilSubImage(1, 9, TEXTURE_2D, 0, 0, 0, 0, 1, 1, Float32Array.of(0), Uint8Array.of(0)))
      .toBe(-ENOENT);
    expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(b.depthStencilSubImage(1, 5, TEXTURE_2D, 0, 0, 0, 0, 2, 1, Float32Array.of(0), Uint8Array.of(0, 0)))
      .toBe(-EINVAL);
  });

  it('leaves_the_fixed_function_state_for_the_next_draw_to_apply', () => {
    // A context's draw applies its fixed-function state only when it
    // differs from what GL holds; the pass changed it behind that cache,
    // so the next draw applies all of it again.
    const { b, calls } = backend();
    expect(b.createSurface(1, 1, 4, 4, 24, 8, false)).toBe(0);
    b.bindSurface(1, 1);
    b.viewport(1, 0, 0, 4, 4);
    expect(b.createProgram(1, 1, 'vertex', 'fragment', [], [])).toBe(0);
    b.useProgram(1, 1);
    b.drawState(1, INITIAL_DRAW_STATE);
    expect(b.draw(1, TRIANGLES, 0, 3)).toBe(0);
    calls.length = 0;
    expect(b.draw(1, TRIANGLES, 0, 3)).toBe(0);
    expect(named(calls, 'viewport')).toEqual([]);
    expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(b.depthStencilSubImage(1, 5, TEXTURE_2D, 0, 0, 0, 0, 1, 1, Float32Array.of(0), Uint8Array.of(0))).toBe(0);
    calls.length = 0;
    expect(b.draw(1, TRIANGLES, 0, 3)).toBe(0);
    expect(named(calls, 'viewport')).toEqual([[0, 0, 4, 4]]);
    expect(named(calls, 'depthFunc')).toHaveLength(1);
    expect(named(calls, 'stencilMask')).toHaveLength(1);
  });
});
