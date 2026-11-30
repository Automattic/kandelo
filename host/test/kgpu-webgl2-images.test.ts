// The WebGL 2 backend's shared storage for EGLImages of GL objects (stream
// version 19, slice 5 Task 12), over the WebGL 2 double with its texture
// and renderbuffer calls counted. No executor: each case calls the backend
// as the executor's planned commands would. WebGL ignores a second
// deleteTexture or deleteRenderbuffer of an object, so only a count can
// show one (Task 12 review I3).
import { describe, expect, it } from 'vitest';
import { createWebgl2Backend, type KgpuWebgl2Context } from '../src/kgpu/webgl2-backend';
import { createWebGL2Context } from './support/kgpu-webgl2-double';

const TEXTURE_2D = 0x0de1, RGBA = 0x1908, UNSIGNED_BYTE = 0x1401, RGBA4 = 0x8056, DEPTH_COMPONENT16 = 0x81a5;
const TEXTURE_MAX_LOD = 0x813b;
/** `ImageCreate`'s kinds (`kgpu_stream::img`). */
const TEXTURE = 1, RENDERBUFFER = 2;

/** A backend over a double whose texture and renderbuffer objects are
 * counted: each created object, and how often each was deleted. */
function counted() {
  const double = createWebGL2Context() as unknown as KgpuWebgl2Context;
  const gl = double.gl as unknown as Record<string, (...args: unknown[]) => unknown>;
  const created: unknown[] = [];
  const deletes = new Map<unknown, number>();
  for (const [make, drop] of [['createTexture', 'deleteTexture'], ['createRenderbuffer', 'deleteRenderbuffer']] as const) {
    const create = gl[make]!.bind(gl), destroy = gl[drop]!.bind(gl);
    gl[make] = () => { const object = create(); created.push(object); return object; };
    gl[drop] = (object: unknown) => { if (object) deletes.set(object, (deletes.get(object) ?? 0) + 1); destroy(object); };
  }
  const backend = createWebgl2Backend(double, () => {});
  /** The objects `step` creates; it must succeed. */
  const during = (step: () => number | void): unknown[] => {
    const before = created.length;
    expect(step() ?? 0).toBe(0);
    return created.slice(before);
  };
  return { backend, gl, created, deleted: (object: unknown) => deletes.get(object) ?? 0, during };
}

/** Texture `name` of `context`, 2D, with a 4x4 RGBA level 0: its object. */
function texture4(t: ReturnType<typeof counted>, context: number, name: number): unknown {
  const [object] = t.during(() => t.backend.createTexture(context, name, TEXTURE_2D));
  expect(t.backend.textureImage(context, name, TEXTURE_2D, 0, RGBA, 4, 4, RGBA, UNSIGNED_BYTE, null)).toBe(0);
  return object;
}

describe('kgpu WebGL 2 backend: EGLImage storage', () => {
  it('a_renderbuffer_whose_storage_moved_lets_go_of_its_own_object', () => {
    // Task 12 review M4: a color renderbuffer's image moves its pixels into
    // a texture, and its original object goes at once. A renderbuffer that
    // becomes a sibling lets go of its own object; a depth source that
    // does drops its reference to the shared object, so the image's last
    // holder deletes it while the renderbuffer name still exists.
    const t = counted(), b = t.backend;
    b.createContext(1); b.createContext(2);
    const [r5] = t.during(() => b.createRenderbuffer(1, 5));
    expect(b.renderbufferStorage(1, 5, RGBA4, 4, 4)).toBe(0);
    const [moved] = t.during(() => b.imageCreate(1, 102, RENDERBUFFER, 5, 0, 0, 4, 4, RGBA4, 0));
    expect(t.deleted(r5)).toBe(1);
    expect(t.deleted(moved)).toBe(0);
    // Re-specified, it has a fresh object of its own again.
    expect(t.during(() => b.renderbufferStorage(1, 5, RGBA4, 8, 8))).toHaveLength(1);
    expect(t.deleted(moved)).toBe(0);
    const [r7] = t.during(() => b.createRenderbuffer(1, 7));
    expect(b.renderbufferStorage(1, 7, DEPTH_COMPONENT16, 4, 4)).toBe(0);
    expect(b.imageCreate(1, 103, RENDERBUFFER, 7, 0, 0, 4, 4, DEPTH_COMPONENT16, 0)).toBe(0);
    const [r8] = t.during(() => b.createRenderbuffer(2, 8));
    expect(b.renderbufferFromImage(2, 8, 103)).toBe(0);
    expect(t.deleted(r8)).toBe(1);
    expect(b.boCreate(50, 4, 4, false)).toBe(0);
    expect(b.renderbufferFromBo(1, 7, 50)).toBe(0);
    b.imageDestroy(103);
    expect(t.deleted(r7)).toBe(0);
    b.destroyRenderbuffer(2, 8);
    expect(t.deleted(r7)).toBe(1);
    b.imageDestroy(102);
    b.destroyContext(1); b.destroyContext(2); b.boDestroy(50);
    for (const object of t.created) expect(t.deleted(object)).toBe(1);
  });

  it('a_texture_sibling_samples_level_0_alone', () => {
    // Task 12 review M2: the image's storage may be a texture with other
    // levels (its source's mipmaps); a texture sibling's sampler clamps
    // the level of detail to 0, so a mipmapping filter never reaches them.
    const t = counted(), b = t.backend;
    const gl = t.gl;
    const lods: [unknown, number, number][] = [];
    const set = gl.samplerParameterf!.bind(gl);
    gl.samplerParameterf = (sampler: unknown, pname: unknown, value: unknown) => {
      lods.push([sampler, pname as number, value as number]);
      set(sampler, pname, value);
    };
    b.createContext(1);
    texture4(t, 1, 3);
    expect(b.imageCreate(1, 100, TEXTURE, 3, TEXTURE_2D, 0, 4, 4, RGBA, UNSIGNED_BYTE)).toBe(0);
    expect(b.createTexture(1, 9, TEXTURE_2D)).toBe(0);
    expect(b.textureFromImage(1, 9, 100)).toBe(0);
    expect(lods).toHaveLength(1);
    expect(lods[0]!.slice(1)).toEqual([TEXTURE_MAX_LOD, 0]);
    expect((lods[0]![0] as { params: Map<number, number> }).params.get(TEXTURE_MAX_LOD)).toBe(0);
  });
});
