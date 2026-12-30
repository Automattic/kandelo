import { expect, it } from "vitest";
import { NodeComputer } from "../../../../host/src/owner/node/computer";
import { signalExitStatus } from "../../../../host/src/program/trap-signals";
import { tryResolveRootfsArtifact } from "../../../../host/test/support/rootfs-artifact";

const hasRootfs = tryResolveRootfsArtifact() !== null;
const SIGTERM = 15;

it.skipIf(!hasRootfs)("runs standalone kill from the base image", async () => {
  const host = new NodeComputer();
  try {
    await host.start({ from: "default" });
    const sleeper = await host.spawn("/bin/sleep", ["sleep", "30"]);
    const target = String(sleeper.pid);
    const probe = await host.spawn("/bin/kill", ["kill", "-0", target]);
    await expect(probe.exit).resolves.toBe(0);
    const signal = await host.spawn("/bin/kill", ["kill", "-s", "TERM", target]);
    await expect(signal.exit).resolves.toBe(0);
    await expect(sleeper.exit).resolves.toBe(signalExitStatus(SIGTERM));
    const exited = await host.spawn("/bin/kill", ["kill", "-0", target]);
    await expect(exited.exit).resolves.toBe(1);
  } finally {
    await host.destroy();
  }
}, 45_000);
