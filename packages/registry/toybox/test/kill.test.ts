import { expect, it } from "vitest";
import { NodeKernelHost } from "../../../../host/src/node-kernel-host";
import { signalExitStatus } from "../../../../host/src/trap-signals";
import { tryResolveRootfsArtifact } from "../../../../host/test/support/rootfs-artifact";

const hasRootfs = tryResolveRootfsArtifact() !== null;
const SIGTERM = 15;

it.skipIf(!hasRootfs)("runs standalone kill from the base image", async () => {
  const host = new NodeKernelHost();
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
