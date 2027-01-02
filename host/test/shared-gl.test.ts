/**
 * Kandelo's GL driver as a shared library (packages/registry/kandelo-gl): a
 * program and a library that both call EGL and GLES use one driver.
 * apps/browser-demos/test/shared-gl.spec.ts runs the same programs on each
 * browser's own WebGL 2.
 *
 * WHY TypeScript: the test drives the Node host's own API.
 */
import { rmSync } from "node:fs";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { DISPLAY_GROUP, TEST_MEMORY_GROUPS } from "./support/memory-group";
import { buildSharedGlFixture, SHARED_GL_PROGRAM, sharedGlOutput, type SharedGlFixture } from "./support/shared-gl-fixture";
import { SharedLibraryComputer } from "./support/shared-library-computer";

describe("the shared GL driver", () => {
  let fixture: SharedGlFixture;
  let computer: SharedLibraryComputer | undefined;
  beforeAll(() => { fixture = buildSharedGlFixture(); }, 600_000);
  afterAll(() => { if (fixture) rmSync(fixture.directory, { recursive: true, force: true }); });
  afterEach(async () => { await computer?.destroy(); computer = undefined; });

  // `mixed` is a program that has the driver linked in and uses a library
  // that needs the shared one: the program's driver serves both. `plugin`
  // opens and closes the library and forks between the two.
  it.each([["shared", 2], ["static", 0], ["mixed", 2], ["plugin", 2]] as const)(
    "serves a %s program and its library, across fork and threads", { timeout: 120_000 },
    async (variant, compiles) => {
      computer = await SharedLibraryComputer.boot(fixture.files(variant), {
        memoryGroups: TEST_MEMORY_GROUPS,
        kgpuWebGL2Factory: new URL("./support/kgpu-webgl2-double.ts", import.meta.url).href,
      });
      for (let run = 0; run < 2; run++) {
        const result = await computer.run(SHARED_GL_PROGRAM, ["shared-gl"], [], DISPLAY_GROUP);
        expect(result, JSON.stringify([result, computer.diagnostics])).toEqual({
          exitCode: 0, stderr: "",
          stdout: sharedGlOutput(variant, false),
        });
      }
      // Two programs and their forked children compiled each library once.
      if (compiles) expect(await computer.libraries()).toEqual({ compiles, live: compiles });
      expect(computer.diagnostics).toEqual([]);
    });
});
