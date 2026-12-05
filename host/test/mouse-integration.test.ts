import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "./centralized-test-helper";

const program = tryResolveBinary("programs/mousetest.wasm");

describe.skipIf(program === null)("mouse integration", () => {
  it.each(["individual", "batched"])("/dev/input/mice delivers %s PS/2 packets in order", async (delivery) => {
    const events = [
      { dx: 3, dy: 5, buttons: 0x00, packet: "pkt 08 3 5" },
      { dx: -2, dy: -7, buttons: 0x00, packet: "pkt 38 -2 -7" },
      { dx: 0, dy: 0, buttons: 0x01, packet: "pkt 09 0 0" },
    ];
    const decoder = new TextDecoder();
    let stdout = "";
    let stderr = "";
    let injected = false;
    const result = await runCentralizedProgram({
      programPath: program!,
      argv: ["mousetest", String(events.length)],
      timeout: 10_000,
      onKernelReady(kernel) {
        kernel.setOutputCallbacks({
          onStdout(bytes) {
            stdout += decoder.decode(bytes);
            if (!injected && stdout.includes("ready\n")) {
              injected = true;
              if (delivery === "batched") kernel.injectMouseEventBatch(events);
              else for (const { dx, dy, buttons } of events) kernel.injectMouseEvent(dx, dy, buttons);
            }
          },
          onStderr(bytes) { stderr += decoder.decode(bytes); },
        });
      },
    });
    expect(result.exitCode, stdout + stderr).toBe(0);
    expect(stderr).toBe("");
    expect(stdout.trimEnd().split("\n")).toEqual(["ready", ...events.map(event => event.packet)]);
  });
});
