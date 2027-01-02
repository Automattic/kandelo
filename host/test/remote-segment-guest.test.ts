import { readFileSync } from "node:fs";
import { MessageChannel } from "node:worker_threads";
import { describe, expect, it, vi } from "vitest";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";

async function minimalImage(): Promise<Uint8Array> {
  // Plain image bytes; the kernel worker owns the live filesystem.
  const fs = KandeloImageFs.create();
  for (const dir of ["/etc", "/tmp", "/root"]) fs.mkdir(dir, 0o755);
  fs.writeFile("/etc/hosts", new TextEncoder().encode("127.0.0.1 localhost\n"), 0o644);
  return fs.saveImage();
}
function fixture(): ArrayBuffer {
  return new Uint8Array(readFileSync(new URL("./fixtures/udp-state-observation.wasm", import.meta.url))).buffer;
}

describe("ordinary guest UDP state in dedicated Node kernel workers", () => {
  it("carries a guest's LAN broadcast to every computer in a session", async () => {
    let stderr = "";
    const outputs = new Map<string, string>();
    const image = await minimalImage();
    const computer = () => {
      const key = `m${outputs.size}`; outputs.set(key, "");
      return { key, host: new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024,
        onStdout: (_pid, bytes) => { outputs.set(key, outputs.get(key)! + new TextDecoder().decode(bytes)); },
        onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      }) };
    };
    const probe = new Uint8Array(readFileSync(new URL("./fixtures/udp-broadcast-observation.wasm", import.meta.url))).buffer;
    const [hosting, announcer, other] = [computer(), computer(), computer()];
    const all = [hosting, announcer, other];
    try {
      for (const each of all) await each.host.start({ from: image });
      await internals(hosting.host).hostRemoteNetwork();
      for (const joiner of [announcer, other]) {
        const { port1, port2 } = new MessageChannel();
        await Promise.all([
          internals(joiner.host).joinRemoteNetwork({ port: port2, maxPayload: 1200, maxControlBytes: 65536 }),
          internals(hosting.host).attachRemotePeer({ port: port1, maxPayload: 1200, maxControlBytes: 65536 }),
        ]);
      }
      // Every computer listens, the announcing one included: Linux loops a
      // broadcast back to its sender's own sockets.
      const listening = all.map((each) => each.host.spawn(probe, ["udp-broadcast-observation", "listen", "2342", "2"]).then(({ exit }) => exit));
      await vi.waitFor(async () => expect((await internals(hosting.host).remoteNetworkSnapshot()).bindings.filter((binding) => binding.port === 2342)).toHaveLength(3));
      await vi.waitFor(async () => expect((await internals(announcer.host).remoteNetworkSnapshot()).bindings.some((binding) => binding.address === "10.89.0.2" && binding.port === 2342)).toBe(true));
      // Both broadcast addresses: the limited one, and the session's subnet.
      expect(await (await announcer.host.spawn(probe, ["udp-broadcast-observation", "announce", "2342", "lan-game"])).exit).toBe(0);
      expect(await (await announcer.host.spawn(probe, ["udp-broadcast-observation", "announce", "2342", "subnet-game", "10.89.0.255"])).exit).toBe(0);
      expect(await Promise.all(listening)).toEqual([0, 0, 0]);
      expect(stderr).toBe("");
      for (const each of all) {
        expect(outputs.get(each.key)).toContain("heard lan-game from 10.89.0.2");
        expect(outputs.get(each.key)).toContain("heard subnet-game from 10.89.0.2");
      }
    } finally { await Promise.all(all.map((each) => each.host.destroy())); }
  }, 60_000);

  it("reports each interface's address, netmask and broadcast address through getifaddrs", async () => {
    const outputs = ["", ""];
    let stderr = "";
    const image = await minimalImage();
    const [hosting, joiner] = outputs.map((_, index) => new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024,
      onStdout: (_pid, bytes) => { outputs[index] += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); } }));
    const probe = new Uint8Array(readFileSync(new URL("./fixtures/interface-observation.wasm", import.meta.url))).buffer;
    try {
      await Promise.all([hosting, joiner].map((host) => host!.start({ from: image })));
      // Outside any network the interface exists but is down, with no address.
      expect(await (await joiner.spawn(probe, ["interface-observation"])).exit).toBe(0);
      expect(outputs[1]).toBe(
        "lo flags=0x49 addr=127.0.0.1 netmask=255.0.0.0 broadcast=-\n" +
        "eth0 flags=0 addr=- netmask=- broadcast=-\n" +
        "lo flags=0x49 addr=::1 netmask=ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff broadcast=-\n");
      outputs[1] = "";
      await internals(hosting).hostRemoteNetwork();
      const { port1, port2 } = new MessageChannel();
      await Promise.all([
        internals(joiner).joinRemoteNetwork({ port: port2, maxPayload: 1200, maxControlBytes: 65536 }),
        internals(hosting).attachRemotePeer({ port: port1, maxPayload: 1200, maxControlBytes: 65536 }),
      ]);
      expect(await (await joiner.spawn(probe, ["interface-observation"])).exit).toBe(0);
      expect(outputs[1]).toContain("eth0 flags=0x43 addr=10.89.0.2 netmask=255.255.255.0 broadcast=10.89.0.255\n");
      expect(await (await hosting.spawn(probe, ["interface-observation"])).exit).toBe(0);
      expect(outputs[0]).toContain("eth0 flags=0x43 addr=10.89.0.1 netmask=255.255.255.0 broadcast=10.89.0.255\n");
      // Multicast can leave from this computer's address, and from no other.
      for (const [address, errno] of [["10.89.0.1", 0], ["10.89.0.2", 99]] as const) {
        outputs[0] = "";
        expect(await (await hosting.spawn(probe, ["interface-observation", "multicast", address])).exit).toBe(0);
        expect(outputs[0]).toBe(`multicast errno=${errno}\n`);
      }
      expect(stderr).toBe("");
    } finally { await Promise.all([hosting.destroy(), joiner.destroy()]); }
  }, 30_000);

  it("reports the internet egress as a NAT link that carries no UDP", async () => {
    let output = "", stderr = "";
    const probe = new Uint8Array(readFileSync(new URL("./fixtures/interface-observation.wasm", import.meta.url))).buffer;
    const computer = new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024, enableTcpNetwork: true,
      onStdout: (_pid, bytes) => { output += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); } });
    try {
      await computer.start({ from: await minimalImage() });
      expect(await (await computer.spawn(probe, ["interface-observation"])).exit).toBe(0);
      expect(output).toContain("eth0 flags=0x43 addr=10.0.2.15 netmask=255.255.255.0 broadcast=10.0.2.255\n");
      output = "";
      // The route exists and the gateway on it cannot deliver UDP.
      expect(await (await computer.spawn(probe, ["interface-observation", "send", "192.0.2.1"])).exit).toBe(0);
      expect(output).toBe("send errno=113\n");
      expect(stderr).toBe("");
    } finally { await computer.destroy(); }
  }, 30_000);

  const fbdoom = tryResolveBinary("programs/fbdoom/fbdoom.wasm");
  it.skipIf(!fbdoom)("finds a Doom server on another computer through the session's LAN search", async () => {
    let searchOutput = "", serverOutput = "";
    const image = await minimalImage();
    const decode = (bytes: Uint8Array) => new TextDecoder().decode(bytes);
    const server = new NodeComputer({ maxProgramMemoryBytes: 1024 * 1024 * 1024,
      onStdout: (_pid, bytes) => { serverOutput += decode(bytes); }, onStderr: (_pid, bytes) => { serverOutput += decode(bytes); } });
    const searcher = new NodeComputer({ maxProgramMemoryBytes: 1024 * 1024 * 1024,
      onStdout: (_pid, bytes) => { searchOutput += decode(bytes); }, onStderr: (_pid, bytes) => { searchOutput += decode(bytes); } });
    try {
      await Promise.all([server.start({ from: image.slice() }), searcher.start({ from: image.slice() })]);
      await internals(server).hostRemoteNetwork();
      const { port1, port2 } = new MessageChannel();
      await Promise.all([
        internals(searcher).joinRemoteNetwork({ port: port2, maxPayload: 1200, maxControlBytes: 65536 }),
        internals(server).attachRemotePeer({ port: port1, maxPayload: 1200, maxControlBytes: 65536 }),
      ]);
      const doom = new Uint8Array(readFileSync(fbdoom!)).buffer;
      // A dedicated server and a LAN search both run before Doom needs a WAD.
      void server.spawn(doom, ["fbdoom", "-dedicated"], { env: ["HOME=/root"] }).then(({ exit }) => exit);
      await vi.waitFor(async () => expect((await internals(searcher).remoteNetworkSnapshot()).bindings.some((binding) => binding.address === "10.89.0.1" && binding.port === 2342)).toBe(true), { timeout: 15_000 });
      const searched = await (await searcher.spawn(doom, ["fbdoom", "-localsearch"], { env: ["HOME=/root"] })).exit;
      expect(searched, searchOutput).toBe(0);
      expect(searchOutput, serverOutput).toMatch(/10\.89\.0\.1 .*Unnamed server/);
      expect(searchOutput).toContain("1 server(s) found.");
    } finally { await Promise.all([server.destroy(), searcher.destroy()]); }
  }, 60_000);

  it("starts a session on running computers and reaches a guest that was already listening", async () => {
    let stderr = "", serverOutput = "", clientOutput = "";
    // Neither computer boots with a session: a person creates and joins one
    // on computers that are already running programs.
    const server = new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024,
      onStdout: (_pid, bytes) => { serverOutput += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    });
    const client = new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024,
      onStdout: (_pid, bytes) => { clientOutput += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    });
    try {
      await Promise.all([server.start({ from: await minimalImage() }), client.start({ from: await minimalImage() })]);
      expect((await internals(server).remoteNetworkSnapshot()).state).toBe("offline");
      // The guest binds 0.0.0.0:9001 before any session exists.
      const received = server.spawn(fixture(), ["udp-state-observation", "server", "10.89.0.2"]).then(({ exit }) => exit);
      await new Promise((resolve) => setTimeout(resolve, 300));
      expect(await internals(server).hostRemoteNetwork()).toBe("10.89.0.1");
      const { port1, port2 } = new MessageChannel();
      const [assigned] = await Promise.all([
        internals(client).joinRemoteNetwork({ port: port2, maxPayload: 32, maxControlBytes: 65536 }),
        internals(server).attachRemotePeer({ port: port1, maxPayload: 32, maxControlBytes: 65536 }),
      ]);
      expect(assigned).toBe("10.89.0.2");
      await vi.waitFor(async () => expect((await internals(client).remoteNetworkSnapshot()).bindings.some((binding) => binding.port === 9001)).toBe(true));
      const sent = client.spawn(fixture(), ["udp-state-observation", "client", "10.89.0.1", "32"]).then(({ exit }) => exit);
      expect(await Promise.all([received, sent])).toEqual([0, 0]);
      expect(stderr).toBe("");
      expect(serverOutput).toContain("received hello and replied");
      expect(clientOutput).toContain("received remote reply");
      await internals(client).leaveRemoteNetwork();
      expect(await internals(client).remoteNetworkSnapshot()).toMatchObject({ state: "offline", address: null });
      await vi.waitFor(async () => expect((await internals(server).remoteNetworkSnapshot()).members).toHaveLength(1));
    } finally { await Promise.all([server.destroy(), client.destroy()]); }
  }, 30_000);

  it("delivers a real guest datagram and reply between independent Node computers", async () => {
    let stderr = "", serverOutput = "", clientOutput = "";
    const server = new NodeComputer({
      maxProgramMemoryBytes: 256 * 1024 * 1024,
      onStdout: (_pid, bytes) => { serverOutput += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    }, {
      remoteNetwork: { role: "host" },
    });
    const { port1, port2 } = new MessageChannel();
    const client = new NodeComputer({
      maxProgramMemoryBytes: 256 * 1024 * 1024,
      onStdout: (_pid, bytes) => { clientOutput += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    }, {
      remoteNetwork: { role: "joiner", peer: { port: port2, maxPayload: 32, maxControlBytes: 65536 } },
    });
    try {
      await server.start({ from: await minimalImage() });
      await Promise.all([internals(server).attachRemotePeer({ port: port1, maxPayload: 32, maxControlBytes: 65536 }), client.start({ from: await minimalImage() })]);
      const received = server.spawn(fixture(), ["udp-state-observation", "server", "10.89.0.2"]).then(({ exit }) => exit);
      await vi.waitFor(async () => expect((await internals(client).remoteNetworkSnapshot()).bindings.some((binding) => binding.port === 9001)).toBe(true));
      const sent = client.spawn(fixture(), ["udp-state-observation", "client", "10.89.0.1", "32"]).then(({ exit }) => exit);
      expect(await Promise.all([received, sent])).toEqual([0, 0]);
      expect(stderr).toBe("");
      expect(serverOutput).toContain("received hello and replied");
      expect(clientOutput).toContain("received remote reply");
    } finally { await Promise.all([server.destroy(), client.destroy()]); }
  }, 30_000);

  it("preserves unreachable, refused, and segment binding exhaustion errnos in guest libc", async () => {
    let stdout = "", stderr = "";
    const computer = new NodeComputer({
      maxProgramMemoryBytes: 256 * 1024 * 1024,
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    }, {
      remoteNetwork: { role: "host" },
    });
    try {
      await computer.start({ from: await minimalImage() });
      const exit = await (await computer.spawn(fixture(), ["udp-state-observation", "errors"])).exit;
      expect({ exit, stderr }).toEqual({ exit: 0, stderr: "" });
      expect(stdout).toContain("UDP preserves unreachable, refused, and buffer exhaustion errnos");
    } finally { await computer.destroy(); }
  }, 30_000);

  it("reports the next queued datagram size through FIONREAD", async () => {
    let stdout = "", stderr = "";
    const computer = new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024,
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    });
    try {
      await computer.start({ from: await minimalImage() });
      const exit = await (await computer.spawn(fixture(), ["udp-state-observation"])).exit;
      expect({ exit, stderr }).toEqual({ exit: 0, stderr: "" });
      expect(stdout).toContain("FIONREAD reports the next datagram without consuming it");
    } finally { await computer.destroy(); }
  }, 30_000);

  it("preserves the owned UDP source through fork and restores wildcard on disconnect", async () => {
    let stderr = "";
    const server = new NodeComputer({
      maxProgramMemoryBytes: 256 * 1024 * 1024,
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    }, {
      remoteNetwork: { role: "host" },
    });
    const { port1, port2 } = new MessageChannel();
    const joiner = new NodeComputer({
      maxProgramMemoryBytes: 256 * 1024 * 1024,
    }, {
      remoteNetwork: { role: "joiner", peer: { port: port2, maxPayload: 65507, maxControlBytes: 65536 } },
    });
    try {
      await server.start({ from: await minimalImage() });
      await Promise.all([
        internals(server).attachRemotePeer({ port: port1, maxPayload: 65507, maxControlBytes: 65536 }),
        joiner.start({ from: await minimalImage() }),
      ]);
      expect((await internals(joiner).remoteNetworkSnapshot()).address).toBe("10.89.0.2");
      const exit = await (await server.spawn(fixture(), ["udp-state-observation", "route", "10.89.0.2", "10.89.0.1"])).exit;
      expect({ exit, stderr }).toEqual({ exit: 0, stderr: "" });
    } finally { await Promise.all([server.destroy(), joiner.destroy()]); }
  }, 30_000);
});
