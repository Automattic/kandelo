import { expect, type Locator, type Page } from "../playwright-test";
import { modeBox } from "./support/kms-geometry";
import { test } from "./support/persistent-page";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { loadavg } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  gotoComputer,
  gotoComputerOrSkip,
  computerUrl,
  VfsProductImageMissing,
} from "./support/kandelo-computer";
import { runTerminalCommand } from "./support/terminal-command";
import { armReplayCapture, markReplayCapture } from "./support/kgpu-replay-capture";

/**
 * FFmpeg in browser computers: the shell image carries ffmpeg, ffprobe and
 * ffplay as lazy files, and two presentation profiles (not in the gallery)
 * open the panes they draw into.
 */

const __dirname = dirname(fileURLToPath(import.meta.url));
const FIXTURES = join(__dirname, "../../../packages/registry/ffmpeg/test/fixtures");
const ACCEPTANCE = process.env.KANDELO_FFMPEG_ACCEPTANCE === "1";

/** In acceptance runs an unavailable computer is a failure, not a skip. */
function open(page: Page, profile: string): Promise<void> {
  return ACCEPTANCE ? gotoComputer(page, profile) : gotoComputerOrSkip(page, profile);
}

/**
 * Boot a profile of the shell image that the gallery does not list. The
 * image URL comes from the gallery's shell computer, the same image.
 */
async function openShellImageProfile(page: Page, profile: string): Promise<void> {
  let shellUrl: string;
  try {
    shellUrl = await computerUrl(page, "shell");
  } catch (error) {
    if (!ACCEPTANCE && error instanceof VfsProductImageMissing) {
      test.skip(true, `shell image: ${error.message}`);
      return;
    }
    throw error;
  }
  const url = new URL(shellUrl, "https://kandelo.invalid/");
  url.searchParams.set("profile", profile);
  const target = process.env.KANDELO_TEST_BASE_URL === undefined
    ? `${url.pathname}${url.search}`
    : url.href;
  await page.goto(target, { waitUntil: "domcontentloaded" });
}

/** Distinct colours in a 2D canvas, counting up to 9. */
function distinctColors(canvas: Locator): Promise<number> {
  return canvas.evaluate((el: HTMLCanvasElement) => {
    const ctx = el.getContext("2d");
    if (!ctx) return 0;
    const { data } = ctx.getImageData(0, 0, el.width, el.height);
    const seen = new Set<number>();
    for (let i = 0; i < data.length; i += 4) {
      seen.add((data[i] << 16) | (data[i + 1] << 8) | data[i + 2]);
      if (seen.size > 8) break;
    }
    return seen.size;
  });
}

/**
 * How many of testsrc's six saturated bar colours (red, green, blue, yellow,
 * cyan, magenta) appear in a screenshot of `target`. The KMS pane is a WebGL
 * canvas, whose pixels a page cannot read back, so the screenshot is decoded
 * in the page instead.
 */
async function testsrcBarColours(page: Page, target: Pick<Locator, "screenshot">): Promise<number> {
  const png = (await target.screenshot()).toString("base64");
  return page.evaluate(async (b64) => {
    const blob = await (await fetch(`data:image/png;base64,${b64}`)).blob();
    const bitmap = await createImageBitmap(blob);
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    const ctx = canvas.getContext("2d")!;
    ctx.drawImage(bitmap, 0, 0);
    const { data } = ctx.getImageData(0, 0, bitmap.width, bitmap.height);
    const hi = (v: number) => v > 200;
    const lo = (v: number) => v < 60;
    const found = new Set<string>();
    for (let i = 0; i < data.length; i += 4) {
      const [r, g, b] = [data[i], data[i + 1], data[i + 2]];
      if (hi(r) && lo(g) && lo(b)) found.add("red");
      else if (lo(r) && hi(g) && lo(b)) found.add("green");
      else if (lo(r) && lo(g) && hi(b)) found.add("blue");
      else if (hi(r) && hi(g) && lo(b)) found.add("yellow");
      else if (lo(r) && hi(g) && hi(b)) found.add("cyan");
      else if (hi(r) && lo(g) && hi(b)) found.add("magenta");
      if (found.size === 6) break;
    }
    return found.size;
  }, png);
}

/**
 * Whether testsrc's picture arrived with its red and blue channels in the
 * right places. A red/blue swap maps testsrc's six bar colours onto the same
 * six, so the count above cannot see one; the bars' order can. testsrc's top
 * rows lie outside its moving circle and band and read, left to right,
 * black, red, ..., blue, yellow, ..., cyan, white, so on the picture's top
 * row red comes before blue. Returns the first x of each on that row (-1 if
 * absent), found below whatever letterbox sits above the picture.
 */
async function testsrcTopRowRedBlue(
  page: Page,
  target: Pick<Locator, "screenshot">,
): Promise<{ red: number; blue: number }> {
  const png = (await target.screenshot()).toString("base64");
  return page.evaluate(async (b64) => {
    const blob = await (await fetch(`data:image/png;base64,${b64}`)).blob();
    const bitmap = await createImageBitmap(blob);
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    const ctx = canvas.getContext("2d")!;
    ctx.drawImage(bitmap, 0, 0);
    const { width, height } = bitmap;
    const { data } = ctx.getImageData(0, 0, width, height);
    const hi = (v: number) => v > 200;
    const lo = (v: number) => v < 60;
    const at = (x: number, y: number) => {
      const i = (y * width + x) * 4;
      return [data[i], data[i + 1], data[i + 2]];
    };
    const saturated = ([r, g, b]: number[]) =>
      (hi(r) || hi(g) || hi(b)) && (lo(r) || lo(g) || lo(b));
    // The picture's top row: the first row that is mostly bar colours.
    let top = -1;
    for (let y = 0; y < height && top < 0; y++) {
      let n = 0;
      for (let x = 0; x < width; x++) if (saturated(at(x, y))) n++;
      if (n > width / 3) top = y;
    }
    if (top < 0) return { red: -1, blue: -1 };
    const y = Math.min(top + 3, height - 1);  // clear of edge filtering
    let red = -1;
    let blue = -1;
    for (let x = 0; x < width; x++) {
      const [r, g, b] = at(x, y);
      if (red < 0 && hi(r) && lo(g) && lo(b)) red = x;
      if (blue < 0 && lo(r) && lo(g) && hi(b)) blue = x;
    }
    return { red, blue };
  }, png);
}

async function openSurface(page: Page, label: "Graphics" | "Terminal") {
  const view = page
    .getByLabel("Computer views")
    .getByRole("button", { name: label, exact: true });
  await view.waitFor({ state: "visible", timeout: 60_000 });
  if ((await view.getAttribute("aria-current")) !== "true") await view.click();
}

async function terminalText(page: Page): Promise<string> {
  if ((await page.locator(".xterm-rows").count()) === 0) return "";
  const rows = await page.locator(".xterm-rows").first().locator(":scope > div").allInnerTexts();
  return rows.join("\n");
}

const displayCanvas = (page: Page) =>
  page.locator(".kcomputer-view-primary-slot:not(.is-hidden) canvas").first();

/** sha256 of a fixture, the digest the computer's sha256sum must print. */
function fixtureSha256(name: string): string {
  return createHash("sha256").update(readFileSync(join(FIXTURES, name))).digest("hex");
}

test("ffmpeg encodes and decodes bit-exactly in a browser computer", async ({ page }) => {
  test.setTimeout(600_000);
  await open(page, "shell");
  await expect(page.locator(".kshell-host:visible .xterm-rows").first())
    .toContainText(/maker@[^:\s]+:[^\r\n]*\$\s*$/, { timeout: 120_000 });
  // The terminal shows rows, not bytes, so compare digests computed in the
  // computer: the framecrc text must equal the committed fixture exactly.
  const enc = await runTerminalCommand(page,
    "ffmpeg -nostdin -v error -f lavfi -i testsrc=duration=2:size=176x144:rate=10 " +
    "-threads 1 -c:v mpeg4 -q:v 5 -g 5 -bf 1 -flags +bitexact -fflags +bitexact " +
    "-f framecrc - | sha256sum");
  expect(enc.exitCode, enc.output).toBe(0);
  expect(enc.output).toContain(fixtureSha256("fixture.browser-encode.framecrc"));

  const dec = await runTerminalCommand(page,
    "ffmpeg -nostdin -v error -f lavfi -i testsrc=duration=2:size=176x144:rate=10 " +
    "-threads 1 -c:v mpeg4 -q:v 5 -g 5 -bf 1 -flags +bitexact -fflags +bitexact " +
    "-f mp4 -movflags frag_keyframe+empty_moov pipe:1 | " +
    "ffmpeg -nostdin -v error -threads 1 -i pipe:0 -map 0:v -flags +bitexact -fflags +bitexact " +
    "-f framecrc - | sha256sum");
  expect(dec.exitCode, dec.output).toBe(0);
  expect(dec.output).toContain(fixtureSha256("fixture.video.framecrc"));
});

test("ffmpeg draws into the framebuffer pane", async ({ page }) => {
  test.setTimeout(600_000);
  await openShellImageProfile(page, "ffmpeg-fbdev");
  const canvas = page.locator("canvas.kframebuffer-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 300_000 });
  await canvas.click(); // the audio-autoplay gesture
  await expect.poll(() => distinctColors(canvas), { timeout: 240_000 }).toBeGreaterThan(8);
  await canvas.screenshot({ path: test.info().outputPath("ffmpeg-fbdev.png") });
});

test("ffplay shows video in the KMS pane", async ({ page }) => {
  test.setTimeout(600_000);
  await armReplayCapture(page);
  await openShellImageProfile(page, "ffplay");
  const canvas = displayCanvas(page);
  await expect(canvas).toBeVisible({ timeout: 300_000 });
  await canvas.click();
  // SDL's GLES2 renderer draws through WebGL. A failed renderer leaves the
  // pane on its placeholder, and a renderer whose draws WebGL rejects leaves
  // it black; only drawn video shows testsrc's colour bars.
  // J12: on a kgpu display computer (slice 7 Task 8) the canvas shows the
  // display-sized frame with ffplay's mode letterboxed in it, so the
  // checks read the mode's box at the published geometry, where they read
  // the canvas when it was the mode.
  // The surface controls name the GPU worker's presenter (J12: kgpu where
  // they named the kernel worker's webgl2-gl).
  await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
    .then(text => text.join(" ")), { timeout: 180_000 }).toMatch(/·\s*kgpu\b/i);
  const mode = { screenshot: async () => page.screenshot({ clip: await modeBox(page, canvas) }) };
  await expect.poll(() => testsrcBarColours(page, mode),
    { timeout: 240_000, intervals: [1_000, 2_000, 5_000] }).toBe(6);
  const kmsOrder = await testsrcTopRowRedBlue(page, mode);
  expect(kmsOrder.red, JSON.stringify(kmsOrder)).toBeGreaterThanOrEqual(0);
  expect(kmsOrder.red, JSON.stringify(kmsOrder)).toBeLessThan(kmsOrder.blue);
  await markReplayCapture(page, "ffplay-test-pattern");
  await canvas.screenshot({ path: test.info().outputPath("ffplay.png") });
});

type PlaybackProbe = { now: number; frames: number[]; shows: number[]; sound: number[] };

/**
 * Times what a person sees and hears. A frame is timed when the display
 * pane shows it: the pane rewrites `data-kms-geometry` in the task that
 * shows each frame (onFrameShown), and a MutationObserver stamps each write.
 * `frames` keeps only shown frames whose picture differs from the one before
 * (9c review M1): the pane also rewrites the attribute for a settled display
 * answer, and the presenter re-presents an unchanged frame for a visible
 * cursor. The picture is hashed from a 64x36 reduction of the canvas, read
 * in the task that showed the frame. `sound` is stamped every 50 ms while an
 * analyser on the computer's PCM output carries a non-silent sample; the
 * shared fixture keeps the speakers silent.
 */
async function installPlaybackProbe(page: Page): Promise<() => Promise<PlaybackProbe>> {
  await page.addInitScript(() => {
    const probe = { frames: [] as number[], shows: [] as number[], sound: [] as number[] };
    (window as Window & { playback?: typeof probe }).playback = probe;
    const reduced = new OffscreenCanvas(64, 36).getContext("2d", { willReadFrequently: true })!;
    let lastPicture = -1;
    new MutationObserver((records) => {
      for (const record of records) {
        if (record.attributeName !== "data-kms-geometry") continue;
        const at = performance.now();
        probe.shows.push(at);
        const canvas = (record.target as Element).querySelector("canvas.kmodeset-canvas") as HTMLCanvasElement | null;
        if (!canvas || canvas.width === 0 || canvas.height === 0) continue;
        reduced.drawImage(canvas, 0, 0, 64, 36);
        const pixels = reduced.getImageData(0, 0, 64, 36).data;
        let hash = 0x811c9dc5;
        for (let i = 0; i < pixels.length; i++) hash = Math.imul(hash ^ pixels[i]!, 0x01000193) >>> 0;
        if (hash !== lastPicture) probe.frames.push(at);
        lastPicture = hash;
      }
    }).observe(document, { subtree: true, attributes: true, attributeFilter: ["data-kms-geometry"] });
    // The computer's PCM node reaches the output through a volume node, so
    // listen to whichever node is connected to the output.
    const connect = AudioNode.prototype.connect;
    Object.defineProperty(AudioNode.prototype, "connect", {
      configurable: true,
      value: function (this: AudioNode, ...args: unknown[]) {
        const result = Reflect.apply(connect, this, args);
        if (args[0] instanceof AudioDestinationNode) {
          const analyser = this.context.createAnalyser();
          this.connect(analyser);
          const samples = new Float32Array(analyser.fftSize);
          window.setInterval(() => {
            analyser.getFloatTimeDomainData(samples);
            if (samples.some((sample) => Math.abs(sample) > 0.001)) probe.sound.push(performance.now());
          }, 50);
        }
        return result;
      },
    });
  });
  return () => page.evaluate(() => {
    const { frames, shows, sound } = (window as Window & { playback?: { frames: number[]; shows: number[]; sound: number[] } }).playback!;
    return { now: performance.now(), frames: [...frames], shows: [...shows], sound: [...sound] };
  });
}

/** How many of `list`'s stamps fall in [from, to). */
const stampsIn = (list: number[], from: number, to: number) => list.filter(at => at >= from && at < to).length;

/**
 * The ffplay profile (testsrc at 10 fps with a sine tone, ffplay -autoexit
 * after 60 s) on its kgpu display, playing with sound: the display shows
 * new pictures and the PCM output carries sound. Returns the probe reader
 * and the display canvas, focused, so keys reach ffplay through the
 * computer's evdev keyboard (slice 7 rounds 5-5b: SDL finds it through
 * libudev).
 */
async function openPlayingFfplay(page: Page) {
  const read = await installPlaybackProbe(page);
  await openShellImageProfile(page, "ffplay");
  const canvas = displayCanvas(page);
  await expect(canvas).toBeVisible({ timeout: 300_000 });
  await canvas.click(); // the audio-autoplay gesture
  await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
    .then(text => text.join(" ")), { timeout: 180_000 }).toMatch(/·\s*kgpu\b/i);
  await expect(page.locator("[data-audio-state]").first()).toHaveAttribute("data-audio-state", "running",
    { timeout: 60_000 });
  await expect.poll(async () => {
    const { now, frames, sound } = await read();
    return stampsIn(frames, now - 1_000, now) >= 5 && stampsIn(sound, now - 1_000, now) > 0;
  }, { timeout: 120_000, message: "ffplay plays testsrc with its tone" }).toBe(true);
  await canvas.focus();
  return { read, canvas };
}

/**
 * What the probe saw in the `ms` after a settling delay. Pausing or muting
 * reaches the speakers only after the PCM already queued in /dev/dsp and
 * the page's audio ring has played, so each check waits `settle` first.
 */
async function observe(page: Page, read: () => Promise<PlaybackProbe>, settle: number, ms: number) {
  const from = (await read()).now + settle;
  await page.waitForTimeout(settle + ms);
  const { frames, sound } = await read();
  return { pictures: stampsIn(frames, from, from + ms), sound: stampsIn(sound, from, from + ms) };
}

// Rust GPU slice 7 round 5 (C3): ffplay's own keys on the kgpu display.
// A person presses p, m and q on the focused display; the keys travel page
// -> kernel evdev -> SDL (libudev) -> ffplay. Each case boots the ffplay
// profile, which needs no network.
test("ffplay pauses and resumes on p from the kgpu display", async ({ page }) => {
  test.setTimeout(600_000);
  const { read } = await openPlayingFfplay(page);
  await page.keyboard.press("p");
  const paused = await observe(page, read, 1_000, 2_000);
  expect(paused, "paused: no new pictures and no sound").toEqual({ pictures: 0, sound: 0 });
  await page.keyboard.press("p");
  await expect.poll(async () => {
    const { now, frames, sound } = await read();
    return stampsIn(frames, now - 1_000, now) >= 5 && stampsIn(sound, now - 1_000, now) > 0;
  }, { timeout: 15_000, message: "playback resumes after the second p" }).toBe(true);
});

test("ffplay mutes and unmutes on m from the kgpu display", async ({ page }) => {
  test.setTimeout(600_000);
  const { read } = await openPlayingFfplay(page);
  await page.keyboard.press("m");
  const muted = await observe(page, read, 1_000, 2_000);
  expect(muted.sound, `muted: no sound (${JSON.stringify(muted)})`).toBe(0);
  // Muting keeps the video playing: 10 fps, so about 20 new pictures.
  expect(muted.pictures, `muted: video keeps playing (${JSON.stringify(muted)})`).toBeGreaterThanOrEqual(10);
  await page.keyboard.press("m");
  await expect.poll(async () => {
    const { now, sound } = await read();
    return stampsIn(sound, now - 1_000, now) > 0;
  }, { timeout: 15_000, message: "sound returns after the second m" }).toBe(true);
});

test("ffplay quits on q from the kgpu display", async ({ page }) => {
  test.setTimeout(600_000);
  const { canvas } = await openPlayingFfplay(page);
  const pressed = Date.now();
  await page.keyboard.press("q");
  // When the display's program exits, the computer hands the view back to
  // its terminal (as for the SDL2 playground's Escape).
  await expect(page.getByLabel("Computer views").getByRole("button", { name: "Terminal", exact: true }))
    .toHaveAttribute("aria-current", "true", { timeout: 30_000 });
  await expect(canvas).toBeHidden();
  // Well before -autoexit's 60 s: q ended it.
  expect(Date.now() - pressed).toBeLessThan(30_000);
});

// Rust GPU slice 7 Task 8: a person plays the Big Buck Bunny clip. The
// ffmpeg-video computer has a kgpu display; ffplay decodes the MP4,
// draws each frame with SDL's GLES2 renderer on kandelo-gl and plays its
// sound through /dev/dsp. For 60 s (6b-8 review I6): every 2 s window shows
// at least 40 new frames (the clip is 24 fps, 48 per window), no two new
// frames are more than 250 ms apart, and every 2 s window carries sound
// (installPlaybackProbe times frames and sound). @slow: the clip is fetched
// from GitHub through the proxy.
// Perturbations; with either the case must fail:
// - KANDELO_BBB_PERTURB=pause: a second terminal stops ffplay (SIGSTOP) for
//   3 s about 20 s into the measurement.
// - KANDELO_BBB_PERTURB=mute: ffplay's own m key mutes it for 3 s from
//   19.5 s into the measurement, so the silence covers the 20-22 s window
//   while the page's queued audio lags the key by up to 0.5 s.
test("Big Buck Bunny plays with sound for 60 s on the kgpu display without a stall @slow", async ({ page }) => {
  test.setTimeout(600_000);
  const probe = await installPlaybackProbe(page);
  await openShellImageProfile(page, "ffmpeg-video");
  const canvas = displayCanvas(page);
  await expect(canvas).toBeVisible({ timeout: 300_000 });
  await canvas.click(); // the audio-autoplay gesture
  await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
    .then(text => text.join(" ")), { timeout: 180_000 }).toMatch(/·\s*kgpu\b/i);
  const surface = page.locator(".kcomputer-view-primary-slot:not(.is-hidden) .kmodeset-surface").first();
  const presents = async () => Number(await surface.getAttribute("data-kms-present-count"));
  await expect.poll(presents, { timeout: 300_000 }).toBeGreaterThan(30);
  await expect(page.locator("[data-audio-state]").first()).toHaveAttribute("data-audio-state", "running",
    { timeout: 60_000 });
  await expect.poll(async () => (await probe()).sound.length, { timeout: 60_000 }).toBeGreaterThan(0);

  const perturb = process.env.KANDELO_BBB_PERTURB;
  if (perturb === "pause") {
    // The display holds the pointer, so the dock's buttons are pressed
    // through their click event.
    const views = page.getByLabel("Computer views");
    await views.getByRole("button", { name: "Terminal", exact: true }).dispatchEvent("click");
    await page.getByRole("button", { name: "New terminal", exact: true }).dispatchEvent("click");
    const active = page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").first();
    await expect.poll(() => active.evaluate(n => n.textContent ?? ""), { timeout: 60_000 })
      .toMatch(/maker@[^:\s]+:[^\r\n]*\$\s*$/);
    await page.locator(".kshell-terminal-slot:not([hidden]) .xterm-screen").first().click();
    // ffplay is found by its command line (/proc/PID/comm reads empty in
    // Kandelo today, a procfs gap recorded in the slice 7 round 4 report).
    await page.keyboard.insertText("(sleep 24; for p in /proc/[0-9]*; do case \"$(tr '\\0' ' ' < $p/cmdline 2>/dev/null)\" in "
      + "/usr/bin/ffplay*) kill -STOP ${p#/proc/}; sleep 3; kill -CONT ${p#/proc/};; esac; done) >/dev/null 2>&1 &");
    await page.keyboard.press("Enter");
    await views.getByRole("button", { name: "Graphics", exact: true }).dispatchEvent("click");
    await expect(canvas).toBeVisible();
  }
  const start = (await probe()).now;
  const loadBefore = loadavg().map(value => Math.round(value * 100) / 100);
  if (perturb === "mute") {
    await canvas.focus();
    await page.waitForTimeout(Math.max(0, start + 19_500 - (await probe()).now));
    await page.keyboard.press("m");
    await page.waitForTimeout(3_000);
    await page.keyboard.press("m");
  }
  await page.waitForTimeout(Math.max(0, start + 60_000 - (await probe()).now));
  const { frames, shows, sound } = await probe();
  const shown = frames.filter(at => at >= start && at < start + 60_000);
  const windows = Array.from({ length: 30 }, (_, index) => {
    const from = start + index * 2_000, to = from + 2_000;
    return {
      second: (index + 1) * 2,
      // New pictures, and every shown frame (the latter for diagnosis).
      frames: stampsIn(shown, from, to),
      shows: stampsIn(shows, from, to),
      sound: sound.some(at => at >= from && at < to),
    };
  });
  const gaps = shown.slice(1).map((at, index) => at - shown[index]!);
  const largestGap = Math.max(0, ...gaps);
  // The computer's load at both ends, so a red run can be told apart from a
  // defect without a rerun (9c review M8): another agent may be building.
  const record = { windows, largestGap: Math.round(largestGap),
    gapsOver100: gaps.filter(gap => gap > 100).map(Math.round),
    loadavg: { before: loadBefore, after: loadavg().map(value => Math.round(value * 100) / 100) } };
  console.log(`Big Buck Bunny 60 s: ${JSON.stringify(record)}`);
  writeFileSync(test.info().outputPath("big-buck-bunny.json"), JSON.stringify({ record, frames: shown.map(at => Math.round(at - start)) }));
  const stalls = windows.filter((row) => row.frames < 40 || !row.sound);
  expect(stalls, JSON.stringify(record)).toEqual([]);
  expect(largestGap, JSON.stringify(record)).toBeLessThanOrEqual(250);
  await canvas.screenshot({ path: test.info().outputPath("big-buck-bunny.png") });
});

test.describe("in the Omarchy desktop", () => {
  test.skip(true, "Omarchy is explicitly retired; mixed graphical FFplay clients in the shared desktop remain a follow-up");
  // The desktop computer declares a 1920x1080 minimum display.
  test.use({ viewport: { width: 1920, height: 1200 } });

test("ffplay runs as a Wayland client in the Omarchy desktop", async ({ page }) => {
  test.setTimeout(600_000);
  await open(page, "omarchy");
  // Quickshell reports its workspace after attaching the desktop bar. Select
  // the terminal on every read: when the desktop starts presenting, the app
  // hands the view to its display (#1551), and a hidden xterm keeps its old
  // rows in the DOM.
  await expect.poll(async () => {
    await openSurface(page, "Terminal");
    return terminalText(page);
  }, { timeout: 240_000 }).toMatch(/BAR_WORKSPACE active=1/);

  // CTRL+Return opens foot; type the command into it with real keys.
  await expect.poll(async () => {
    await openSurface(page, "Graphics");
    await page.locator("body").click({ position: { x: 5, y: 5 } });
    await page.keyboard.down("Control");
    await page.keyboard.press("Enter");
    await page.keyboard.up("Control");
    await openSurface(page, "Terminal");
    await page.waitForTimeout(15_000);
    return terminalText(page);
  }, { timeout: 180_000, intervals: [0] }).toMatch(/GLDRAW app_id=foot/);
  await openSurface(page, "Graphics");
  await page.locator("body").click({ position: { x: 5, y: 5 } });
  for (const key of "ffplay -an -f lavfi testsrc") {
    await page.keyboard.press(key === " " ? "Space" : key === "-" ? "Minus" : key);
  }
  await page.keyboard.press("Enter");

  // The compositor draws ffplay's GLES2 window...
  await expect.poll(async () => {
    await openSurface(page, "Terminal");
    return terminalText(page);
  }, { timeout: 180_000 }).toMatch(/GLDRAW app_id=SDL_App/);
  // ...and keeps drawing the desktop. ffplay and the compositor share one
  // WebGL context; when they shared vertex-attribute state, ffplay's draws
  // broke every compositor draw and the whole display went black.
  await openSurface(page, "Graphics");
  const canvas = displayCanvas(page);
  await expect.poll(() => testsrcBarColours(page, canvas),
    { timeout: 60_000, intervals: [1_000, 2_000, 5_000] }).toBe(6);
  // ffplay's GL buffer must reach the screen in its own channel order: the
  // compositor reads it as the format libwayland-egl declares for it.
  const order = await testsrcTopRowRedBlue(page, canvas);
  expect(order.red, JSON.stringify(order)).toBeGreaterThanOrEqual(0);
  expect(order.red, JSON.stringify(order)).toBeLessThan(order.blue);
  await canvas.screenshot({ path: test.info().outputPath("omarchy-ffplay.png") });
});
});
