import { test, expect } from "vitest";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { NodeComputer } from "../src/owner/node/computer";
import { resolveBinary } from "../src/shared/binary-resolver";
import { extractZipEntry, parseZipCentralDirectory } from "../../images/vfs/lib/zip";
import { makeHostScratchTempRoot } from "./centralized-test-helper";

test("LÖVE headless audio API plays in real time on Node", async () => {
  const root = makeHostScratchTempRoot("love-audio-");
  let stdout = "", stderr = "";
  const diagnostics: string[] = [];
  const host = new NodeComputer({
    onStdout: (_, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_, bytes) => { stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: diagnostic => diagnostics.push(diagnostic.message),
  });
  try {
    // Stage only the packaged fixture and its WAV/Vorbis inputs. This is the
    // same Lua consumer used in browsers, not a replacement audio backend.
    const inputs = /^share\/love\/examples\/(audio-check\/[^/]+|sounds\/score\.wav|bytepath\/resources\/sounds\/keystroke_1\.ogg)$/;
    const archive = readFileSync(resolveBinary("programs/love/share/love-examples.zip"));
    for (const entry of parseZipCentralDirectory(archive)) {
      if (!inputs.test(entry.fileName)) continue;
      const path = join(root, entry.fileName);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, extractZipEntry(archive, entry));
    }
    await host.start({ from: "host" });
    const bytes = readFileSync(resolveBinary("programs/love/love.wasm"));
    const code = await (await host.spawn(
      bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
      ["love", join(root, "share/love/examples/audio-check")],
      { env: ["SDL_AUDIODRIVER=dsp"] },
    )).exit;
    expect(code, `${stdout}\n${stderr}`).toBe(0);
    expect(stdout).toContain("love: audio API checks passed");
    expect(stderr).toContain("graphics and window modules disabled by conf.lua");
    expect(stderr).toContain("love: audio output via SDL2/dsp on /dev/dsp");
    expect(diagnostics).toEqual([]);
  } finally {
    await host.destroy();
    rmSync(root, { recursive: true, force: true });
  }
}, 60_000);


test("LÖVE reports an unavailable graphics context without trapping", async () => {
  const root = makeHostScratchTempRoot("love-no-graphics-");
  writeFileSync(join(root, "main.lua"), 'error("main must not run without graphics")');
  let stderr = "";
  const diagnostics: string[] = [];
  const host = new NodeComputer({
    onStderr: (_, bytes) => { stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: diagnostic => diagnostics.push(diagnostic.message),
  });
  try {
    await host.start({ from: "host" });
    const bytes = readFileSync(resolveBinary("programs/love/love.wasm"));
    const code = await (await host.spawn(
      bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
      ["love", root],
    )).exit;
    expect(code, stderr).toBe(1);
    // LÖVE links kandelo-gl (slice 7 Task 7), whose GPU serves only
    // memory-group programs (ruling H2): this ordinary launch fails at EGL
    // initialization before LÖVE can create a window. The driver names the
    // boundary once, and the consumer's failure stays visible.
    expect(stderr).toContain("kandelo-gl: eglInitialize: the GPU serves only programs in the memory group that has it");
    expect(stderr.match(/^kandelo-gl: /gm)).toHaveLength(1);
    expect(stderr).toContain("love: SDL2 EGL window failed:");
    expect(stderr).not.toContain("main must not run");
    expect(diagnostics).toEqual([]);
  } finally {
    await host.destroy();
    rmSync(root, { recursive: true, force: true });
  }
}, 30_000);
