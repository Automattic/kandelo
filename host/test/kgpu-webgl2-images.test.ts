// The WebGL 2 backend's shared storage for EGLImages of GL objects (stream
// version 19, slice 5 Task 12), over the WebGL 2 double with its texture
// and renderbuffer calls counted. No executor: each case calls the backend
// as the executor's planned commands would. WebGL ignores a second
// deleteTexture or deleteRenderbuffer of an object, so only a count can
// show one (Task 12 review I3).
import { describe, expect, it } from 'vitest';
import { createWebgl2Backend, type KgpuWebgl2Context } from '../src/kgpu/webgl2-backend';
import { SIZED_PAIRS, createWebGL2Context } from './support/kgpu-webgl2-double';

const TEXTURE_2D = 0x0de1, RGBA = 0x1908, UNSIGNED_BYTE = 0x1401, RGBA4 = 0x8056, DEPTH_COMPONENT16 = 0x81a5;
/** WebGL 2's half-float spelling: the sized format and its type. */
const RGBA16F = 0x881a, HALF_FLOAT = 0x140b;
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

  it('a_level_kept_by_draw_leaves_the_old_storage_its_level_range', () => {
    // A luminance level is kept by a draw that samples that level alone:
    // the old storage's base and maximum levels are set to it for the draw
    // and then to what the source's texture object held, which its
    // siblings still sample. The draw's sampler binding goes through the
    // binding cache, so the next draw binds the unit's own again.
    const t = counted(), b = t.backend, gl = t.gl;
    const LUMINANCE = 0x1909, BASE_LEVEL = 0x813c, MAX_LEVEL = 0x813d;
    b.createContext(1);
    const [object] = t.during(() => b.createTexture(1, 4, TEXTURE_2D));
    expect(b.textureImage(1, 4, TEXTURE_2D, 0, LUMINANCE, 2, 2, LUMINANCE, UNSIGNED_BYTE, null)).toBe(0);
    expect(b.textureImage(1, 4, TEXTURE_2D, 1, LUMINANCE, 1, 1, LUMINANCE, UNSIGNED_BYTE, null)).toBe(0);
    expect(b.textureParam(1, 4, MAX_LEVEL, 1)).toBe(0);
    expect(b.imageCreate(1, 103, TEXTURE, 4, TEXTURE_2D, 0, 2, 2, LUMINANCE, UNSIGNED_BYTE)).toBe(0);
    expect(b.textureOrphan(1, 4)).toBe(0);
    expect(b.textureKeep(1, 4, TEXTURE_2D, 1, 1, 1, LUMINANCE, LUMINANCE, UNSIGNED_BYTE)).toBe(0);
    const params = (object as { params: Map<number, number> }).params;
    expect([params.get(BASE_LEVEL), params.get(MAX_LEVEL)]).toEqual([0, 1]);
    expect(gl.getError!()).toBe(0);
    b.releaseBindings();
    b.imageDestroy(103);
  });

  it('half_float_images_move_and_keep_by_blit', () => {
    // Stream version 23: an RGBA16F renderbuffer's image moves into an
    // RGBA16F texture, and a half-float source's kept level is given its
    // sized format, each copied by one float-to-float blit (not the
    // luminance draw), with its value intact.
    const t = counted(), b = t.backend, gl = t.gl;
    expect(b.extension('EXT_color_buffer_float')).toBe(true);
    const blits: unknown[] = [];
    const blit = gl.blitFramebuffer!.bind(gl);
    gl.blitFramebuffer = (...args: unknown[]) => { blits.push(args); return blit(...args); };
    const images: number[][] = [];
    const image = gl.texImage2D!.bind(gl);
    gl.texImage2D = (...args: unknown[]) => { images.push(args.slice(2, 8) as number[]); return image(...args); };
    b.createContext(1);
    expect(b.createRenderbuffer(1, 5)).toBe(0);
    expect(b.renderbufferStorage(1, 5, RGBA16F, 4, 4)).toBe(0);
    expect(b.imageCreate(1, 102, RENDERBUFFER, 5, 0, 0, 4, 4, RGBA16F, 0)).toBe(0);
    expect(images.at(-1)).toEqual([RGBA16F, 4, 4, 0, RGBA, HALF_FLOAT]);
    expect(blits).toHaveLength(1);
    expect(b.createTexture(1, 4, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 4, TEXTURE_2D, 0, RGBA16F, 2, 2, RGBA, HALF_FLOAT, null)).toBe(0);
    expect(b.imageCreate(1, 103, TEXTURE, 4, TEXTURE_2D, 0, 2, 2, RGBA, HALF_FLOAT)).toBe(0);
    expect(b.textureOrphan(1, 4)).toBe(0);
    expect(b.textureKeep(1, 4, TEXTURE_2D, 0, 2, 2, RGBA16F, RGBA, HALF_FLOAT)).toBe(0);
    expect(images.at(-1)).toEqual([RGBA16F, 2, 2, 0, RGBA, HALF_FLOAT]);
    expect(blits).toHaveLength(2);
    expect(gl.getError!()).toBe(0);
    b.releaseBindings();
  });

  it('each_shared_object_is_deleted_exactly_once', () => {
    // Task 12 review I3: the image, its source and each sibling hold the
    // shared WebGL object; whichever lets go last deletes it, once, across
    // every way a holder goes.
    const t = counted(), b = t.backend;
    b.createContext(1); b.createContext(2);
    // Source deleted, image destroyed, one sibling orphaned, the last
    // sibling destroyed.
    const t3 = texture4(t, 1, 3);
    expect(b.imageCreate(1, 100, TEXTURE, 3, TEXTURE_2D, 0, 4, 4, RGBA, UNSIGNED_BYTE)).toBe(0);
    const [own9] = t.during(() => b.createTexture(2, 9, TEXTURE_2D));
    expect(b.textureFromImage(2, 9, 100)).toBe(0);
    expect(t.deleted(own9)).toBe(1);
    expect(b.createTexture(2, 10, TEXTURE_2D)).toBe(0);
    expect(b.textureFromImage(2, 10, 100)).toBe(0);
    b.destroyTexture(1, 3);
    b.imageDestroy(100);
    const [fresh9] = t.during(() => b.textureImage(2, 9, TEXTURE_2D, 0, RGBA, 4, 4, RGBA, UNSIGNED_BYTE, null));
    expect(fresh9).toBeDefined();
    expect(t.deleted(t3)).toBe(0);
    b.destroyTexture(2, 10);
    expect(t.deleted(t3)).toBe(1);
    // A source orphaned with a level kept: its old storage stays with the
    // image and the sibling until the run ends and both let go.
    const t4 = texture4(t, 1, 4);
    expect(b.textureImage(1, 4, TEXTURE_2D, 1, RGBA, 2, 2, RGBA, UNSIGNED_BYTE, null)).toBe(0);
    expect(b.imageCreate(1, 101, TEXTURE, 4, TEXTURE_2D, 0, 4, 4, RGBA, UNSIGNED_BYTE)).toBe(0);
    expect(b.createTexture(2, 11, TEXTURE_2D)).toBe(0);
    expect(b.textureFromImage(2, 11, 101)).toBe(0);
    const [fresh4] = t.during(() => b.textureOrphan(1, 4));
    expect(b.textureKeep(1, 4, TEXTURE_2D, 1, 2, 2, RGBA, RGBA, UNSIGNED_BYTE)).toBe(0);
    b.releaseBindings();
    b.imageDestroy(101);
    expect(t.deleted(t4)).toBe(0);
    b.destroyTexture(2, 11);
    expect(t.deleted(t4)).toBe(1);
    expect(t.deleted(fresh4)).toBe(0);
    // A color renderbuffer's image: moved into a texture that the image,
    // the renderbuffer and a sibling in the other context share.
    expect(b.createRenderbuffer(1, 5)).toBe(0);
    expect(b.renderbufferStorage(1, 5, RGBA4, 4, 4)).toBe(0);
    const [moved] = t.during(() => b.imageCreate(1, 102, RENDERBUFFER, 5, 0, 0, 4, 4, RGBA4, 0));
    expect(b.createTexture(2, 12, TEXTURE_2D)).toBe(0);
    expect(b.textureFromImage(2, 12, 102)).toBe(0);
    b.imageDestroy(102);
    b.destroyRenderbuffer(1, 5);
    expect(t.deleted(moved)).toBe(0);
    // Context destroyed: a source and a sibling in another context.
    const t20 = texture4(t, 1, 20);
    expect(b.imageCreate(1, 104, TEXTURE, 20, TEXTURE_2D, 0, 4, 4, RGBA, UNSIGNED_BYTE)).toBe(0);
    expect(b.createTexture(2, 21, TEXTURE_2D)).toBe(0);
    expect(b.textureFromImage(2, 21, 104)).toBe(0);
    b.destroyContext(1);
    b.imageDestroy(104);
    expect(t.deleted(t20)).toBe(0);
    b.destroyContext(2);
    expect(t.deleted(t20)).toBe(1);
    expect(t.deleted(moved)).toBe(1);
    // Every texture and renderbuffer made, once each.
    for (const object of t.created) expect(t.deleted(object)).toBe(1);
  });
});

describe('kgpu WebGL 2 backend: OpenGL ES 3.0 sized images', () => {
  it('every_table_3_2_row_uploads_in_the_view_its_type_needs', () => {
    // The executor hands each TexImage and TexSubImage record to the
    // backend as it is; WebGL 2 refuses data of any array view but its
    // type's, so the backend must pick the view from the type.
    const double = createWebGL2Context() as unknown as KgpuWebgl2Context;
    const gl = double.gl as unknown as { getError(): number };
    const b = createWebgl2Backend(double, () => {});
    expect(b.createContext(1)).toBe(0);
    const FLOAT_32_UNSIGNED_INT_24_8_REV = 0x8dad;
    let name = 10;
    for (const [internalformat, format, type, bpp] of SIZED_PAIRS) {
      const label = `${internalformat.toString(16)}/${format.toString(16)}/${type.toString(16)}`;
      expect(b.createTexture(1, ++name, TEXTURE_2D)).toBe(0);
      if (type === FLOAT_32_UNSIGNED_INT_24_8_REV) {
        // WebGL 2 takes no data of it: the executor refuses such records.
        expect(b.textureImage(1, name, TEXTURE_2D, 0, internalformat, 2, 2, format, type, null)).toBe(0);
        expect(gl.getError(), label).toBe(0);
        continue;
      }
      const pixels = new Uint8Array(4 * bpp).map((_, i) => i);
      expect(b.textureImage(1, name, TEXTURE_2D, 0, internalformat, 2, 2, format, type, pixels)).toBe(0);
      expect(gl.getError(), label).toBe(0);
      expect(b.textureSubImage(1, name, TEXTURE_2D, 0, 1, 1, 1, 1, format, type, pixels.slice(0, bpp))).toBe(0);
      expect(gl.getError(), label).toBe(0);
    }
  });

  // glamor (the X server) draws text through an R8 texture it renders into.
  it('r8_and_rg8_textures_are_color_attachments', () => {
    for (const [internalformat, format, pixel] of [[0x8229, 0x1903, [255, 0, 0, 255]], [0x822b, 0x8227, [255, 51, 0, 255]]] as const) {
      const { backend: b, gl } = counted();
      b.createContext(1);
      expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
      expect(b.textureImage(1, 5, TEXTURE_2D, 0, internalformat, 2, 2, format, UNSIGNED_BYTE, null)).toBe(0);
      expect(b.createFramebuffer(1, 3)).toBe(0);
      expect(b.framebufferAttach(1, 3, 0x8ce0, 0x1702 /* GL_TEXTURE */, 5, TEXTURE_2D, 0)).toBe(0);
      b.bindFramebuffer(1, 3);
      b.clearColor(1, 1, 0.2, 0.6, 0.4);
      expect(b.clear(1, 0x4000)).toBe(0);
      const out = new Uint8Array(4);
      expect(b.readPixels(1, 0, 0, 1, 1, out, UNSIGNED_BYTE)).toBe(0);
      expect(gl.getError!()).toBe(0);
      expect(Array.from(out)).toEqual(pixel);
    }
  });
});
