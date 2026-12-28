/**
 * The links of a machine's network session.
 *
 * The kernel has the session itself (`crates/runtime-core/src/session`):
 * addresses, names, ports, datagrams and connections. Here its frames are
 * carried to the other machines and back, over one MessagePort each.
 */
import { ERRNO } from "../generated/abi";
import type { SharedPortMessage, SharedPorts } from "./host-tcp-service";
import type { GuestTcpConnectMessage, HostTcpServiceAddMessage, WhenListeningMessage } from "../kernel-protocol-shared";
import { MAX_TCP_DATA_BYTES, SegmentPortBridge, TCP_HEADER_BYTES, type FrameKind, type RemoteSegmentInit, type RemoteSegmentPeer, type SegmentPort } from "./remote-segment-port";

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

/** Main-thread requests about the machine's network. Shared by both worker protocols. */
export type RemoteNetworkMessage =
  | { type: "remote_network_attach"; requestId: number; peer: RemoteSegmentPeer }
  | { type: "remote_network_snapshot"; requestId: number }
  | { type: "remote_network_host"; requestId: number }
  | { type: "remote_network_join"; requestId: number; peer: RemoteSegmentPeer }
  | { type: "remote_network_leave"; requestId: number }
  | HostTcpServiceAddMessage | GuestTcpConnectMessage | WhenListeningMessage;

const REMOTE_NETWORK_MESSAGES = new Set([
  "remote_network_attach", "remote_network_snapshot", "remote_network_host",
  "remote_network_join", "remote_network_leave", "host_tcp_service_add",
  "guest_tcp_connect", "when_listening",
]);

/** What the requests need of the kernel Worker. */
interface NetworkedKernel {
  readonly sessionLinks: SessionLinks;
  connectToGuest(port: number, stream: SegmentPort): Promise<void>;
  whenListening(port: number): Promise<void>;
}

/**
 * Answer one network request in either kernel worker. Returns false when
 * `message` is none, so the entry keeps dispatching.
 */
export function handleRemoteNetworkMessage(
  kernel: () => NetworkedKernel,
  addService: (message: HostTcpServiceAddMessage) => number,
  ports: SharedPorts,
  message: { type: string },
  ready: boolean,
  respond: (requestId: number, result: unknown) => void,
  respondError: (requestId: number, error: string) => void,
): message is RemoteNetworkMessage | SharedPortMessage {
  if (message.type === "shared_port") {
    ports.take(message as SharedPortMessage);
    return true;
  }
  if (!REMOTE_NETWORK_MESSAGES.has(message.type)) return false;
  const request = message as RemoteNetworkMessage;
  const reject = (error: unknown) => respondError(request.requestId, error instanceof Error ? error.message : String(error));
  const transferredPort = "peer" in request ? request.peer.port
    : "servicePort" in request ? request.servicePort : undefined;
  if (!ready) {
    transferredPort?.close();
    reject(new Error("the kernel is not initialized"));
    return true;
  }
  const answer = async () => {
    switch (request.type) {
      case "remote_network_attach": return kernel().sessionLinks.attach(request.peer);
      case "remote_network_snapshot": return kernel().sessionLinks.snapshot();
      case "remote_network_host": return kernel().sessionLinks.host();
      case "remote_network_leave": await kernel().sessionLinks.leave(); return null;
      case "remote_network_join": return kernel().sessionLinks.join(request.peer);
      case "host_tcp_service_add": return addService(request);
      case "guest_tcp_connect": await kernel().connectToGuest(request.port, ports.open(request.stream)); return null;
      case "when_listening": await kernel().whenListening(request.port); return null;
    }
  };
  void answer().then((result) => respond(request.requestId, result), reject);
  return true;
}
