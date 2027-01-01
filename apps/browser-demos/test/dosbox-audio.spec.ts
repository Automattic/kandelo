import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { dosSmokeImage } from "../../../packages/registry/dosbox-pure/test/fixtures";
import { dosPcSpeakerExecutable } from "./support/dos-program";

type ToneMeasurement = { time: number; underruns: number; energy: number; samples: number; zeroRun: number; attached: boolean };

// Observe the production processor's output and detached counters. Neither
// guest address spaces nor transport views leave its disposable worklet realm.
const productionRegistration = 'globalThis.registerProcessor("kandelo-pcm-output", KandeloPcmProcessor);';
const observedRegistration = `
class ObservedPcmProcessor extends KandeloPcmProcessor {
  constructor(options) {
    super(options);
    this.toneProbe = { blocks: 0, energy: 0, samples: 0, zeroRun: 0, currentZero: 0 };
    this.port.postMessage({ type: "dos-tone-ready" });
  }
  process(inputs, outputs) {
    const result = super.process(inputs, outputs);
    const probe = this.toneProbe;
    for (const value of outputs[0]?.[0] ?? []) {
      probe.energy += value * value;
      probe.samples++;
      probe.currentZero = value === 0 ? probe.currentZero + 1 : 0;
      probe.zeroRun = Math.max(probe.zeroRun, probe.currentZero);
    }
    if (++probe.blocks % 128 === 0) {
      this.port.postMessage({ type: "dos-tone", time: currentTime, attached: this.words !== null,
        underruns: this.words ? Atomics.load(this.words, this.layout.underruns) >>> 0 : 0,
        energy: probe.energy, samples: probe.samples, zeroRun: probe.zeroRun });
      probe.energy = probe.samples = probe.zeroRun = 0;
    }
    return result;
  }
}
globalThis.registerProcessor("kandelo-pcm-output", ObservedPcmProcessor);`;

test("DOSBox delivers a continuous PC-speaker tone without recurring playback gaps", async ({ page, baseURL, browserName }) => {
  test.skip(browserName === "firefox" && process.platform === "darwin",
    "this plain AudioContext fixture does not establish running playback on macOS Firefox; full-computer activation is covered by the memory gate");
  test.setTimeout(120_000);
  await page.addInitScript(() => {
    const state = window as any;
    state.__dosToneMeasurements = [];
    state.__dosToneNodes = 0;
    state.__dosToneReady = false;
    const Native = AudioWorkletNode;
    window.AudioWorkletNode = class extends Native {
      constructor(context: BaseAudioContext, name: string, options?: AudioWorkletNodeOptions) {
        super(context, name, options);
        if (name !== "kandelo-pcm-output") return;
        state.__dosToneNodes++;
        state.__dosToneContext = context;
        // Keep an analyser downstream of the probe. The normal Playwright
        // output policy still silences every connection to the destination.
        const analyser = context.createAnalyser();
        this.connect(analyser);
        analyser.connect(context.destination);
        this.port.addEventListener("message", event => {
          if (event.data?.type === "dos-tone") state.__dosToneMeasurements.push(event.data);
          if (event.data?.type === "dos-tone-ready") state.__dosToneReady = true;
        });
        this.port.start();
      }
    };
  });
  await page.route("**/__dos_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__dos_image", async route => route.fulfill({ body: Buffer.from(await dosSmokeImage()) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const moduleUrl = (path: string) => new URL(`/@fs/${fileURLToPath(new URL(path, import.meta.url))}`, baseURL).href;
  const workletSource = readFileSync(fileURLToPath(new URL("../../../host/src/audio/pcm-audio-worklet.js", import.meta.url)), "utf8");
  expect(workletSource).toContain(productionRegistration);
  try {
    await page.evaluate(async ({ kernelUrl, source, tone }) => {
      const { BrowserComputer, internals } = await import(kernelUrl);
      const state = (window as any).__dosTone = { internals, kernel: null as any, child: null as any, url: "", stderr: "", exit: null as number | string | null };
      state.url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
      const kernel = state.kernel = new BrowserComputer({
        onStderr: (_pid: number, bytes: Uint8Array) => { state.stderr += new TextDecoder().decode(bytes); },
      }, {
        audioWorkletUrl: state.url,
      });
      await kernel.start({
        from: new Uint8Array(await (await fetch("/__dos_image")).arrayBuffer()),
        kernel: await (await fetch("/__dos_kernel")).arrayBuffer(),
      });
      await kernel.writeFileToVfs("/games/TONE.EXE", Uint8Array.from(tone));
      await kernel.writeFileToVfs("/games/tone.conf", new TextEncoder().encode(
        "[cpu]\ncore=normal\ncycles=fixed 3000\n[speaker]\npcspeaker=true\n[autoexec]\n@echo off\nmount c /games\nc:\ntone.exe\n",
      ));
      await internals(kernel).prepareAudio();
      // A new context can already be suspended by autoplay policy.
      if (internals(kernel).getAudioState() !== "suspended") await internals(kernel).suspendAudio();
      const button = document.createElement("button"); button.textContent = "Start audio";
      button.onclick = () => { kernel.resumeAudio().catch((error: unknown) => { state.stderr += String(error); }); };
      document.body.replaceChildren(button);
      state.child = await kernel.spawn("/usr/bin/dosbox-pure", ["dosbox-pure", "/games/tone.conf"],
        { pty: true, uid: 1000, gid: 1000, groups: [23, 29, 44], env: ["HOME=/home/player", "XDG_DATA_HOME=/home/player/data"] });
      kernel.onPtyOutput(state.child.pid, (bytes: Uint8Array) => { state.stderr += new TextDecoder().decode(bytes); });
      void state.child.exit.then((code: number) => { state.exit = code; }, (error: unknown) => { state.exit = String(error); });
    }, { kernelUrl: moduleUrl("../../../host/src/owner/browser/computer.ts"),
      source: workletSource.replace(productionRegistration, observedRegistration),
      tone: Array.from(dosPcSpeakerExecutable()) });
    await page.getByRole("button", { name: "Start audio", exact: true }).click();
    const measurements = () => page.evaluate(() => (window as any).__dosToneMeasurements as ToneMeasurement[]);
    await expect.poll(async () => {
      const observation = await page.evaluate(async () => {
        const s = (window as any).__dosTone;
        const samples = (window as any).__dosToneMeasurements as ToneMeasurement[];
        const transport = await s.internals(s.kernel).getAudioTransportSnapshot();
        return { audio: s.internals(s.kernel).getAudioState(), activity: s.internals(s.kernel).getAudioActivity(),
          exit: s.exit, stderr: s.stderr,
          producer: String(transport.producer), consumer: String(transport.consumer),
          discard: String(transport.discard), time: (window as any).__dosToneContext?.currentTime,
          nodes: (window as any).__dosToneNodes,
          ready: (window as any).__dosToneReady, sampleWindows: samples.length, recent: samples.at(-1),
          hasTone: samples.some(m => m.energy / m.samples > 0.001) };
      });
      return observation.hasTone ? undefined : observation;
    }, { timeout: 30_000 }).toBeUndefined();
    const firstTime = (await measurements()).at(-1)!.time;
    await expect.poll(async () => (await measurements()).at(-1)!.time, { timeout: 30_000 }).toBeGreaterThan(firstTime + 8);
    const stable = (await measurements()).filter(m => m.time > firstTime + 2);
    await test.info().attach("pc-speaker-continuity", { body: JSON.stringify(stable), contentType: "application/json" });
    expect(stable.length).toBeGreaterThan(10);
    expect(stable.at(-1)!.underruns - stable[0].underruns).toBeLessThanOrEqual(2);
    expect(Math.max(...stable.map(m => m.zeroRun))).toBeLessThan(64);
    expect(stable.every(m => m.energy / m.samples > 0.001)).toBe(true);
    const result = await page.evaluate(async () => {
      const s = (window as any).__dosTone;
      await s.kernel.signalProcess(s.child.pid, 15);
      return { exit: await s.child.exit, stderr: s.stderr };
    });
    expect(result.exit, result.stderr).toBe(0);
  } finally {
    await page.evaluate(async () => { const s = (window as any).__dosTone;
      await s?.kernel?.destroy(); if (s?.url) URL.revokeObjectURL(s.url); }).catch(() => {});
  }
});
