/**
 * libudev-zero classifies the virtual evdev nodes from /sys. Spawns
 * `libudev_input_id_smoke` in the centralized kernel. The fixture mirrors
 * libinput's path backend: it stat()s each virtual evdev node, hands only
 * the resulting st_rdev to udev_device_new_from_devnum('c', rdev), and
 * reads back the ID_INPUT* classification.
 *
 * This proves the chain end to end: event0/event1 stat as distinct char
 * devices 13:64 / 13:65, libudev-zero follows /sys/dev/char/13:N to the
 * input device directory, and it classifies from the capability bitmaps
 * there (event0 → keyboard, event1 → mouse). No event injection is
 * needed: the classification reads only static capabilities.
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeComputer } from "../src/owner/node/computer";
import { tryResolveBinary } from "../src/shared/binary-resolver";

const fixtureBinary = tryResolveBinary("programs/libudev_input_id_smoke.wasm");

describe("libudev-zero — input_id classification", () => {
  it.skipIf(!fixtureBinary)(
    "classifies event0 as keyboard and event1 as mouse via the real udev API",
    async () => {
      const fileBuf = readFileSync(fixtureBinary!);
      const programBytes = fileBuf.buffer.slice(
        fileBuf.byteOffset,
        fileBuf.byteOffset + fileBuf.byteLength,
      );

      const stdout = { value: "" };
      const stderr = { value: "" };

      const host = new NodeComputer({
        onStdout: (_pid, data) => {
          stdout.value += new TextDecoder().decode(data);
        },
        onStderr: (_pid, data) => {
          stderr.value += new TextDecoder().decode(data);
        },
      });

      try {
        await host.start({ from: "host" });

        const exitCode = await Promise.race([
          host.spawn(programBytes, ["libudev_input_id_smoke"], {}).then(({ exit }) => exit),
          new Promise<number>((_, reject) =>
            setTimeout(
              () =>
                reject(
                  new Error(
                    `fixture timed out\nstdout:\n${stdout.value}\nstderr:\n${stderr.value}`,
                  ),
                ),
              30_000,
            ),
          ),
        ]);
        expect(
          exitCode,
          `stdout=${stdout.value}\nstderr=${stderr.value}`,
        ).toBe(0);

        // Distinct rdevs prove the ABI-v17 fix: char 13:64 = 3392,
        // 13:65 = 3393.
        expect(stdout.value).toContain("/dev/input/event0 rdev=3392");
        expect(stdout.value).toContain("/dev/input/event1 rdev=3393");

        // Devnode recovered from the devnum alone.
        expect(stdout.value).toContain("event0 devnode=/dev/input/event0");
        expect(stdout.value).toContain("event1 devnode=/dev/input/event1");

        expect(stdout.value).toContain("LIBUDEV_INPUT_ID_SMOKE_OK");
        expect(stdout.value).not.toContain("FAIL");
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );
});
