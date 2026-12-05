import { expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { loggingGraphicsGl, allocatedTexture } from "./support/logging-graphics-gl";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

it.each(["wasm32", "wasm64"] as const)("passes live GBM native window sizes through the %s SDK's ordinary EGL path", async arch => {
  const { programPath, cleanup } = compileSdkFixture(
    new URL("./fixtures/gbm-native-window.c", import.meta.url),
    ["-lEGL", "-lGLESv2", "-lgbm", "-ldrm"], { arch },
  );
  try {
    const { gl, calls } = loggingGraphicsGl();
    const result = await runCentralizedProgram({
      // Old-stack EGL stays on an ordinary machine, also under
      // KANDELO_TEST_KGPU_DISPLAY=1: a kgpu display machine refuses it
      // (Rust GPU slice 6 ruling H10; dri-kms-gl-attach-ordering pins that).
      programPath, argv: ["gbm-native-window"], useDefaultRootfs: false, kgpuDisplay: false,
      onKernelReady(kernel, pid) {
        kernel.gl.attachCanvas(pid, { getContext: () => gl } as unknown as OffscreenCanvas);
      },
    });
    expect(result.exitCode, result.stdout + result.stderr).toBe(0);
    expect(result.stdout).toContain("EGL handoff, retirement: ok");
    expect(allocatedTexture(calls, 800, 600)).toBeInstanceOf(Object);
  } finally { cleanup(); }
}, 30_000);
