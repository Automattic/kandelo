// Recording regression replays (Rust GPU slice 7, ruling J8;
// scripts/record-kgpu-replays.sh). Each program's own spec arms a capture
// before its computer boots (`armReplayCapture`) and marks the moment its
// screen is the one a replay should end on (`markReplayCapture`). Both do
// nothing unless KANDELO_KGPU_CAPTURE_DIR names where captures go, so the
// specs run as before.
//
// How: a development build reads `__kandeloSpecGpuTestHooks.capture`
// (pages/kandelo/kernel-host/live-setup.ts) and the GPU worker captures
// what its executor consumes from its start, posting the bytes on that
// BroadcastChannel (host/src/kgpu/replay-capture.ts). The page keeps the
// chunks. A mark makes the executor name the last frame drawn as a present
// (an End record) and keep capturing; the bytes up to the mark are saved
// as `<name>.capture` through a download. `cargo run -p
// kandelo-gpu-executor --bin kgpu-replay -- pack` turns it into a replay.
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import type { Page } from "@playwright/test";

const DIR = process.env.KANDELO_KGPU_CAPTURE_DIR;
const CHANNEL = "kandelo-kgpu-replay-capture";
// host/src/kgpu/replay-capture.ts (the page cannot import it here).
const CHUNK = "kandelo.kgpu.capture-chunk.v1";
const MARK = "kandelo.kgpu.capture-mark.v1";
const MARKED = "kandelo.kgpu.capture-marked.v1";

/** Whether this run records replays. */
export const recordingReplays = DIR !== undefined && DIR !== "";

/** Before the computer boots: capture from its GPU worker's start. */
export async function armReplayCapture(page: Page): Promise<void> {
  if (!recordingReplays) return;
  await page.addInitScript(({ channel, CHUNK, MARKED }) => {
    const g = globalThis as Record<string, unknown>;
    const hooks = (g.__kandeloSpecGpuTestHooks ?? {}) as Record<string, unknown>;
    g.__kandeloSpecGpuTestHooks = { ...hooks, capture: channel };
    const chunks: Uint8Array[] = [];
    // How many chunks hold everything up to each mark: later chunks hold
    // what the executor consumed after it, possibly ending mid-record.
    const ends: number[] = [];
    const bc = new BroadcastChannel(channel);
    bc.onmessage = (event: MessageEvent) => {
      const m = event.data as { type?: string; bytes?: Uint8Array };
      if (m.type === CHUNK && m.bytes) chunks.push(m.bytes);
      if (m.type === MARKED) ends.push(chunks.length);
    };
    g.__kgpuReplayCapture = { chunks, ends, marks: () => ends.length, channel: bc };
  }, { channel: CHANNEL, CHUNK, MARKED });
}

/** The screen is the one replay `name` ends on: mark the capture there and
 * save the bytes up to the mark as `<KANDELO_KGPU_CAPTURE_DIR>/<name>.capture`. */
export async function markReplayCapture(page: Page, name: string): Promise<void> {
  if (!recordingReplays) return;
  mkdirSync(DIR!, { recursive: true });
  const before = await page.evaluate(() =>
    ((globalThis as Record<string, unknown>).__kgpuReplayCapture as { marks(): number }).marks());
  await page.evaluate((MARK) => {
    const c = (globalThis as Record<string, unknown>).__kgpuReplayCapture as { channel: BroadcastChannel };
    c.channel.postMessage({ type: MARK });
  }, MARK);
  await page.waitForFunction((before) =>
    ((globalThis as Record<string, unknown>).__kgpuReplayCapture as { marks(): number }).marks() > before,
  before, { timeout: 60_000 });
  const download = page.waitForEvent("download", { timeout: 120_000 });
  await page.evaluate((name) => {
    const c = (globalThis as Record<string, unknown>).__kgpuReplayCapture as { chunks: Uint8Array[]; ends: number[] };
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob(c.chunks.slice(0, c.ends.at(-1)) as BlobPart[]));
    a.download = `${name}.capture`;
    document.body.append(a);
    a.click();
    a.remove();
  }, name);
  await (await download).saveAs(join(DIR!, `${name}.capture`));
}
