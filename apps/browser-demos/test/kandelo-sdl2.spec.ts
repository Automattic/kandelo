import { test } from "./support/persistent-page";
import { setInternalsOpen } from "./support/dock";
import { expect, type Page } from "../playwright-test";
import { gotoMachineOrSkip } from "./support/kandelo-machine";
import { typePhysicalText } from "./support/physical-typing";
import { terminalHistoryMatching } from "./support/terminal-history";
import { kmsGeometry, modePixels } from "./support/kms-geometry";

async function openInternals(page: Page) {
  await setInternalsOpen(page, true);
}

async function syslogText(page: Page): Promise<string> {
  const lines = await page.locator(".ksys-line").allInnerTexts();
  return lines.join("\n");
}

async function terminalText(page: Page): Promise<string> {
  const count = await page.locator(".xterm-rows").count();
  if (count === 0) return "";
  return page.locator(".xterm-rows").first().evaluate((n) => n.textContent ?? "");
}

test("Kandelo sdl2 demo (editor left + shader right, ESC quits)", async ({ page }) => {
  test.setTimeout(240_000);

  await page.addInitScript(() => {
    const keyRecords: Array<[number, number]> = [];
    Object.assign(globalThis, { __candidateSdlKeys: keyRecords });
    const post = Worker.prototype.postMessage;
    Worker.prototype.postMessage = function (message: any, ...rest: any[]) {
      const inputs = message?.type === "input_event_batch_inject" ? message.records
        : message?.type === "input_event_inject" ? [message] : [];
      for (const input of inputs) {
        if (input.device === 0 && input.ev_type === 1) keyRecords.push([input.code, input.value]);
      }
      return Reflect.apply(post, this, [message, ...rest]);
    };
  });
  await gotoMachineOrSkip(page, "sdl2");

  await openInternals(page);
  await expect
    .poll(() => syslogText(page), { timeout: 90_000 })
    // The image's `init.shellCommand` is what launches this machine's
    // program now, so the host logs the command it ran rather than an
    // app-side demo name.
    .toMatch(/running \/usr\/bin\/sdl2/);

  // Internals inspection is not the graphics endpoint. Close it normally
  // before sampling; placeholder invisibility alone does not prove a flip.
  await setInternalsOpen(page, false);
  const graphics = page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true });
  if (await graphics.getAttribute("aria-current") !== "true") await graphics.click();
  const surface = page.locator(".kmachine-primary-slot:not(.is-hidden) .kmodeset-surface").first();
  const canvas = surface.locator(".kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 30_000 });
  const kmsState = () => page.locator(".kmodeset-surface").evaluateAll(elements => ({
    owner: Number(elements[0]?.getAttribute("data-kms-owner-pid")),
    presents: Number(elements[0]?.getAttribute("data-kms-present-count")),
  }));
  let firstPresent: number | undefined;
  await expect.poll(async () => {
    const { owner, presents: count } = await kmsState();
    if (!(owner > 0 && count > 0)) return false;
    firstPresent ??= count;
    return count > firstPresent;
  }, { timeout: 90_000, message: "actual KMS owner and advancing presented frames" }).toBe(true);

  /* Wait for the app's FIRST presented frame before sampling anything.
   * "running /usr/bin/sdl2" only means the process launched: between that and
   * the first drmModePageFlip sit EGL/WebGL2 context creation, shader
   * compiles, the text-atlas bake, and the sound-shader tile
   * prerender + readback — under CI's software GL (SwiftShader) that
   * init can outlast the whole sampling window, so sampling
   * immediately just screenshots the Modeset pane's static
   * "waiting for PAGE_FLIP" placeholder and fails as "not animating".
   * The pane unmounts the placeholder exactly when the KMS stats SAB
   * reports the first flip. */
  await expect(
    page.getByText(/Waiting for PAGE_FLIP on CRTC/),
  ).toBeHidden({ timeout: 90_000 });

  /* The Modeset pane uses transferControlToOffscreen (see
   * apps/browser-demos/pages/kandelo/panes/Modeset.tsx), which makes
   * in-page drawImage(canvas, 0, 0) + getImageData unreliable on the
   * placeholder canvas, and canvas.screenshot() returns the CSS
   * bounding box (including letterbox background) at a size that
   * differs from the canvas backing buffer. Use PNG byteLength
   * variance instead:
   *   - Full-frame: an animating shader on the right pane compresses
   *     to different sizes across frames; a static (or blank) canvas
   *     does not.
   *   - Left-half clip: text glyph rendering produces a much larger
   *     PNG than a flat-gray clear. If the editor never drew, the
   *     left half compresses to ~1-2 KB; with text it lands well
   *     above 3 KB even with cursor blink off. */
  const fullSizes: number[] = [];
  const leftSizes: number[] = [];
  type SampleTiming = { start: number; fullEnd?: number; leftEnd?: number; fullBytes?: number; leftBytes?: number };
  const sampleTimings: SampleTiming[] = [];
  const bb = await canvas.boundingBox();
  if (!bb) throw new Error("canvas bounding box unavailable");
  const leftClip = {
    x: bb.x,
    y: bb.y,
    width: Math.floor(bb.width / 2),
    height: bb.height,
  };
  /* Sample until byte-size variance appears instead of a fixed
   * 6×500 ms schedule: under software GL the app may present only a
   * few frames per second, so animation evidence needs a deadline,
   * not a fixed sample count. */
  try {
    await expect
      .poll(
        async () => {
          await page.waitForTimeout(500);
          const timing: SampleTiming = { start: Date.now() };
          sampleTimings.push(timing);
          const full = await canvas.screenshot();
          timing.fullEnd = Date.now(); timing.fullBytes = full.byteLength;
          const left = await page.screenshot({ clip: leftClip });
          timing.leftEnd = Date.now(); timing.leftBytes = left.byteLength;
          fullSizes.push(full.byteLength);
          leftSizes.push(left.byteLength);
          return Math.max(...fullSizes) - Math.min(...fullSizes);
        },
        { timeout: 30_000, message: "right pane PNG sampling did not establish animation within 30 s; see sample counts/timings" },
      )
      .toBeGreaterThan(400);
    expect(fullSizes.length, "animation requires at least two completed PNG pairs").toBeGreaterThanOrEqual(2);
  } finally {
    await test.info().attach("sdl-animation-samples.json", {
      body: JSON.stringify({ fullSizes, leftSizes, sampleTimings }, null, 2), contentType: "application/json",
    });
  }
  for (const sz of fullSizes) {
    expect(
      sz,
      `canvas frame too small (blank?); fullSizes=${fullSizes.join(",")}`,
    ).toBeGreaterThan(3_500);
  }
  /* Left half should be much bigger than a flat-gray PNG because
   * Inconsolata glyphs add high-frequency detail. A flat-color
   * rectangle of this size compresses to a few hundred bytes; with
   * baked text we expect >3 KB consistently. */
  for (const sz of leftSizes) {
    expect(
      sz,
      `left pane has no editor content; leftSizes=${leftSizes.join(",")}`,
    ).toBeGreaterThan(3_000);
  }

  /* ESC exits through the ordinary keyboard source. */
  await canvas.focus();
  const presentBeforeExit = (await kmsState()).presents;
  await page.keyboard.press("Escape");

  try {
    await expect(page.getByRole("button", { name: "Terminal", exact: true }))
      .toHaveAttribute("aria-current", "true", { timeout: 30_000 });
  } catch (error) {
    const state = await page.evaluate(() => ({
      keys: (globalThis as any).__candidateSdlKeys,
      focused: document.activeElement?.className,
      audio: document.querySelector("[data-audio-state]")?.getAttribute("data-audio-state"),
    }));
    await page.getByRole("button", { name: "Terminal", exact: true }).click();
    await test.info().attach("sdl2-exit", {
      body: JSON.stringify({ ...state, ...await kmsState(), presentBeforeExit, terminal: await terminalText(page) }),
      contentType: "application/json",
    });
    throw error;
  }
  await expect(canvas).toBeHidden();
  await expect.poll(() => page.evaluate(() => document.activeElement?.classList.contains("xterm-helper-textarea")))
    .toBe(true);

  await openInternals(page);
  await expect
    .poll(() => syslogText(page), { timeout: 30_000 })
    .toMatch(/sdl2 exited/);
  expect(await syslogText(page), "sdl2 reported failure")
    .not.toMatch(/sdl2 failed/);

  /* Return from the explicit Internals inspection above. The automatic
   * handoff was already checked before that manual navigation. */
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await expect(page.locator(".xterm-rows").first()).toBeVisible({
    timeout: 30_000,
  });
  await expect
    .poll(() => terminalText(page), { timeout: 30_000 })
    .toMatch(/sdl2: OK frames=\d+ elapsed=\d+ ms exit=esc/);
});

test("KMS primary scanout stays opaque between shader page flips and vblank", async ({ page }) => {
  test.setTimeout(180_000);
  await gotoMachineOrSkip(page, "sdl2");
  const canvas = page.locator(".kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 90_000 });
  await expect(page.getByText(/Waiting for PAGE_FLIP on CRTC/)).toBeHidden({ timeout: 90_000 });
  await canvas.focus();
  await page.keyboard.press("Control+KeyA");
  // Why: a constant, translucent shader separates scanout correctness from
  // animation. The primary plane must show its RGB unchanged; alternating
  // opaque vblank and alpha-preserving flip paths expose the page behind it.
  await typePhysicalText(page,
    "void mainImage(out vec4 c,in vec2 p){c=vec4(0.125,0.5,0.25,0.25);}");
  const sample = async () => {
    const box = (await canvas.boundingBox())!;
    const png = await page.screenshot({ clip: {
      x: box.x + box.width * 0.82, y: box.y + box.height * 0.45,
      width: 8, height: 8,
    } });
    return page.evaluate(async (encoded) => {
      const bytes = Uint8Array.from(atob(encoded), c => c.charCodeAt(0));
      const image = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
      const surface = new OffscreenCanvas(image.width, image.height);
      const context = surface.getContext("2d")!;
      context.drawImage(image, 0, 0); image.close();
      const { data } = context.getImageData(0, 0, surface.width, surface.height);
      const total = [0, 0, 0];
      for (let i = 0; i < data.length; i += 4)
        for (let channel = 0; channel < 3; channel++) total[channel] += data[i + channel];
      return total.map(value => Math.round(value / (data.length / 4)));
    }, png.toString("base64"));
  };
  const correct = (rgb: number[]) => rgb.every((value, channel) =>
    Math.abs(value - [32, 128, 64][channel]) <= 3);
  // This also waits for auto-compilation and the startup splash to end.
  await expect.poll(async () => correct(await sample()), { timeout: 30_000 }).toBe(true);
  const samples: number[][] = [];
  for (let frame = 0; frame < 20; frame++) {
    await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => resolve())));
    samples.push(await sample());
  }
  await test.info().attach("primary-scanout-rgb", {
    body: JSON.stringify(samples), contentType: "application/json",
  });
  for (const rgb of samples) expect(correct(rgb), `primary scanout RGB ${rgb}`).toBe(true);
  await canvas.focus();
  await page.keyboard.press("Escape");
  await expect(canvas).toBeHidden({ timeout: 30_000 });
});

test("SDL's default cursor follows the pointer on the kgpu display", async ({ page, browserName }) => {
  test.skip(browserName !== "chromium", "cursor plane acceptance targets Chromium");
  test.setTimeout(180_000);
  await gotoMachineOrSkip(page, "sdl2");
  const canvas = page.locator(".kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 90_000 });
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 90_000 });
  // Display-path facts (Rust GPU slice 6 ruling H4): the sdl2 computer is a
  // kgpu display machine, so the GPU worker's presenter draws the frame
  // (label kgpu, not webgl2-gl) and composites SDL's cursor plane into it.
  // There is no kernel-worker cursor canvas to probe; the cursor is
  // observed in the sink canvas's own pixels at the pointer.
  const scanout = page.getByText(/\d+×\d+ · \d+ flips/);
  await expect(scanout).toContainText(/kgpu/i);
  await expect(page.locator(".kmodeset-cursor")).toHaveCount(0);
  const box = (await canvas.boundingBox())!;
  /** The sink's pixels in a `size` x `size` CSS-pixel square whose top
   * left is a page point. */
  const square = (x: number, y: number, size: number) => canvas.evaluate((element: HTMLCanvasElement, at: number[]) => {
    const rect = element.getBoundingClientRect();
    const sx = element.width / rect.width, sy = element.height / rect.height;
    const n = at[2]!;
    const context = new OffscreenCanvas(n, n).getContext("2d")!;
    context.drawImage(element, (at[0]! - rect.left) * sx, (at[1]! - rect.top) * sy, n * sx, n * sy, 0, 0, n, n);
    return Array.from(context.getImageData(0, 0, n, n).data);
  }, [x, y, size]);
  const differing = (a: number[], b: number[]) => {
    let count = 0;
    for (let i = 0; i < a.length; i += 4) {
      if (Math.max(Math.abs(a[i]! - b[i]!), Math.abs(a[i + 1]! - b[i + 1]!), Math.abs(a[i + 2]! - b[i + 2]!)) > 24) count++;
    }
    return count;
  };
  // The pointer's round trip goes through the published geometry both
  // ways: the pane maps the page point to a mode pixel (kmsPointerGeometry),
  // SDL draws its cursor's hotspot there, and the presenter maps it back
  // into the frame. So the arrow's tip lands within about a pixel of the
  // pointer (Task 4 review m3): a 3 x 3 square on the pointer gains cursor
  // pixels, while one just up and left of it, outside an arrow whose body
  // runs down and right of its tip, does not. Both are read from one
  // 32 x 32 square centered on the pointer, with and without the cursor.
  // The playground's shader keeps changing the background meanwhile, so
  // only changed pixels in the arrow's own colors count: SDL's default
  // cursor is a black outline around a white body.
  /** The square's pixels that changed into black or white, as [x, y] from
   * its top left. */
  const changes = (a: number[], b: number[]) => {
    const out: [number, number][] = [];
    for (let i = 0; i < a.length; i += 4) {
      const [r, g, bl] = [b[i]!, b[i + 1]!, b[i + 2]!];
      const arrow = (r < 32 && g < 32 && bl < 32) || (r > 224 && g > 224 && bl > 224);
      if (arrow && Math.max(Math.abs(a[i]! - r), Math.abs(a[i + 1]! - g), Math.abs(a[i + 2]! - bl)) > 24) {
        out.push([(i / 4) % 32, Math.floor(i / 4 / 32)]);
      }
    }
    return out;
  };
  for (const point of [{ x: 180, y: 90 }, { x: 320, y: 160 }]) {
    const at = { x: box.x + point.x, y: box.y + point.y };
    const around = () => square(at.x - 16, at.y - 16, 32);
    // Away from the point, then onto it: the cursor's pixels arrive there.
    // The baseline is read only once the cursor is seen at the away point,
    // so it holds no cursor pixels (Task 5 review m8): the shader keeps
    // the background changing, so a stability poll cannot say so, but the
    // arrow's tip arriving there can, and the cursor is in one place.
    const away = { x: at.x + 120, y: at.y + 120 };
    const aroundAway = () => square(away.x - 16, away.y - 16, 32);
    const awayBefore = await aroundAway();
    await page.mouse.move(away.x, away.y);
    await expect.poll(async () => changes(awayBefore, await aroundAway())
      .some(([x, y]) => Math.abs(x - 16) <= 1 && Math.abs(y - 16) <= 1), { timeout: 30_000 }).toBe(true);
    const without = await around();
    await page.mouse.move(at.x, at.y);
    let moved: [number, number][] = [];
    await expect.poll(async () => (moved = changes(without, await around()))
      .some(([x, y]) => Math.abs(x - 16) <= 1 && Math.abs(y - 16) <= 1), { timeout: 30_000 }).toBe(true);
    // The tip is the arrow's top-left point: nothing up or left of it.
    expect(moved.filter(([x, y]) => x < 15 || y < 15), JSON.stringify(moved)).toEqual([]);
    expect(moved.length, JSON.stringify(moved)).toBeGreaterThan(20);
  }
  await page.screenshot({ path: test.info().outputPath("sdl-kgpu-cursor.png"), scale: "css", clip: box });
});

// Play-through (Rust GPU slice 7 Task 6): a person cycles the shipped
// shader presets with the audio on. Each image preset is compiled by
// kandelo-gl's GLSL front end and drawn; each sound preset is rendered by
// the GPU into the PCM the machine plays through /dev/dsp. Ctrl+L loads
// the next preset of the active mode (programs/sdl2/main.c preset_cycle)
// and logs "sdl2: preset load=NAME" after its recompile line.
test("shader presets switch while the playground's audio plays", async ({ page }) => {
  test.setTimeout(420_000);
  await page.addInitScript(() => {
    const Original = globalThis.AudioWorkletNode;
    globalThis.AudioWorkletNode = class extends Original {
      constructor(context: BaseAudioContext, name: string, options?: AudioWorkletNodeOptions) {
        super(context, name, options);
        if (name === "kandelo-pcm-output") {
          const analyser = context.createAnalyser();
          analyser.fftSize = 2048;
          this.connect(analyser);
          const probe = { context, peak: 0 };
          (globalThis as any).__sdl2Audio = probe;
          const samples = new Float32Array(analyser.fftSize);
          setInterval(() => {
            analyser.getFloatTimeDomainData(samples);
            for (const sample of samples) probe.peak = Math.max(probe.peak, Math.abs(sample));
          }, 16);
        }
      }
    };
  });
  await gotoMachineOrSkip(page, "sdl2");
  const canvas = page.locator(".kmachine-primary-slot:not(.is-hidden) .kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 90_000 });
  await expect(page.getByText(/Waiting for PAGE_FLIP on CRTC/)).toBeHidden({ timeout: 90_000 });
  const audio = () => page.evaluate(() => {
    const probe = (globalThis as any).__sdl2Audio;
    return { state: probe?.context.state, peak: probe?.peak ?? 0 };
  });
  const resetPeak = () => page.evaluate(() => { const probe = (globalThis as any).__sdl2Audio; if (probe) probe.peak = 0; });
  // A trusted click in the editor activates the machine's real AudioContext.
  const box = (await canvas.boundingBox())!;
  await page.mouse.click(box.x + box.width * 0.25, box.y + box.height * 0.5);
  await expect.poll(async () => (await audio()).state, { timeout: 30_000 }).toBe("running");
  await expect.poll(async () => (await audio()).peak, { timeout: 30_000 }).toBeGreaterThan(0.01);
  // Each Ctrl+L is paced by the program's own acknowledgement on screen:
  // loading a preset replaces the editor's text (programs/sdl2/main.c
  // preset_load), which the left half of the mode shows. The panes are read
  // through the published geometry. The terminal log, read once the
  // program has quit, names each load in order after its recompile line.
  const { mode } = await kmsGeometry(page);
  const half = Math.floor(mode.width / 2);
  const editorPane = () => modePixels(page, canvas, 0, 0, half, mode.height);
  const shaderPane = () => modePixels(page, canvas, half, 0, half, mode.height);
  const changed = (a: number[], b: number[]) => {
    let count = 0;
    for (let i = 0; i < a.length; i += 4) {
      if (Math.max(Math.abs(a[i]! - b[i]!), Math.abs(a[i + 1]! - b[i + 1]!), Math.abs(a[i + 2]! - b[i + 2]!)) > 24) count++;
    }
    return count;
  };
  const meanDifference = (a: number[], b: number[]) => {
    let sum = 0;
    for (let i = 0; i < a.length; i += 4) {
      sum += Math.abs(a[i]! - b[i]!) + Math.abs(a[i + 1]! - b[i + 1]!) + Math.abs(a[i + 2]! - b[i + 2]!);
    }
    return sum / (a.length / 4) / 3;
  };
  const loadPreset = async () => {
    const before = await editorPane();
    await page.keyboard.press("Control+KeyL");
    await expect.poll(async () => changed(before, await editorPane()), { timeout: 120_000 })
      .toBeGreaterThan(500);
  };
  await canvas.focus();
  let previous = await shaderPane();
  // The image presets, in name order after the startup preset. Each one's
  // frame must differ from the previous preset's.
  const imageNames = ["audio_bars", "plasma", "tunnelwisp"];
  for (const _ of imageNames) {
    await loadPreset();
    let current: number[] = [];
    await expect.poll(async () => meanDifference(previous, current = await shaderPane()),
      { timeout: 30_000 }).toBeGreaterThan(8);
    previous = current;
  }
  // F2 shows the sound program in the editor; each sound preset then
  // renders its PCM on the GPU before the editor shows it, which takes
  // seconds.
  {
    const before = await editorPane();
    await page.keyboard.press("F2");
    await expect.poll(async () => changed(before, await editorPane()), { timeout: 120_000 })
      .toBeGreaterThan(500);
  }
  // preset_cycle steps from the current preset's index, which switching
  // modes keeps (programs/sdl2/main.c), so after the third image preset the
  // sound cycle starts at the fourth sound preset and wraps through all five.
  const soundNames = ["sine", "tunnelwisp", "chord", "fm_bell", "noise_sweep"];
  for (const _ of soundNames) await loadPreset();
  // One audio check, not one per sound preset: the PCM never stops (a
  // looping synth with no sound program, a looping preset after a load, and
  // the last good program after a failed recompile; programs/sdl2/audio.c
  // and main.c), so a peak cannot tell one preset's sound from another's.
  // The terminal log below is what shows each preset compiled.
  await resetPeak();
  await expect.poll(async () => (await audio()).peak, { timeout: 30_000 }).toBeGreaterThan(0.01);
  await page.screenshot({ path: test.info().outputPath("sdl2-presets.png"), scale: "css" });
  await page.keyboard.press("Escape");
  await expect(page.getByRole("button", { name: "Terminal", exact: true }))
    .toHaveAttribute("aria-current", "true", { timeout: 30_000 });
  await expect.poll(() => terminalText(page), { timeout: 30_000 })
    .toMatch(/sdl2: OK frames=\d+ elapsed=\d+ ms exit=esc/);
  // The machine's terminal history, scrollback included. Every load is a
  // distinct name in one ordered sequence, so the sound presets'
  // tunnelwisp.frag (after sine.frag) is told apart from the image one.
  const escape = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const sequence = new RegExp([
    ...imageNames.flatMap(name => ["sdl2: editor recompile (real_failure=0)", `sdl2: preset load=${name}.frag`]),
    "sdl2: edit-mode=sound",
    ...soundNames.flatMap(name => ["sdl2: sound recompile via preset (real_failure=0)", `sdl2: preset load=${name}.frag`]),
  ].map(escape).join("[\\s\\S]*"));
  const terminalSlot = page.locator(".kshell-terminal-slot:not([hidden])").first();
  const transcript = await terminalHistoryMatching(terminalSlot, /sdl2: SDL_Init OK/);
  expect(transcript, transcript).toMatch(sequence);
  expect(transcript, transcript).not.toMatch(/real_failure=1/);
});
