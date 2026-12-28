/**
 * The links of a machine's network session.
 *
 * The kernel has the session itself (`crates/runtime-core/src/session`):
 * addresses, names, ports, datagrams and connections. Here its frames are
 * carried to the other machines and back, over one MessagePort each.
 */
import { ERRNO } from "../generated/abi";
import { MAX_TCP_DATA_BYTES, SegmentPortBridge, TCP_HEADER_BYTES, type FrameKind, type RemoteSegmentInit, type RemoteSegmentPeer } from "./remote-segment-port";

/** What this machine's session is doing, as the UI may show it. */
export interface RemoteSessionSnapshot {
  state: "offline" | "hosting" | "joining" | "joined";
  /** Why the last session ended on its own (the host left, the link failed). */
  lastDisconnect: string | null;
  address: string | null;
  members: { address: string; hostname: string; maxPayload: number }[];
  bindings: { address: string; port: number; endpoint: string }[];
  tcpListeners: { address: string; port: number; endpoint: string }[];
  /** Broadcasts this forwarding host dropped for exceeding a member's budget. */
  droppedBroadcasts: number;
}

/** A `kernel_session_*` export and its arguments. */
export type SessionChange =
  | ["kernel_session_host"] | ["kernel_session_leave"]
  | ["kernel_session_join" | "kernel_session_attach", link: number, maxPayload: number, maxTcpData: number];

export interface SessionAnswer {
  /** What the change answered; errors are negative errnos. */
  status: number;
  /** 0 if programs can look up the members' names. */
  names: number;
  snapshot: RemoteSessionSnapshot;
}

/** The kernel Worker's side of the session. */
export interface SessionKernel {
  changeSession(change?: SessionChange): Promise<SessionAnswer>;
  /** `taken` runs once the kernel has the frame. */
  linkFrame(link: number, kind: number, frame: Uint8Array, taken: () => void): void;
  linkWritable(): void;
  linkClosed(link: number, reason: string): void;
}

/** `runtime_core::session::FrameKind`, by number. */
const FRAME_KINDS: readonly FrameKind[] = ["control", "udp", "tcp"];

const ALREADY = "this machine is already in a network session";

export class SessionLinks {
  readonly #links = new Map<number, SegmentPortBridge>();
  #lastLink = 0;
  #joining: { resolve: (address: string) => void; reject: (error: Error) => void } | undefined;

  constructor(private readonly kernel: SessionKernel) {}

  /** Start as the configuration says, before any program runs. */
  async start(config: RemoteSegmentInit | undefined): Promise<void> {
    if (config === undefined) await this.snapshot();
    else if (config.role === "host") await this.host();
    else if (config.role === "joiner") await this.join(config.peer);
    else throw new Error("invalid remote segment role");
  }

  /** Whoever hears of a change can also look up the names it brings. */
  async #change(change?: SessionChange): Promise<SessionAnswer> {
    const answer = await this.kernel.changeSession(change);
    if (answer.names !== 0) {
      throw new Error(`the names of the session could not be written: errno ${-answer.names}`);
    }
    return answer;
  }

  async snapshot(): Promise<RemoteSessionSnapshot> { return (await this.#change()).snapshot; }

  /** Start a session with this machine as its host. Resolves with its address. */
  async host(): Promise<string> {
    const { status, snapshot } = await this.#change(["kernel_session_host"]);
    if (status !== 0) throw new Error(ALREADY);
    return snapshot.address!;
  }

  /** Join a session over the link to its host. Resolves with the address. */
  async join(peer: RemoteSegmentPeer): Promise<string> {
    const link = this.#open(peer);
    const { status } = await this.#change(["kernel_session_join", link, ...this.#limits(peer)]);
    if (status !== 0) {
      this.close(link, "the link was not used");
      throw new Error(status === -ERRNO.ENETUNREACH ? "the remote segment hello could not be admitted" : ALREADY);
    }
    return new Promise((resolve, reject) => {
      this.#joining = { resolve, reject };
      // The answer may have come before anyone waited for it.
      void this.snapshot().then((snapshot) => this.changed(snapshot), reject);
    });
  }

  /** Let the machine at the other end of a link join. Resolves with its number. */
  async attach(peer: RemoteSegmentPeer): Promise<number> {
    const link = this.#open(peer);
    const { status } = await this.#change(["kernel_session_attach", link, ...this.#limits(peer)]);
    if (status >= 0) return status;
    this.close(link, "the link was not used");
    throw new Error(status === -ERRNO.EOPNOTSUPP
      ? "only a hosting computer can attach remote peers" : "the remote segment is full");
  }

  async leave(): Promise<void> { await this.#change(["kernel_session_leave"]); }

  /** The address of a member that a name or a dotted address stands for. */
  async resolve(hostname: string): Promise<number> {
    const { address, members } = await this.snapshot();
    if (address === null) throw new Error("No Kandelo network session is connected");
    const member = members.find((entry) => entry.hostname === hostname || entry.address === hostname);
    if (member === undefined) throw new Error("HTTP destination is outside the Kandelo network");
    return member.address.split(".").reduce((value, part) => value * 256 + Number(part), 0);
  }

  /** The kernel sends a frame. `false` if the link is full. */
  send(link: number, kind: number, frame: Uint8Array): boolean {
    return this.#links.get(link)?.send(FRAME_KINDS[kind]!, frame) ?? false;
  }

  /** The kernel is done with a link. */
  close(link: number, reason: string): void {
    const bridge = this.#links.get(link);
    this.#links.delete(link);
    bridge?.close(reason);
  }

  /** The kernel's session began or ended, or got its address. */
  changed({ state, address, lastDisconnect }: RemoteSessionSnapshot): void {
    const joining = this.#joining;
    if (state === "joining") return;
    this.#joining = undefined;
    if (state === "joined") joining?.resolve(address!);
    else {
      joining?.reject(new Error(lastDisconnect === null
        ? "the join was cancelled" : `remote segment disconnected: ${lastDisconnect}`));
    }
  }

  /** The machine is going away. */
  dispose(): void {
    for (const link of [...this.#links.keys()]) this.close(link, "the machine ended");
    this.#joining?.reject(new Error("the join was cancelled"));
    this.#joining = undefined;
  }

  #open(peer: RemoteSegmentPeer): number {
    let bridge: SegmentPortBridge;
    try {
      bridge = new SegmentPortBridge(peer);
    } catch (error) {
      peer.port.close();
      throw error;
    }
    const link = ++this.#lastLink;
    this.#links.set(link, bridge);
    bridge.onFrame((kind, frame, release) => {
      this.kernel.linkFrame(link, FRAME_KINDS.indexOf(kind), frame, release);
    });
    bridge.onWritable(() => this.kernel.linkWritable());
    bridge.onClose((reason) => {
      if (this.#links.delete(link)) this.kernel.linkClosed(link, reason);
    });
    return link;
  }

  #limits({ maxPayload, maxControlBytes }: RemoteSegmentPeer): [maxPayload: number, maxTcpData: number] {
    return [maxPayload, Math.min(MAX_TCP_DATA_BYTES, maxControlBytes - TCP_HEADER_BYTES)];
  }
}
