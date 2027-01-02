import { describe, expect, it } from "vitest";
import { ffmpegProgram, fixture, run } from "./ffmpeg-support";

// ffplay video run ordinary (not in a memory group) on the Node host: ffplay
// links kandelo-gl, whose GPU serves only the memory group that has it, so EGL
// refuses before SDL creates a window. ffplay reports it and exits as
// upstream does, with status 0. Documented in docs/browser-support.md ("SDL
// rendering needs the kgpu GPU, which only a display computer provides").
// SDL2 tries its Wayland video backend first; with no compositor on the
// Node host, libwayland-client reports the missing XDG_RUNTIME_DIR and SDL
// falls back to KMSDRM.

const ffmpeg = ffmpegProgram("ffmpeg");
const ffplay = ffmpegProgram("ffplay");
const clip = fixture("fixture.mp4");

describe.skipIf(!ffmpeg || !ffplay)("ffmpeg devices and ffplay (Node host)", () => {
  it("lists the fbdev and oss devices it was built with", async () => {
    const r = await run(ffmpeg!, ["ffmpeg", "-hide_banner", "-devices"]);
    expect(r.exitCode, r.stderr).toBe(0);
    expect(r.stdout).toMatch(/^\s*D?E\s+fbdev\b/m);
    expect(r.stdout).toMatch(/^\s*D?E\s+oss\b/m);
  });

  it("plays audio to /dev/dsp through FFmpeg's OSS output", async () => {
    const r = await run(ffmpeg!, ["ffmpeg", "-nostdin", "-v", "error", "-i", clip,
      "-map", "0:a", "-f", "oss", "/dev/dsp"], { timeout: 60_000 });
    expect(r.exitCode, r.stderr).toBe(0);
  }, 90_000);

  it("writes video frames to /dev/fb0 through FFmpeg's fbdev output", async () => {
    const r = await run(ffmpeg!, ["ffmpeg", "-nostdin", "-v", "error", "-i", clip,
      "-map", "0:v", "-pix_fmt", "bgra", "-f", "fbdev", "/dev/fb0"], { timeout: 60_000 });
    expect(r.exitCode, r.stderr).toBe(0);
  }, 90_000);

  it("ffplay plays the soundtrack with -nodisp", async () => {
    const r = await run(ffplay!, ["ffplay", "-v", "error", "-nodisp", "-autoexit", clip],
      { timeout: 60_000, env: ["SDL_AUDIODRIVER=dsp"] });
    expect(r.exitCode, r.stderr).toBe(0);
  }, 90_000);

  it("ffplay video on Node follows the documented boundary", async () => {
    const r = await run(ffplay!, ["ffplay", "-v", "error", "-autoexit", clip],
      { timeout: 60_000, env: ["SDL_AUDIODRIVER=dsp"] });
    expect(r.exitCode, r.stderr).toBe(0);
    expect(r.stderr).toContain("error: XDG_RUNTIME_DIR is invalid or not set in the environment.\n");
    expect(r.stderr).toContain("kandelo-gl: eglInitialize: the GPU serves only programs in the memory group that has it");
    // One driver diagnostic, as love-audio.test.ts pins for LÖVE.
    expect(r.stderr.match(/^kandelo-gl: /gm)).toHaveLength(1);
    expect(r.stderr).toContain("Failed to create window: Can't load EGL/GL library on window creation.");
  }, 90_000);
});
