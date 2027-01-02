import { readFileSync } from "node:fs";
import { createServer } from "node:net";
import { NodeComputer } from "../../src/owner/node/computer";

// Occupy only an OS-assigned port owned by this fixture. Neither the baseline
// nor the fixed run can publish onto a user's or another agent's server.
const guard = createServer();
await new Promise<void>((resolve, reject) => {
  guard.once("error", reject);
  guard.listen(0, "127.0.0.1", resolve);
});
const port = (guard.address() as import("node:net").AddressInfo).port;
const bytes = new Uint8Array(readFileSync(new URL("./offline-listener.wasm", import.meta.url))).buffer;
// The host hears after the guest that the port is taken, and says so from the
// kernel's Worker. Without waiting for it, the computers could end first.
const refused = new Promise<void>((resolve) => {
  const write = process.stderr.write.bind(process.stderr) as (...all: unknown[]) => boolean;
  process.stderr.write = ((...all: unknown[]) => {
    if (String(all[0]).includes("EADDRINUSE")) resolve();
    return write(...all);
  }) as typeof process.stderr.write;
});
const computers: NodeComputer[] = [];
const exits: Promise<number>[] = [];
const pids: number[] = [];
try {
  // Both guest listeners remain live at the readiness barrier, even though
  // a program outside Kandelo (this Node process) owns the host port.
  for (let index = 0; index < 2; index++) {
    let ready!: () => void;
    const listening = new Promise<void>(resolve => { ready = resolve; });
    let output = "";
    const network = {
      none: {},
      outbound: { enableTcpNetwork: true },
      offline: {}, // An internal option, below.
      // The guard owns the port, so the attempt to publish it fails.
      published: { publishTcpListeners: true },
    }[process.argv[2]!];
    const host = new NodeComputer({
      ...network,
      onStdout: (_pid, data) => {
        output += new TextDecoder().decode(data);
        if (output.includes("READY\n")) ready();
      },
    }, { offlineEgressLink: process.argv[2] === "offline" });
    computers.push(host);
    await host.start({ from: "host" });
    const exit = host.spawn(bytes.slice(0), ["offline-listener", String(port)], {
      stdin: "open",
    }).then(({ pid, exit }) => { pids[index] = pid; return exit; });
    exits.push(exit);
    await Promise.race([listening, exit.then(code => { throw new Error(`exited before listen: ${code}`); })]);
  }
  if (process.argv[2] === "published") await refused;
  computers.forEach((host, index) => host.setStdinData(pids[index], new Uint8Array([1])));
  const codes = await Promise.all(exits);
  if (codes.some(code => code !== 0)) throw new Error(`guest exits: ${codes}`);
  console.log(JSON.stringify({ listeners: 2, overlapping: true, guestPort: port, exits: codes }));
} finally {
  await Promise.all(computers.map(host => host.destroy()));
  await new Promise<void>(resolve => guard.close(() => resolve()));
}
