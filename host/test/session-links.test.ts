import { MessageChannel } from "node:worker_threads";
import { afterEach, describe, expect, it, vi } from "vitest";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { remoteUdpPayloadLimit, SegmentPortBridge } from "../src/networking/remote-segment-port";
import { link, SessionRoom, smallImage } from "./support/session-room";

const owned: { close(): unknown }[] = [];
afterEach(async () => { for (const resource of owned.splice(0).reverse()) await resource.close(); });

async function room(count: number) {
  const result = await SessionRoom.open(count);
  owned.push(result);
  return result;
}

describe("a computer's session", () => {
  it("can be left and joined again, by a new address", async () => {
    const { hosts: [host, joiner] } = await room(2);
    expect(await internals(joiner!).remoteNetworkSnapshot()).toMatchObject({
      state: "joined", address: "10.89.0.2", lastDisconnect: null,
      members: [{ address: "10.89.0.1", hostname: "host" }, { address: "10.89.0.2", hostname: "peer-2" }],
    });
    await internals(joiner!).leaveRemoteNetwork();
    expect(await internals(joiner!).remoteNetworkSnapshot()).toMatchObject({ state: "offline", address: null, members: [] });
    await vi.waitFor(async () => expect((await internals(host!).remoteNetworkSnapshot()).members).toHaveLength(1));
    expect(await link(host!, joiner!)).toBe("10.89.0.3");
  }, 30_000);

  it("ends for everyone when its host leaves, and says so", async () => {
    const { hosts } = await room(3);
    await internals(hosts[0]!).leaveRemoteNetwork();
    for (const joiner of hosts.slice(1)) {
      await vi.waitFor(async () => expect(await internals(joiner).remoteNetworkSnapshot()).toMatchObject({
        state: "offline", address: null, lastDisconnect: "the local segment closed",
      }));
    }
    expect(await internals(hosts[0]!).remoteNetworkSnapshot()).toMatchObject({ state: "offline", lastDisconnect: null });
  }, 30_000);

  it("is one at a time, and only its host takes members", async () => {
    const { hosts: [host, joiner] } = await room(2);
    const outside = new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024 });
    owned.push({ close: () => outside.destroy() });
    await outside.start({ from: await smallImage() });
    const peer = () => ({ port: new MessageChannel().port1, maxPayload: 1200, maxControlBytes: 65536 });
    await expect(internals(host!).hostRemoteNetwork()).rejects.toThrow(/already in a network session/);
    await expect(internals(host!).joinRemoteNetwork(peer())).rejects.toThrow(/already in a network session/);
    await expect(internals(joiner!).joinRemoteNetwork(peer())).rejects.toThrow(/already in a network session/);
    for (const computer of [joiner!, outside]) {
      await expect(internals(computer).attachRemotePeer(peer())).rejects.toThrow(/only a hosting computer/);
    }
    // Nobody answers this one, so it waits until it is called off.
    const joining = internals(outside).joinRemoteNetwork(peer());
    const cancelled = expect(joining).rejects.toThrow(/the join was cancelled/);
    await vi.waitFor(async () => expect((await internals(outside).remoteNetworkSnapshot()).state).toBe("joining"));
    await internals(outside).leaveRemoteNetwork();
    await cancelled;
  }, 30_000);
});

describe("a link to another computer", () => {
  it("carries datagrams of the size that its channel allows", () => {
    expect(remoteUdpPayloadLimit(0)).toBe(65507);
    expect(remoteUdpPayloadLimit(Infinity)).toBe(65507);
    expect(remoteUdpPayloadLimit(65536)).toBe(65507);
    expect(remoteUdpPayloadLimit(1024)).toBe(1008);
    expect(remoteUdpPayloadLimit(16)).toBe(0);
    expect(() => remoteUdpPayloadLimit(15)).toThrow();
  });

  function bridges() {
    const { port1, port2 } = new MessageChannel();
    const sender = new SegmentPortBridge({ port: port1, maxPayload: 65507, maxControlBytes: 65536 });
    const receiver = new SegmentPortBridge({ port: port2, maxPayload: 65507, maxControlBytes: 65536 });
    owned.push(sender, receiver);
    return { sender, receiver, port2 };
  }

  it("owns transferred bytes and stops after 128 unreleased frames", async () => {
    const { sender, receiver } = bridges();
    const delivered: Uint8Array[] = []; const releases: (() => void)[] = [];
    receiver.onFrame((_kind, frame, release) => { delivered.push(frame); releases.push(release); });
    const frame = new Uint8Array(20).fill(42);
    for (let i = 0; i < 128; i++) expect(sender.send("udp", frame)).toBe(true);
    expect(sender.send("udp", frame)).toBe(false);
    expect(frame.byteLength).toBe(20);
    frame.fill(0);
    await vi.waitFor(() => expect(delivered).toHaveLength(128));
    expect(delivered[0]).toEqual(new Uint8Array(20).fill(42));
    const writable = vi.fn(); sender.onWritable(writable);
    releases[0]!();
    await vi.waitFor(() => expect(writable).toHaveBeenCalledOnce());
    expect(sender.send("udp", frame)).toBe(true);
  });

  it("also stops at the one MiB byte budget and closes on forged acknowledgements", async () => {
    const { sender, receiver, port2 } = bridges();
    receiver.onFrame(() => {});
    const frame = new Uint8Array(65523);
    for (let i = 0; i < 16; i++) expect(sender.send("udp", frame)).toBe(true);
    expect(sender.send("udp", frame)).toBe(false);
    const closed = vi.fn(); sender.onClose(closed);
    port2.postMessage({ type: "ack", sequence: 999999 });
    await vi.waitFor(() => expect(closed).toHaveBeenCalledOnce());
    expect(sender.send("udp", frame)).toBe(false);
  });
});
