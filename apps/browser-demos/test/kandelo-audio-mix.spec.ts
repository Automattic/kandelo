// Several OSS programs play through /dev/dsp at once in one computer: each
// open is its own kernel-mixed stream. Samples are observed at the
// production worklet's output; the shared fixture keeps the speakers silent.
//
// "Both audible" is shown directly: with both programs running, stopping one
// (SIGSTOP leaves its stream open and underrunning) must leave the other
// audible, and the reverse.
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { expectRunningComputerAudio } from "./support/computer-audio";
import { gotoComputer } from "./support/kandelo-computer";
import { buildTerminalCommand, parseTerminalCommandResult } from "./support/terminal-command";

async function installAudioProbe(page: Page) {
  await page.addInitScript(() => {
    const state = window as typeof window & { mixPeak: number };
    state.mixPeak = 0;
    const Original = window.AudioWorkletNode;
    window.AudioWorkletNode = class extends Original {
      constructor(context: BaseAudioContext, name: string, options?: AudioWorkletNodeOptions) {
        super(context, name, options);
        if (name !== "kandelo-pcm-output") return;
        const analyser = context.createAnalyser();
        analyser.fftSize = 2048;
        const silent = context.createGain();
        silent.gain.value = 0;
        this.connect(analyser);
        analyser.connect(silent);
        silent.connect(context.destination);
        const samples = new Float32Array(analyser.fftSize);
        setInterval(() => {
          analyser.getFloatTimeDomainData(samples);
          for (const sample of samples) state.mixPeak = Math.max(state.mixPeak, Math.abs(sample));
        }, 10);
      }
    };
  });
}

/** Boot the plain shell computer and wait for its prompt. */
async function bootShell(page: Page) {
  await gotoComputer(page, "shell");
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
}

/**
 * Run a command in the shell's terminal. A game that takes the display
 * switches the computer to its Graphics view, so show the terminal again
 * before typing and while reading the result.
 */
async function guestCommand(page: Page, command: string): Promise<string> {
  const terminal = page.getByRole("button", { name: "Terminal", exact: true });
  const shell = page.getByRole("tab", { name: "TTY1", exact: true });
  const showTerminal = async () => {
    if (await terminal.getAttribute("aria-current") !== "true") await terminal.click();
    if (await shell.count() && await shell.getAttribute("aria-selected") !== "true") await shell.click();
  };
  await showTerminal();
  const protocol = buildTerminalCommand(command);
  await page.getByRole("textbox", { name: "Terminal input" }).first().focus();
  await page.keyboard.insertText(protocol.command);
  await page.keyboard.press("Enter");
  let result: ReturnType<typeof parseTerminalCommandResult>;
  await expect.poll(async () => {
    await showTerminal();
    const transcript = await page.locator(".kshell-host:visible .xterm-rows").first().textContent() ?? "";
    result = parseTerminalCommandResult(transcript, protocol);
    return result !== undefined;
  }, { timeout: 120_000, message: `terminal command: ${command}` }).toBe(true);
  return result!.output;
}

/** A program that takes the display switches the page to Graphics, once, at its
 * first picture. Wait for that: a switch while a command is typed or read hides
 * the terminal, and the test would wait for it until its limit. */
async function expectGraphicsView(page: Page) {
  await expect(page.getByRole("button", { name: "Graphics", exact: true }))
    .toHaveAttribute("aria-current", "true", { timeout: 180_000 });
}

const resetPeak = (page: Page) => page.evaluate(() => {
  (window as typeof window & { mixPeak: number }).mixPeak = 0;
});
const peak = (page: Page) => page.evaluate(() => (window as typeof window & { mixPeak: number }).mixPeak);

// Every process, by ID and command line, with no header (POSIX
// `ps -A -o pid=,args=`). `-A` selects every process: a bare `ps` selects
// only those on the caller's terminal, and these programs run on the page
// terminal.
const PROCESSES = "ps -A -o pid=,args=";

async function processNames(page: Page): Promise<string> {
  return guestCommand(page, `${PROCESSES} | tr '\\n' ' '`);
}

async function signal(page: Page, name: string, sig: "STOP" | "CONT") {
  // argv[0] is whole in procps and without its directory in toybox: match
  // its last path component.
  const output = await guestCommand(page, `p=$(${PROCESSES} | awk -v name='${name}' '{ count = split($2, path, "/"); if (path[count] == name) print $1 }'); [ -n "$p" ] && kill -${sig} "$p" && echo signalled "$p"`);
  expect(output, `${name} must be running`).toContain("signalled");
}

async function expectAudible(page: Page, message: string) {
  await resetPeak(page);
  await expect.poll(() => peak(page), { timeout: 30_000, message }).toBeGreaterThan(0.005);
}

async function expectEachAudibleWhileTheOtherHoldsAStream(page: Page, a: string, b: string) {
  console.log(`guest processes: ${await processNames(page)}`);
  await expectAudible(page, `${a} and ${b} together`);
  for (const [stopped, heard] of [[a, b], [b, a]] as const) {
    await signal(page, stopped, "STOP");
    // Let any audio already mixed for the stopped program play out.
    await page.waitForTimeout(500);
    await expectAudible(page, `${heard} must be audible while ${stopped} holds its stream`);
    await signal(page, stopped, "CONT");
  }
}

test("Freeciv and a LÖVE game play together in one computer", async ({ page }) => {
  test.setTimeout(600_000);
  await installAudioProbe(page);
  await bootShell(page);
  await guestCommand(page, "kandelo-page-terminal --display=kms '/usr/bin/freeciv >/tmp/freeciv.log 2>&1' &");
  await expectGraphicsView(page);
  await expect(page.locator('[data-audio-active="true"]')).toHaveCount(1, { timeout: 180_000 });
  await expectRunningComputerAudio(page);
  await expectAudible(page, "Freeciv menu music");

  // Freeciv owns the KMS display. A headless LÖVE program loops BYTEPATH's
  // music through LÖVE's audio API and SDL2's OSS backend.
  await guestCommand(page, [
    "mkdir -p /tmp/love-mix",
    "printf 'function love.conf(t) t.window = false t.modules.graphics = false t.modules.window = false end\\n' > /tmp/love-mix/conf.lua",
    "cat > /tmp/love-mix/main.lua <<'LUA'",
    "function love.run()",
    "  local music = love.audio.newSource('/usr/share/love/examples/bytepath/resources/sounds/AIRGLOW - AIRGLOW - Memory Bank - 02 Cepheid Disk.ogg', 'stream')",
    "  music:setLooping(true)",
    "  assert(music:play())",
    "  print('love-mix: playing')",
    "  return function() love.timer.sleep(0.05) end",
    "end",
    "LUA",
    "(love /tmp/love-mix >/tmp/love.log 2>&1 &)",
  ].join("\n"));
  await expect.poll(() => guestCommand(page, "cat /tmp/love.log"), { timeout: 120_000 })
    .toContain("love: audio output via SDL2/dsp on /dev/dsp");
  const log = await guestCommand(page, "cat /tmp/love.log");
  expect(log).toContain("love-mix: playing");
  expect(log).not.toContain("No such audio device");

  await expectEachAudibleWhileTheOtherHoldsAStream(page, "client.wasm", "love");
});

test("ffplay plays alongside the SDL2 demo", async ({ page }) => {
  test.setTimeout(600_000);
  await installAudioProbe(page);
  await bootShell(page);
  await guestCommand(page, "kandelo-page-terminal --display=kms '/usr/bin/sdl2 >/tmp/sdl2.log 2>&1' &");
  await expectGraphicsView(page);
  await expect(page.locator('[data-audio-active="true"]')).toHaveCount(1, { timeout: 180_000 });
  await expectRunningComputerAudio(page);
  await expectAudible(page, "SDL2 demo sound shader");
  await guestCommand(page,
    "(ffplay -hide_banner -loglevel error -nodisp -f lavfi -i sine=frequency=440 >/tmp/ffplay.log 2>&1 &)");
  await expectEachAudibleWhileTheOtherHoldsAStream(page, "sdl2", "ffplay");
});
