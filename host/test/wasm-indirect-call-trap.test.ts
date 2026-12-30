import { beforeAll, expect, it } from "vitest";
import { NodeComputer } from "../src/owner/node/computer";
import { SIGILL, signalExitStatus } from "../src/program/trap-signals";
import { indirectCallTrapImage } from "./support/indirect-call-trap-image";

let image: Uint8Array;
beforeAll(async () => {
  image = await indirectCallTrapImage();
}, 240_000);

it("shows the start of the computer and a terminal-only indirect call trap in guest dmesg", async () => {
  let log = "";
  const host = new NodeComputer({
    onStdout: (_pid, bytes) => { log += new TextDecoder().decode(bytes); },
  });
  try {
    await host.start({ from: image });
    const probe = "/bin/indirect-call-trap-test";
    const pipe = await host.spawn(probe, [probe]);
    expect(await pipe.exit).toBe(0);
    const tty = await host.spawn(probe, [probe], { pty: true });
    expect(await tty.exit).toBe(signalExitStatus(SIGILL));
    const unreachable = await host.spawn(probe, [probe, "unreachable"]);
    expect(await unreachable.exit).toBe(signalExitStatus(SIGILL));

    const dmesg = await host.spawn("/bin/dmesg", ["dmesg", "-r"]);
    expect(await dmesg.exit).toBe(0);
    expect(log).toMatch(/^<6>\[ +\d+\.\d{6}\] kernel ABI \d+, /m);
    expect(log).toMatch(RegExp(`^<6>\\[ +\\d+\\.\\d{6}\\] rootfs: mounted VFS image of ${image.byteLength} bytes, `, "m"));
    expect(log).toMatch(RegExp(
      `process ${tty.pid} killed by signal 4 \\(SIGILL\\): Wasm indirect call trap \\((?:null table entry or )?signature mismatch\\)`,
    ));
    expect(log.split("Wasm indirect call trap")).toHaveLength(2);
    expect(log).toMatch(RegExp(`process ${unreachable.pid} killed by signal 4 \\(SIGILL\\)$`, "m"));
    const dmesgOnTty = await host.spawn("/bin/dmesg", ["dmesg"], {
      pty: true, env: ["TERM=xterm"],
    });
    expect(await dmesgOnTty.exit).toBe(0);
  } finally {
    await host.destroy();
  }
}, 60_000);
