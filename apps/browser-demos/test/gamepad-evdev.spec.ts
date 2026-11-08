/**
 * A browser gamepad reaches a guest as a hot-plugged evdev device through
 * the real path: `navigator.getGamepads()` → `BrowserGamepadSource` (polled
 * on animation frames) → `BrowserKernel.connectInputDevice` → kernel worker
 * → `/dev/input/event2`. Only the Gamepad API is stubbed, because a test
 * browser has no pad attached. `input-gamepad-smoke` observes the device
 * with ordinary syscalls; `sdl2_gamecontroller_smoke` is an unmodified
 * SDL2 program using SDL's game-controller API. The Node host's
 * counterparts are host/test/input-hotplug-evdev.test.ts and
 * host/test/sdl2-gamecontroller.test.ts.
 */
import type { Page } from "@playwright/test";
import { expect, test } from "../playwright-test";
import { buildProgramsFixture, requireBuiltFixtures } from "./support/program-fixtures";
import { readFileSync } from "node:fs";

const evdevFixture = buildProgramsFixture("programs/wasm32/input-gamepad-smoke.wasm");
const sdlFixture = buildProgramsFixture("programs/wasm32/sdl2_gamecontroller_smoke.wasm");

test.beforeAll(() => requireBuiltFixtures([evdevFixture, sdlFixture]));

const EV_SYN = 0, EV_KEY = 1, EV_ABS = 3;
const BTN_A = 0x130, ABS_X = 0;
const ENODEV = 19, ENOENT = 2;

/** Open the test runner with the Gamepad API stubbed: the only fake. */
async function openRunnerWithPadStub(page: Page, baseURL: string | undefined) {
  await page.goto(new URL("/pages/test-runner/?minimal=1", baseURL).href);
  await page.waitForFunction(() => (window as any).__testRunnerReady === true);
  await page.evaluate(() => {
    const w = window as any;
    w.__pads = [];
    // What a browser reports for one standard pad; a pressed button's value
    // is 1, so pressing button 7 is a fully pulled right trigger.
    w.__setPad = (pressed: number[], axes: number[]) => {
      w.__pads = [{
        id: "Test Pad (STANDARD GAMEPAD)",
        index: 0,
        connected: true,
        mapping: "standard",
        timestamp: performance.now(),
        axes,
        buttons: Array.from({ length: 17 }, (_, i) => ({
          pressed: pressed.includes(i),
          touched: pressed.includes(i),
          value: pressed.includes(i) ? 1 : 0,
        })),
      }];
    };
    Object.defineProperty(Navigator.prototype, "getGamepads", {
      configurable: true,
      value: () => w.__pads,
    });
  });
}

/** Start `fixture` with the page's gamepads plugged in; do not wait for it. */
async function startRun(page: Page, fixture: string, argv0: string) {
  const bytes = Array.from(readFileSync(fixture));
  await page.evaluate(([wasmBytes, name]) => {
    const w = window as any;
    w.__gamepadRun = w.__runTest(
      new Uint8Array(wasmBytes as number[]).buffer,
      [name],
      60_000,
      { gamepads: true },
    );
  }, [bytes, argv0] as const);
}

function reached(page: Page, marker: string) {
  return page.waitForFunction(
    (m) => (window as any).__runningTestStdout().includes(m),
    marker,
    { timeout: 30_000 },
  );
}

/** A browser reveals a pad on its first button press, then fires this. */
async function revealPad(page: Page, axes: number[]) {
  await page.evaluate((a) => {
    (window as any).__setPad([], a);
    window.dispatchEvent(new Event("gamepadconnected"));
  }, axes);
}

test("a standard gamepad appears, reports, and hangs up as /dev/input/event2", async ({
  page,
  baseURL,
}) => {
  await openRunnerWithPadStub(page, baseURL);
  await startRun(page, evdevFixture, "input-gamepad-smoke");

  await reached(page, "READY:connect\n");
  await revealPad(page, [0.5, 0, 0, 0]);

  await reached(page, "READY:events\n");
  await page.evaluate(() => (window as any).__setPad([0], [-1, 0, 0, 0]));

  await reached(page, "READY:disconnect\n");
  await page.evaluate(() => { (window as any).__pads = []; });

  const result = await page.evaluate(() => (window as any).__gamepadRun);
  const out: string = result.stdout;
  expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(0);

  expect(out).toContain("before_nodes=event0,event1,\n");
  expect(out).toContain("connected_nodes=event0,event1,event2,\n");
  expect(out).toContain("disconnected_nodes=event0,event1,\n");
  expect(out).toContain("name=Test Pad (STANDARD GAMEPAD)\n");
  expect(out).toContain("id=0006:1209:0003:0001\n");
  expect(out).toContain("keys a=1 b=1 x=1 y=1 start=1 left=0\n");
  expect(out).toContain("abs_x value=16384 min=-32768 max=32767 fuzz=16 flat=128\n");
  expect(out).toContain(`ev0 type=${EV_KEY} code=${BTN_A} value=1\n`);
  expect(out).toContain(`ev1 type=${EV_ABS} code=${ABS_X} value=-32768\n`);
  expect(out).toContain(`ev2 type=${EV_SYN} code=0 value=0\n`);
  expect(out).toContain("pressed a=1 b=0\n");
  expect(out).toContain("poll ready=1 hup=1 err=1\n");
  expect(out).toContain(`read_after n=-1 errno=${ENODEV}\n`);
  expect(out).toContain(`reopen fd=-1 errno=${ENOENT}\n`);
});

test("an SDL2 program finds, maps, reads and loses a browser gamepad", async ({
  page,
  baseURL,
}) => {
  await openRunnerWithPadStub(page, baseURL);
  await startRun(page, sdlFixture, "sdl2_gamecontroller_smoke");

  await reached(page, "READY:init");
  // Without inotify SDL compares /dev/input's mtime in whole seconds; stay
  // clear of that documented limit (docs/posix-status.md).
  await page.waitForTimeout(1_100);
  await revealPad(page, [0, 0, 0, 0]);

  await reached(page, "READY:events\n");
  await page.evaluate(() => (window as any).__setPad([0, 7], [-1, 0, 0, 0]));

  await reached(page, "READY:disconnect\n");
  await page.evaluate(() => { (window as any).__pads = []; });

  const result = await page.evaluate(() => (window as any).__gamepadRun);
  const out: string = result.stdout;
  expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(0);
  expect(out).toMatch(/ADDED name=\S.* vendor=1209 product=0003 buttons=11 axes=6 hats=1/);
  expect(out).toContain("BUTTON a down\n");
  expect(out).toContain("AXIS leftx -32768\n");
  expect(out).toMatch(/AXIS righttrigger 3[2-9]\d{3}\n/);
  expect(out).toContain("REMOVED\n");
});
