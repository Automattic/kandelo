/**
 * The backend of a GPU worker with no renderer.
 *
 * WHY it exists: "no renderer" must fail visibly, never render nothing and
 * report success. The kernel already refuses context creation with ENODEV
 * while no renderer is set, so a null worker normally never sees a record;
 * if one does arrive, every context creation answers ENODEV and the executor
 * reports the context lost with that errno.
 */
import { ENODEV, type KgpuBackend, type KgpuFrame } from "./backend.ts";

export function createNullBackend(): KgpuBackend {
  let taken: KgpuFrame | null = null;
  return {
    getError: () => 0,
    releaseBindings: () => {},
    forgetState: () => {},
    createContext: () => -ENODEV,
    destroyContext: () => {},
    // Unreachable: no context can exist.
    createSurface: () => -ENODEV,
    destroySurface: () => {},
    bindSurface: () => {},
    viewport: () => {},
    clearColor: () => {},
    scissor: () => {},
    setEnabled: () => {},
    colorMask: () => {},
    depthMask: () => {},
    stencilMask: () => {},
    clearDepth: () => {},
    clearStencil: () => {},
    clear: () => -ENODEV,
    readPixels: () => -ENODEV,
    createTexture: () => -ENODEV,
    destroyTexture: () => {},
    textureImage: () => -ENODEV,
    textureSubImage: () => -ENODEV,
    textureCopy: () => -ENODEV,
    textureCopySub: () => -ENODEV,
    textureBlitSub: () => -ENODEV,
    textureParam: () => -ENODEV,
    generateMipmap: () => -ENODEV,
    createBuffer: () => -ENODEV,
    destroyBuffer: () => {},
    bufferData: () => -ENODEV,
    bufferSubData: () => -ENODEV,
    seedBuffer: () => -ENODEV,
    readBuffer: () => -ENODEV,
    createProgram: () => -ENODEV,
    destroyProgram: () => {},
    useProgram: () => {},
    uniform: () => 0,
    drawState: () => {},
    textureBind: () => {},
    draw: () => -ENODEV,
    drawIndexed: () => -ENODEV,
    attribPointer: () => -ENODEV,
    attribEnable: () => {},
    attribCurrent: () => {},
    createRenderbuffer: () => -ENODEV,
    destroyRenderbuffer: () => {},
    renderbufferStorage: () => -ENODEV,
    createFramebuffer: () => -ENODEV,
    destroyFramebuffer: () => {},
    framebufferAttach: () => -ENODEV,
    bindFramebuffer: () => {},
    // Not "lost": there was never a renderer, and creation says so (ENODEV).
    isLost: () => false,
    // No renderer, no parameters.
    getParameter: () => NaN,
    extension: () => false,
    // Nothing is ever issued, so every fence has signaled.
    fenceInsert: () => 1,
    fenceStatus: () => 1,
    fenceDelete: () => {},
    // A display machine has BOs without a renderer (slice 5 ruling G13);
    // there is no storage to keep, and nothing ever draws into it.
    boCreate: () => 0,
    boDestroy: () => {},
    // Window surfaces and siblings need contexts, which never exist here.
    surfaceBo: () => -ENODEV,
    surfaceColor: () => -ENODEV,
    zeroBo: () => 0,
    textureFromBo: () => -ENODEV,
    renderbufferFromBo: () => -ENODEV,
    imageCreate: () => -ENODEV,
    imageDestroy: () => {},
    textureFromImage: () => -ENODEV,
    renderbufferFromImage: () => -ENODEV,
    textureOrphan: () => -ENODEV,
    textureKeep: () => -ENODEV,
    // The presenter runs here too (G13, review M1): it draws nothing, but
    // a present is a frame, with no bitmap, so the frame path (skips,
    // relay, sink, acknowledgements) runs on Node as in browsers.
    scanoutUpload: () => 0,
    cursorUpload: () => 0,
    gammaUpload: () => 0,
    present: (frame) => {
      taken = { bitmap: null, width: frame.display[0], height: frame.display[1], mode: frame.mode, viewport: frame.viewport };
      return 1;
    },
    takeFrame: () => {
      const frame = taken;
      taken = null;
      return frame;
    },
  };
}
