// A tone keeps playing without gaps while the computer reads many installed
// files. Reading an installed file can fetch, decompress and verify bytes
// that are not in memory yet. When that work ran in long kernel turns it
// starved the audio ring: this load caused 13 to 24 gaps in 20 seconds in
// Chromium, Firefox and WebKit.
//
// Gaps are counted by the production worklet itself: its underrun counter
// rises once per gap, when the ring runs dry while a stream is playing. The
// test only wraps that worklet to report the counter; the shared fixture
// keeps the speakers silent.
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { expectRunningComputerAudio } from "./support/computer-audio";
import { gotoComputer } from "./support/kandelo-computer";
import { runTerminalCommand } from "./support/terminal-command";

type UnderrunReport = { time: number; underruns: number; rms: number };

const LOAD_SECONDS = 20;
// Allows an isolated gap from host scheduling, well below the regression.
const MAX_GAPS = 2;

const REGISTRATION = 'globalThis.registerProcessor("kandelo-pcm-output", KandeloPcmProcessor);';
const OBSERVED_REGISTRATION = `
class UnderrunReportingPcmProcessor extends KandeloPcmProcessor {
  constructor(options) {
    super(options);
    this.underrunProbe = { blocks: 0, last: 0, total: 0, energy: 0, samples: 0 };
  }
  process(inputs, outputs) {
    const result = super.process(inputs, outputs);
    const probe = this.underrunProbe;
    if (this.words) {
      const count = Atomics.load(this.words, this.layout.underruns) >>> 0;
      // The counter restarts at zero when a stream is configured.
      probe.total += count >= probe.last ? count - probe.last : count;
      probe.last = count;
    }
    for (const value of outputs[0]?.[0] ?? []) {
      probe.energy += value * value;
      probe.samples++;
    }
    if (++probe.blocks % 64 === 0) {
      this.port.postMessage({ type: "underrun-report", time: currentTime, underruns: probe.total,
        rms: probe.samples ? Math.sqrt(probe.energy / probe.samples) : 0 });
      probe.energy = probe.samples = 0;
    }
    return result;
  }
}
globalThis.registerProcessor("kandelo-pcm-output", UnderrunReportingPcmProcessor);`;

async function installUnderrunReports(page: Page) {
  await page.addInitScript(({ registration, observed }) => {
    const state = window as typeof window & { underrunReports: UnderrunReport[]; underrunProbeError?: string };
    state.underrunReports = [];
    const addModule = AudioWorklet.prototype.addModule;
    AudioWorklet.prototype.addModule = async function (url: string | URL, options?: WorkletOptions) {
      const source = await (await fetch(url)).text();
      if (!source.includes(registration)) {
        state.underrunProbeError = `worklet ${String(url)} does not register kandelo-pcm-output as expected`;
        return addModule.call(this, url, options);
      }
      const blob = new Blob([source.replace(registration, observed)], { type: "text/javascript" });
      return addModule.call(this, URL.createObjectURL(blob), options);
    };
    const Native = window.AudioWorkletNode;
    window.AudioWorkletNode = class extends Native {
      constructor(context: BaseAudioContext, name: string, options?: AudioWorkletNodeOptions) {
        super(context, name, options);
        if (name !== "kandelo-pcm-output") return;
        this.port.addEventListener("message", event => {
          if (event.data?.type === "underrun-report") state.underrunReports.push(event.data);
        });
        this.port.start();
      }
    };
  }, { registration: REGISTRATION, observed: OBSERVED_REGISTRATION });
}

async function latestReport(page: Page): Promise<UnderrunReport | undefined> {
  return page.evaluate(() => {
    const state = window as typeof window & { underrunReports: UnderrunReport[]; underrunProbeError?: string };
    if (state.underrunProbeError) throw new Error(state.underrunProbeError);
    return state.underrunReports.at(-1);
  });
}

const audible = (report: UnderrunReport | undefined) => report !== undefined && report.rms > 0.01;

test("a playing tone has no gaps while programs read many installed files", async ({ page }) => {
  test.setTimeout(300_000);
  await installUnderrunReports(page);
  await gotoComputer(page, "shell");
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);

  // A cold file pass can take longer than the requested load window. Keep
  // ffplay running through the final reading. Closing the test's browser
  // context tears down the guest and its audio stream.
  await runTerminalCommand(page,
    "(ffplay -hide_banner -loglevel error -nodisp -f lavfi -i sine=frequency=440) >/dev/null 2>&1 &");
  await expectRunningComputerAudio(page);
  await expect.poll(async () => audible(await latestReport(page)), { timeout: 60_000, message: "the tone must be audible" })
    .toBe(true);
  const before = (await latestReport(page))!;

  // xterm's DOM transcript joins screen rows. Frame each wc result so
  // adjacent counts stay distinct when line endings are absent.
  const load = await runTerminalCommand(page, `end=$((SECONDS+${LOAD_SECONDS}))
while [ "$SECONDS" -lt "$end" ]; do
  printf '[file-bytes:'
  find /usr -type f 2>/dev/null | head -2000 | xargs cat 2>/dev/null | wc -c
  printf ']\\n'
done`, undefined, 180_000);
  const after = (await latestReport(page))!;

  const passes = Array.from(load.output.matchAll(/\[file-bytes:\s*(\d+)\s*\]/g), match => Number(match[1]));
  await test.info().attach("underruns", {
    body: JSON.stringify({ before, after, passes }), contentType: "application/json",
  });
  expect(passes.length, `the load must finish at least one pass: ${load.output.slice(-400)}`).toBeGreaterThan(0);
  expect(passes.every(bytes => Number.isSafeInteger(bytes) && bytes > 0),
    "each pass must read a measurable number of bytes").toBe(true);
  // The shell's SECONDS counts whole seconds, so the load can end up to a
  // second early; reports arrive every 64 render quanta.
  expect(after.time - before.time, "the tone must play through the whole load").toBeGreaterThanOrEqual(LOAD_SECONDS - 2);
  expect(audible(after), "the tone must still be playing after the load").toBe(true);
  expect(after.underruns - before.underruns, `audio gaps during ${LOAD_SECONDS} s of file reads`)
    .toBeLessThanOrEqual(MAX_GAPS);
});
