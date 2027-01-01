import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// While nothing plays, no timer copies audio to the browser's audio thread:
// the kernel wakes the host when playback starts
// (host/src/audio/pcm-device-state-watch.ts). A wake that never came would
// leave the sound queued, and its writer blocked, for good.
const TONE_MS = 1_000;
// A relay left running or stopped for good by the first sound fails later ones.
const SOUNDS = 3;

let fixture: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  fixture = compileSdkFixture(new URL("../../../programs/dsp_mix_test.c", import.meta.url), [], { forkInstrument: true });
});
test.afterAll(() => fixture?.cleanup());

test("sounds play at their real length after a computer has been silent", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/tone", readFileSync(fixture.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__idle_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__idle_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));

  // Only a real click may start audio, so the computer boots first.
  await page.evaluate(async ({ url }) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
    const state = (window as any).__idleAudio = { output: "", activity: [] as boolean[], internals } as any;
    const append = (data: Uint8Array) => { state.output += new TextDecoder().decode(data); };
    const kernel = state.kernel = new BrowserComputer({ onStdout: (_pid: number, data: Uint8Array) => append(data), onStderr: (_pid: number, data: Uint8Array) => append(data) });
    await kernel.start({
      from: new Uint8Array(await (await fetch("/__idle_image")).arrayBuffer()),
      kernel: await (await fetch("/__idle_kernel")).arrayBuffer(),
    });
    internals(kernel).onAudioActivityChange((active: boolean) => state.activity.push(active));
    await internals(kernel).prepareAudio();
    const button = document.createElement("button");
    button.textContent = "Start audio";
    button.onclick = () => { state.resumed = kernel.resumeAudio(); };
    document.body.replaceChildren(button);
  }, { url: new URL(`/@fs${module}`, baseURL).href });
  await page.getByRole("button", { name: "Start audio" }).click();

  const result = await page.evaluate(async ({ frames, sounds }) => {
    const state = (window as any).__idleAudio;
    const { kernel, internals } = state;
    try {
      await state.resumed;
      const statuses: number[] = [];
      const silentActivity = [...state.activity];
      for (let sound = 0; sound < sounds; sound += 1) {
        await new Promise(resolve => setTimeout(resolve, 1_500));
        const child = await kernel.spawn("/bin/tone", ["tone", "tone", "8000", String(frames)], { uid: 1000, gid: 1000, groups: [29] });
        statuses.push(await child.exit);
      }
      const { producer, consumer } = await internals(kernel).getAudioTransportSnapshot();
      return { statuses, silentActivity, activity: state.activity, output: state.output as string,
        producer: Number(producer), consumer: Number(consumer) };
    } finally {
      await kernel.destroy();
    }
  }, { frames: TONE_MS * 48, sounds: SOUNDS });

  expect(result.statuses, result.output).toEqual(Array(SOUNDS).fill(0));
  expect(result.silentActivity).toEqual([false]);
  expect(result.activity).toEqual([false, true]);
  expect(result.consumer).toBe(result.producer);
  const elapsed = [...result.output.matchAll(/"elapsed_ms":([\d.]+)/g)].map(match => Number(match[1]));
  console.log(`[audio-after-idle] ${test.info().project.name} ${elapsed.join(" ")} ms`);
  expect(elapsed, result.output).toHaveLength(SOUNDS);
  for (const ms of elapsed) {
    // The audio clock paces playback, less the little it starts with queued.
    expect(ms, `elapsed (ms): ${elapsed.join(" ")}`).toBeGreaterThan(TONE_MS * 0.9);
    // A lost wake never ends. The limit is wide because Firefox's audio clock
    // falls behind on a busy host system: one-second sounds have taken 2.6 s.
    expect(ms, `elapsed (ms): ${elapsed.join(" ")}`).toBeLessThan(TONE_MS * 10);
  }
});
