// Fast regression replays (Rust GPU slice 7, ruling J8; Task 11). Each
// committed replay (tests/graphics/replays/, recorded by
// scripts/record-kgpu-replays.sh from a program's own spec) runs through a
// fresh executor in a real GPU worker on this engine's WebGL 2, with no
// kernel: the executor (crates/gpu-executor `Replayer`) feeds every record
// in order, checks each answers the completions recorded and that each
// recorded frame is drawn, and stops at the named present. The presenter's
// last frame is compared with the expected image a person reviewed for
// this engine: per channel within 2/255, with at most 0.1% of the pixels
// beyond that (test/support/replay-compare.ts). A failure attaches the
// frame and a diff.
//
// Expected images are reviewed per engine: Firefox in Task 11, WebKit and
// Chromium in Tasks 12 and 13. A replay with no reviewed image for this
// engine is skipped, naming the review it waits for.
// KANDELO_KGPU_REPLAY_REVIEW_DIR=<dir> writes each frame there as
// `<name>.<engine>.png` for review instead of comparing.
//
// Run: npx playwright test test/kgpu-replay.spec.ts --project=firefox
import { test, expect } from "../playwright-test";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { zstdDecompressSync } from "node:zlib";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { assertFreshGpuExecutor } from "../../../host/test/support/kgpu-executor-fresh";
import { compareImages, refuseExpected } from "./support/replay-compare";

const root = resolve(import.meta.dirname, "../../..");
const REPLAYS = join(root, "tests/graphics/replays");
const REVIEW_DIR = process.env.KANDELO_KGPU_REPLAY_REVIEW_DIR;
/** Open decision 6: at most 4 MiB a replay and 32 MiB in all. */
const MAX_REPLAY_BYTES = 4 << 20;
const MAX_TOTAL_BYTES = 32 << 20;

interface ManifestEntry {
  name: string;
  file: string;
  fileSha256: string;
  fileBytes: number;
  program: string;
  programSha256: string;
  stream: number;
  protocol: number;
  shellInterface: number;
  present: number;
}
const manifest: { replays: ManifestEntry[] } = existsSync(join(REPLAYS, "manifest.json"))
  ? JSON.parse(readFileSync(join(REPLAYS, "manifest.json"), "utf8"))
  : { replays: [] };

let out: string;
test.beforeAll(() => {
  assertFreshGpuExecutor(root);
  mkdirSync(join(root, ".scratch"), { recursive: true });
  out = mkdtempSync(join(root, ".scratch/kgpu-replay-"));
  writeFileSync(join(out, "executor.wasm"), readFileSync(resolveBinary("kandelo_gpu_executor32.wasm")));
  writeFileSync(join(out, "index.html"), "<!doctype html><title>kgpu replay</title>");
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

test("flat_expected_image_refused", () => {
  const flat = { width: 4, height: 2, data: new Uint8Array(32).fill(7) };
  expect(refuseExpected(flat)).toMatch(/one flat colour/);
  // And a comparison against it fails, even with identical pixels.
  expect(compareImages(flat, flat)).toMatchObject({ ok: false, reason: expect.stringMatching(/one flat colour/) });
  const varied = { width: 4, height: 2, data: new Uint8Array(32).map((_, i) => i) };
  expect(refuseExpected(varied)).toBeNull();
  expect(compareImages(varied, varied).ok).toBe(true);
  // One pixel of eight beyond 2/255 is 12.5%, past the 0.1% allowed.
  const off = { ...varied, data: varied.data.slice() };
  off.data[0]! += 3;
  expect(compareImages(off, varied)).toMatchObject({ ok: false, over: 1 });
});

test("the manifest names every committed replay, its digest and the size caps", () => {
  // Frozen fixtures (Open decision 6): each file is the one recorded.
  const files = existsSync(REPLAYS) ? readdirSync(REPLAYS).filter(f => f.endsWith(".kgr.zst")).sort() : [];
  expect(manifest.replays.map(r => r.file).sort()).toEqual(files);
  let total = 0;
  for (const entry of manifest.replays) {
    const bytes = readFileSync(join(REPLAYS, entry.file));
    expect(createHash("sha256").update(bytes).digest("hex"), entry.file).toBe(entry.fileSha256);
    expect(bytes.byteLength, entry.file).toBe(entry.fileBytes);
    expect(bytes.byteLength, `${entry.file} exceeds 4 MiB`).toBeLessThanOrEqual(MAX_REPLAY_BYTES);
    total += bytes.byteLength;
  }
  expect(total, "replays exceed 32 MiB in all").toBeLessThanOrEqual(MAX_TOTAL_BYTES);
});

for (const entry of manifest.replays) {
  test(`replay ${entry.name} draws its reviewed image`, async ({ page, browserName }) => {
    test.setTimeout(180_000);
    const expectedPath = join(REPLAYS, `${entry.name}.${browserName}.png`);
    const reviewing = REVIEW_DIR !== undefined && REVIEW_DIR !== "";
    test.skip(!reviewing && !existsSync(expectedPath),
      `no reviewed ${browserName} image yet (Firefox: slice 7 Task 11; WebKit: Task 12; Chromium: Task 13)`);
    const replay = zstdDecompressSync(readFileSync(join(REPLAYS, entry.file)));
    const expected = reviewing ? null : readFileSync(expectedPath);
    await page.route("**/__kgpu-replay/replay", route => route.fulfill({ body: replay, contentType: "application/octet-stream" }));
    if (expected) await page.route("**/__kgpu-replay/expected.png", route => route.fulfill({ body: expected, contentType: "image/png" }));
    const pageErrors: string[] = [];
    page.on("pageerror", error => pageErrors.push(error.message));
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out, compare }) => {
      const { GPU_REPLAY_INIT } = await import(`/@fs${root}/host/src/kgpu/protocol.ts`);
      const { compareImages } = await import(`/@fs${root}/apps/browser-demos/test/support/replay-compare.ts`);
      const replay = await (await fetch("/__kgpu-replay/replay")).arrayBuffer();
      const worker = new Worker(`/@fs${root}/host/src/kgpu/gpu-worker.ts`, { type: "module" });
      const channel = new MessageChannel();
      const started = performance.now();
      const done = new Promise<{ type: string; message?: string; frames?: number;
        frame?: { bitmap: ImageBitmap | null; width: number; height: number } | null }>((resolve, reject) => {
        // The replay's readbacks (a program's glReadPixels) come on the
        // same port, as they would to KgpuHost; only the result ends it.
        channel.port1.onmessage = event => {
          if (/^kandelo\.kgpu\.replay-(done|failed)\.v1$/.test(String(event.data?.type))) resolve(event.data);
        };
        worker.onerror = event => reject(new Error(`GPU worker error: ${event.message}`));
      });
      worker.postMessage({ type: GPU_REPLAY_INIT, executorUrl: `/@fs${out}/executor.wasm`, replay, port: channel.port2 },
        [replay, channel.port2]);
      const answer = await done;
      worker.terminate();
      const ms = Math.round(performance.now() - started);
      if (answer.type !== "kandelo.kgpu.replay-done.v1") return { error: answer.message ?? answer.type, ms };
      const frame = answer.frame;
      if (!frame?.bitmap) return { error: "the replay reached its named present with no frame drawn", ms };
      const pixels = (bitmap: ImageBitmap, width: number, height: number) => {
        const canvas = new OffscreenCanvas(width, height);
        const g = canvas.getContext("2d")!;
        g.drawImage(bitmap, 0, 0);
        return { canvas, image: g.getImageData(0, 0, width, height) };
      };
      const png = async (canvas: OffscreenCanvas) => {
        const bytes = new Uint8Array(await (await canvas.convertToBlob({ type: "image/png" })).arrayBuffer());
        let text = "";
        for (let i = 0; i < bytes.length; i += 0x8000) text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
        return btoa(text);
      };
      const actual = pixels(frame.bitmap, frame.width, frame.height);
      const base = { frames: answer.frames, width: frame.width, height: frame.height, ms };
      if (!compare) return { ...base, actualPng: await png(actual.canvas) };
      const blob = await (await fetch("/__kgpu-replay/expected.png")).blob();
      const bitmap = await createImageBitmap(blob, { premultiplyAlpha: "none", colorSpaceConversion: "none" });
      const expected = pixels(bitmap, bitmap.width, bitmap.height);
      const result = compareImages(
        { width: frame.width, height: frame.height, data: actual.image.data },
        { width: bitmap.width, height: bitmap.height, data: expected.image.data });
      const { diff, ...summary } = result;
      if (result.ok) return { ...base, comparison: summary };
      const diffCanvas = new OffscreenCanvas(bitmap.width, bitmap.height);
      diffCanvas.getContext("2d")!.putImageData(new ImageData(diff, bitmap.width, bitmap.height), 0, 0);
      return { ...base, comparison: summary, actualPng: await png(actual.canvas), diffPng: await png(diffCanvas) };
    }, { root, out, compare: !reviewing });
    test.info().annotations.push({ type: "replay", description: JSON.stringify({ ...result, actualPng: undefined, diffPng: undefined }) });
    if ("error" in result) throw new Error(`replay ${entry.name}: ${result.error}`);
    if (result.actualPng && reviewing) {
      mkdirSync(REVIEW_DIR!, { recursive: true });
      writeFileSync(join(REVIEW_DIR!, `${entry.name}.${browserName}.png`), Buffer.from(result.actualPng, "base64"));
    }
    if (!reviewing) {
      if (result.actualPng) await test.info().attach("replayed.png", { body: Buffer.from(result.actualPng, "base64"), contentType: "image/png" });
      if (result.diffPng) await test.info().attach("diff.png", { body: Buffer.from(result.diffPng, "base64"), contentType: "image/png" });
      expect(result.comparison, result.comparison?.reason).toMatchObject({ ok: true });
    }
    expect(pageErrors).toEqual([]);
  });
}
