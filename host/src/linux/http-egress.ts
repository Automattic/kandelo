// SPDX-License-Identifier: GPL-2.0-or-later

import type { NetBackend } from "unkernel/node";
import { SyntheticHostAddresses } from "../networking/synthetic-addresses";
import { parseHostTcpServiceAddress, type HostTcpConnection } from "../networking/host-tcp-service";
import { validateSyntheticDnsHostname } from "../networking/hostname";
import { WebGateway, type WebGatewayOptions } from "../networking/web-gateway";
import type { GuestTcpPeer } from "../shared/types";
import type { FileAgent } from "./file-agent";
import { openAgentSocket } from "./agent-socket";
import { LINUX_HTTP_SERVICE_PORT, LINUX_SERVICE_ADDRESS } from "./protocol";

const SERVICE_ADDRESS = parseHostTcpServiceAddress(LINUX_SERVICE_ADDRESS);
const MAX_CONNECTIONS = 64;
const MAX_FLOWS_PER_AGENT = 16;
const CHUNK_BYTES = 16 * 1024;
const IDLE_TIMEOUT_MS = 60_000;

function netError(code: string): Error {
  return Object.assign(new Error("Linux HTTP(S) egress " + code), { code });
}

interface Grant {
  peer: GuestTcpPeer;
  address: Uint8Array;
  port: number;
}

function samePeer(a: GuestTcpPeer, b: GuestTcpPeer): boolean {
  return a.pid === b.pid && a.uid === b.uid && a.gid === b.gid;
}

/** Connects an authenticated local Kandelo agent socket to the fetch-backed
 * HTTP(S) transport. The service grants are consumed before any egress opens. */
export class LinuxHttpEgress {
  private readonly network: WebGateway;
  private readonly addresses = new SyntheticHostAddresses();
  private readonly grant = new Map<number, Grant>();
  private readonly active = new Map<HostTcpConnection, () => void>();
  /** What waits for a connection of the gateway to change. */
  private readonly waiting = new Map<number, () => void>();
  private next = 1;
  private stopped = false;
  /** The certificate that Linux programs have to trust. */
  readonly caCertificate: string;

  constructor(gateway: WebAssembly.Module, private readonly options?: WebGatewayOptions) {
    this.network = new WebGateway({ ...options, maxRequestBytes: 16 * 1024 * 1024 });
    this.network.changed = (id) => this.waiting.get(id)?.();
    this.caCertificate = this.network.start(gateway);
  }

  forAgent(agent: FileAgent, peer: GuestTcpPeer): NetBackend {
    const dispose = new Set<() => void>();
    return {
      lookup: async (name) => {
        try { validateSyntheticDnsHostname(name, this.options?.dnsAliases); }
        catch { throw netError("ENOTFOUND"); }
        return [this.addresses.resolve(name.toLowerCase()).join(".")];
      },
      connect: ({ host, port }, events) => {
        const address = Uint8Array.from(host.split("."), Number);
        const name = address.join(".") === host ? this.addresses.hostname(address) : undefined;
        if (name === undefined || (port !== 80 && port !== 443)) throw netError("ECONNREFUSED");
        if (this.stopped || dispose.size >= MAX_FLOWS_PER_AGENT || this.grant.size >= MAX_CONNECTIONS) {
          throw netError("ENOBUFS");
        }
        const id = this.next++;
        if (id > 0xffff_ffff) throw netError("ENOBUFS");
        this.grant.set(id, { peer, address: this.network.getaddrinfo(name), port });
        const preface = new Uint8Array(4);
        new DataView(preface.buffer).setUint32(0, id);
        const socket = openAgentSocket(agent, SERVICE_ADDRESS, LINUX_HTTP_SERVICE_PORT, events, () => {
          dispose.delete(socket.destroy);
          this.grant.delete(id);
        }, preface);
        dispose.add(socket.destroy);
        return socket;
      },
      close: () => { for (const destroy of dispose) destroy(); },
    };
  }

  accept(connection: HostTcpConnection): void {
    if (this.stopped || this.active.size >= MAX_CONNECTIONS) { connection.abort(); return; }
    const controller = new AbortController();
    const abort = () => { controller.abort(); connection.abort(); };
    this.active.set(connection, abort);
    void this.relay(connection, abort, controller.signal).finally(() => this.active.delete(connection)).catch(() => {});
  }

  close(): void {
    this.stopped = true;
    this.grant.clear();
    for (const abort of this.active.values()) abort();
  }

  private async relay(connection: HostTcpConnection, abort: () => void, signal: AbortSignal): Promise<void> {
    const input = connection.readable.getReader();
    const output = connection.writable.getWriter();
    let id: number | undefined;
    let graceful = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    function refresh() {
      clearTimeout(timer);
      timer = setTimeout(abort, IDLE_TIMEOUT_MS);
    }
    refresh();
    try {
      const prefix = new Uint8Array(4);
      let offset = 0;
      let extra: Uint8Array<ArrayBufferLike> | undefined;
      while (offset < prefix.length) {
        const { value, done } = await input.read();
        if (done) return;
        const size = Math.min(prefix.length - offset, value.length);
        prefix.set(value.subarray(0, size), offset);
        offset += size;
        extra = value.subarray(size);
      }
      const claim = new DataView(prefix.buffer).getUint32(0);
      const grant = this.grant.get(claim);
      if (!grant || !samePeer(grant.peer, connection.peer)) return;
      this.grant.delete(claim);
      id = claim;
      signal.throwIfAborted();
      this.network.connect(id, grant.address, grant.port);
      signal.addEventListener("abort", () => this.waiting.get(claim)?.());
      let uploadFailure: unknown;
      const upload = (async () => {
        if (extra?.length) this.network.send(claim, extra);
        for (;;) {
          const { value, done } = await input.read();
          if (done) return;
          refresh();
          this.network.send(claim, value);
        }
      })().catch(error => { uploadFailure = error; });
      try {
        for (;;) {
          signal.throwIfAborted();
          if (uploadFailure) throw uploadFailure;
          let bytes: Uint8Array;
          try { bytes = this.network.recv(claim, CHUNK_BYTES); }
          catch (error) {
            if ((error as { errno?: number }).errno !== 11) throw error;
            await new Promise<void>((resolve) => this.waiting.set(claim, resolve));
            continue;
          }
          if (!bytes.length) {
            await output.close();
            await upload;
            signal.throwIfAborted();
            if (uploadFailure) throw uploadFailure;
            graceful = true;
            return;
          }
          refresh();
          await output.write(bytes);
        }
      } finally {
        if (!graceful) connection.abort();
        await upload;
      }
    } finally {
      clearTimeout(timer);
      if (id !== undefined) {
        this.waiting.delete(id);
        this.network.close(id);
      }
      if (!graceful) connection.abort();
      input.releaseLock();
      output.releaseLock();
    }
  }
}
