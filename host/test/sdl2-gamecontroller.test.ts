/**
 * A gamepad connected after an unmodified SDL2 program starts reaches it
 * through SDL's game-controller API on the Node host: SDL rediscovers
 * /dev/input, derives a mapping from the evdev codes, reports A, the left
 * stick and the right trigger by name, and reports the removal.
 *
 * Without inotify, SDL notices new devices only when /dev/input's mtime
 * changes, compared in whole seconds (docs/posix-status.md). The test
 * connects the pad more than a second after SDL's first scan so that
 * documented limit cannot make the run flaky.
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeKernelHost } from "../src/node-kernel-host";
import { tryResolveBinary } from "../src/binary-resolver";
import {
  connectedGamepadState,
  gamepadFrame,
  standardGamepadDescription,
  standardGamepadState,
  type GamepadSnapshot,
} from "../src/input/gamepad";

const programBinary = tryResolveBinary("programs/sdl2_gamecontroller_smoke.wasm");

function pad(pressed: number[] = [], axes = [0, 0, 0, 0], values: Record<number, number> = {}): GamepadSnapshot {
  return {
    id: "Test Pad (STANDARD GAMEPAD)",
    mapping: "standard",
    axes,
    buttons: Array.from({ length: 17 }, (_, i) => {
      const value = values[i] ?? (pressed.includes(i) ? 1 : 0);
      return { pressed: value > 0.5, value };
    }),
  };
}

async function waitFor(stdout: { value: string }, needle: string, timeoutMs: number) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (stdout.value.includes(needle)) return;
    await new Promise((r) => setTimeout(r, 10));
  }
  throw new Error(`Timed out waiting for ${JSON.stringify(needle)}.\nstdout so far:\n${stdout.value}`);
}

describe("SDL2 game controller on a hot-plugged gamepad — Node host", () => {
  it.skipIf(!programBinary)(
    "discovers, maps, reads and loses a standard gamepad",
    async () => {
      const file = readFileSync(programBinary!);
      const program = file.buffer.slice(file.byteOffset, file.byteOffset + file.byteLength);
      const stdout = { value: "" };
      const stderr = { value: "" };
      const host = new NodeKernelHost({
        onStdout: (_pid, data) => { stdout.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { stderr.value += new TextDecoder().decode(data); },
      });
      try {
        await host.init();
        const exit = host.spawn(program, ["sdl2_gamecontroller_smoke"]);

        await waitFor(stdout, "READY:init", 30_000);
        expect(stdout.value).toContain("READY:init joysticks=0");
        await new Promise((r) => setTimeout(r, 1_100));
        const description = standardGamepadDescription(pad());
        expect(await host.connectInputDevice("pad", description)).toEqual({ ok: true, device: 2 });

        // SDL rescans at most every 3 s.
        await waitFor(stdout, "READY:events", 15_000);
        host.injectInputDeviceEvents(
          "pad",
          gamepadFrame(
            connectedGamepadState(description),
            standardGamepadState(pad([0], [-1, 0, 0, 0], { 7: 1 })),
          ),
        );

        await waitFor(stdout, "READY:disconnect", 10_000);
        host.disconnectInputDevice("pad");

        const code = await Promise.race([
          exit,
          new Promise<number>((_, reject) =>
            setTimeout(() => reject(new Error(`program timed out\n${stdout.value}\n${stderr.value}`)), 20_000)),
        ]);
        const out = stdout.value;
        expect(code, `stdout=${out}\nstderr=${stderr.value}`).toBe(0);
        expect(out).toMatch(/ADDED name=\S.* vendor=1209 product=0003 buttons=11 axes=6 hats=1/);
        // SDL derived the mapping from the evdev codes; every control is named.
        const mapping = out.match(/^MAPPING (.*)$/m)![1];
        for (const control of [
          "a:", "b:", "x:", "y:", "back:", "start:", "guide:", "leftshoulder:",
          "rightshoulder:", "leftstick:", "rightstick:", "leftx:", "lefty:",
          "rightx:", "righty:", "lefttrigger:", "righttrigger:", "dpup:",
          "dpdown:", "dpleft:", "dpright:",
        ]) {
          expect(mapping, `mapping lacks ${control}`).toContain(control);
        }
        expect(out).toContain("BUTTON a down");
        expect(out).toContain("AXIS leftx -32768");
        expect(out).toMatch(/AXIS righttrigger 3[2-9]\d{3}/);
        expect(out).toContain("REMOVED");
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    90_000,
  );
});
