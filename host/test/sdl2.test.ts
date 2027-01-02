/**
 * Node has no WebGL 2 of its own (D-37), so a Node kgpu display computer
 * without an embedder's renderer factory has no renderer. Exercise the SDL
 * playground's clean refusal at EGL admission there: the package's grouped
 * output (Rust GPU slice 6 Task 2a, ruling H1), launched as the app
 * launches it, initializes SDL, then kandelo-gl's eglInitialize finds no
 * renderer (kgpu answers -ENODEV) and SDL fails window creation before
 * the editor starts. A headless fake cannot validate the editor, shaders
 * or rendered audio; host/test/kgpu-demos.test.ts runs the playground to
 * its first frame over the WebGL 2 double, kandelo-sdl2.spec.ts renders it
 * in browsers, and sdl2-editor-unit.test.ts keeps the native editor-logic
 * checks.
 */
import { expect, it } from "vitest";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive } from "../../images/vfs/scripts/vfs-image-helpers";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { resolveBinary } from "../src/shared/binary-resolver";
import { sharedMemoryProgramPath } from "../src/program/shared-memory-program";
import { extractZipEntry, parseZipCentralDirectory } from "../../images/vfs/lib/zip";
import { DISPLAY_GROUP, TEST_MEMORY_GROUPS } from "./support/memory-group";
import { evdevRangeRecord } from "../src/input/host-input";

it("SDL2 playground reports the Node renderer boundary before editor startup", async () => {
  const ordinary = new Uint8Array(readFileSync(resolveBinary("programs/sdl2-demo/sdl2.wasm")));
  const archive = new Uint8Array(readFileSync(resolveBinary("programs/sdl2-demo/sdl2-shared.zip")));
  const [entry] = parseZipCentralDirectory(archive);
  const fs = KandeloImageFs.create();
  let rootfsImage: Uint8Array;
  try {
    for (const path of ["/tmp", "/usr", "/usr/bin"]) fs.mkdir(path, path === "/tmp" ? 0o1777 : 0o755);
    fs.writeFile("/usr/bin/sdl2", ordinary, 0o755);
    const variant = sharedMemoryProgramPath(createHash("sha256").update(ordinary).digest("hex"));
    ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf("/")));
    fs.writeFile(variant, extractZipEntry(archive, entry!), 0o755);
    rootfsImage = await fs.saveImage();
  } finally { fs.reset(); }

  let stdout = "", stderr = "";
  const diagnostics: string[] = [];
  const host = new NodeComputer({
    maxProgramMemoryBytes: 1024 * 1024 * 1024,
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: diagnostic => diagnostics.push(diagnostic.message),
  }, {
    kernelMaxPages: 1024,
    memoryGroups: TEST_MEMORY_GROUPS,
  });
  try {
    await host.start({
      from: rootfsImage,
      kernel: Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer,
    });
    internals(host).reportInput(evdevRangeRecord(1280, 720));
    const { exit } = await internals(host).spawn("/usr/bin/sdl2", ["sdl2"], { memoryGroup: DISPLAY_GROUP });
    const code = await exit;
    expect(code, `${stdout}\n${stderr}`).toBe(1);
    expect(stdout).toContain("sdl2: SDL_Init OK");
    // One diagnostic from the driver naming the boundary (ruling H2),
    // then SDL's own failure.
    expect(stderr).toContain("kandelo-gl: eglInitialize: this computer has no GPU renderer (ENODEV)\n");
    expect(stderr.match(/^kandelo-gl: /gm)).toHaveLength(1);
    expect(stderr).toContain("FAIL: SDL_CreateWindow: Can't load EGL/GL library on window creation.\n");
    expect(stdout).not.toContain("sdl2: editor loaded");
    expect(stdout).not.toContain("sdl2: OK frames=");
    // No renderer: no GPU worker was ever started.
    expect(await internals(host).getGpuStatus()).toMatchObject({ workersStarted: 0 });
    expect(diagnostics).toEqual([]);
  } finally { await host.destroy(); }
  // The first launch after a rebuild compiles the kernel and the 2 MiB
  // grouped program cold, which took over 60 s twice under load.
}, 180_000);
