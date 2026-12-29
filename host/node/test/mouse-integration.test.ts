import { reportInput } from "../../test/support/machine-requests";
import { describe, expect, it } from "vitest";
import { HOST_INPUT_WIRE } from "../../src/generated/abi";
import { hostPointerRecord } from "../../web/src/input/host-input";
import { tryResolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

const program = tryResolveBinary("programs/mousetest.wasm");

describe.skipIf(program === null)("mouse integration", () => {
  it("/dev/input/mice delivers the pointer's motion and buttons in order", async () => {
    const { left } = HOST_INPUT_WIRE.pointerFlags;
    const move = (x: number, y: number, buttons = 0) => hostPointerRecord(
      { type: buttons ? "pointerdown" : "pointermove", buttons }, { x, y, width: 640, height: 400 });
    // The reader's cursor starts in the middle of the screen.
    const events = [move(323, 195), move(321, 202), move(321, 202, left), move(121, 202, left)];
    const packets = ["pkt 08 3 5", "pkt 38 -2 -7", "pkt 09 0 0", "pkt 19 -128 0", "pkt 19 -72 0"];
    let stdout = "";
    let stderr = "";
    let reported = false;
    const decoder = new TextDecoder();
    const result = await runCentralizedProgram({
      programPath: program!,
      argv: ["mousetest", String(packets.length)],
      timeout: 10_000,
      onKernelReady(kernel) {
        kernel.setOutputCallbacks({
          onStdout(bytes) {
            stdout += decoder.decode(bytes);
            if (!reported && stdout.includes("ready\n")) {
              reported = true;
              for (const event of events) void reportInput(kernel, event);
            }
          },
          onStderr(bytes) { stderr += decoder.decode(bytes); },
        });
      },
    });
    expect(result.exitCode, stdout + stderr).toBe(0);
    expect(stderr).toBe("");
    expect(stdout.trimEnd().split("\n")).toEqual(["ready", ...packets]);
  });
});
