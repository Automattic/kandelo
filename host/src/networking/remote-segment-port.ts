/** Members of one session, the hosting computer included. */
export const MAX_MEMBERS = 32;
export const MAX_SEGMENT_CONTROL_BYTES = 64 * 1024;
/** The most data of one connection frame. */
export const MAX_TCP_DATA_BYTES = 16 * 1024;
// Headers of `crates/runtime-core/src/session/wire.rs`.
export const UDP_HEADER_BYTES = 16;
export const TCP_HEADER_BYTES = 24;
/** The first byte of a TCP frame. Control messages are JSON objects. */
export const TCP_MARKER = 0x54;
const IPV4_UDP_MAX_PAYLOAD = 65507;

/** The largest datagram that a link with messages of this size can carry. */
export function remoteUdpPayloadLimit(sctpMessageSize: number): number {
  if (sctpMessageSize === 0 || sctpMessageSize === Infinity) return IPV4_UDP_MAX_PAYLOAD;
  if (!Number.isSafeInteger(sctpMessageSize) || sctpMessageSize < UDP_HEADER_BYTES) {
    throw new Error("the peer SCTP message ceiling cannot carry a UDP frame");
  }
  return Math.min(IPV4_UDP_MAX_PAYLOAD, sctpMessageSize - UDP_HEADER_BYTES);
}

/** The native MessagePort methods shared by DOM and node:worker_threads. */
export interface SegmentPort {
  postMessage(value: unknown): void;
  postMessage(value: unknown, transfer: ArrayBuffer[]): void;
  addEventListener(type: string, listener: (event: any) => void): void;
  removeEventListener(type: string, listener: (event: any) => void): void;
  start(): void;
  close(): void;
}
export interface RemoteSegmentPeer {
  port: SegmentPort;
  maxPayload: number;
  maxControlBytes: number;
}
export type RemoteSegmentInit = { role: "host" } | { role: "joiner"; peer: RemoteSegmentPeer };

const MAX_PENDING_FRAMES = 128;
const MAX_PENDING_BYTES = 1024 * 1024;
export type FrameKind = "udp" | "control" | "tcp";
type FrameMessage = { type: FrameKind; sequence: number; frame: Uint8Array };
type PortMessage = FrameMessage | { type: "ack"; sequence: number } | { type: "close"; reason: string };

/**
 * Bound native-port ownership in each direction. Acknowledgements release
 * bridge storage, not remote application delivery. Excess inbound UDP drops.
 */
export class SegmentPortBridge {
  private readonly pending = new Map<number, number>();
  private pendingBytes = 0;
  private nextSequence = 1;
  private closed = false;
  private readonly frameListeners = new Set<(kind: FrameKind, frame: Uint8Array, release: () => void) => void>();
  private readonly writableListeners = new Set<() => void>();
  private readonly closeListeners = new Set<(reason: string) => void>();
  private closeReason = "the segment port closed";
  private readonly handleMessage = (event: { data: unknown }) => {
    if (this.closed) return;
    const message = event.data as PortMessage;
    if (!message || typeof message !== "object") { this.close("invalid segment port message"); return; }
    if (message.type === "close") { this.close(String(message.reason).slice(0, 512), false); return; }
    if (!Number.isSafeInteger(message.sequence) || message.sequence < 1) { this.close("invalid segment port sequence"); return; }
    if (message.type === "ack") {
      const bytes = this.pending.get(message.sequence);
      if (bytes === undefined) { this.close("unknown or duplicate segment port acknowledgement"); return; }
      this.pending.delete(message.sequence); this.pendingBytes -= bytes;
      for (const listener of [...this.writableListeners]) listener();
      return;
    }
    const limit = message.type === "udp" ? this.descriptor.maxPayload + UDP_HEADER_BYTES : this.descriptor.maxControlBytes;
    if ((message.type !== "udp" && message.type !== "control" && message.type !== "tcp") || !(message.frame instanceof Uint8Array)
      || !(message.frame.buffer instanceof ArrayBuffer) || message.frame.byteLength > limit
      || (message.type === "udp" && message.frame.byteLength < UDP_HEADER_BYTES)
      || (message.type === "tcp" && message.frame.byteLength < TCP_HEADER_BYTES)) {
      this.close("invalid or oversized segment port frame"); return;
    }
    let released = false;
    const release = () => {
      if (released || this.closed) return;
      released = true;
      this.descriptor.port.postMessage({ type: "ack", sequence: message.sequence });
    };
    if (!this.frameListeners.size) { this.close("the segment port has no frame consumer"); return; }
    try {
      for (const listener of [...this.frameListeners]) listener(message.type, message.frame, release);
    } catch (error) { this.close(`segment port frame failed: ${String(error)}`); }
  };
  private readonly handleMessageError = () => this.close("segment port deserialization failed");
  // Node emits close when the opposite worker or native port disappears.
  // Browser RTC lifecycle also closes explicitly through the proxy protocol.
  private readonly handlePortClose = () => this.close("the native segment port closed", false);

  constructor(readonly descriptor: RemoteSegmentPeer) {
    if (!Number.isInteger(descriptor.maxPayload) || descriptor.maxPayload < 0 || descriptor.maxPayload > IPV4_UDP_MAX_PAYLOAD
      || !Number.isInteger(descriptor.maxControlBytes) || descriptor.maxControlBytes < 128
      || descriptor.maxControlBytes > MAX_SEGMENT_CONTROL_BYTES) throw new Error("invalid segment port limits");
    descriptor.port.addEventListener("message", this.handleMessage);
    descriptor.port.addEventListener("messageerror", this.handleMessageError);
    descriptor.port.addEventListener("close", this.handlePortClose);
    descriptor.port.start();
  }

  canSend(kind: FrameKind, length: number): boolean {
    const limit = kind === "udp" ? this.descriptor.maxPayload + UDP_HEADER_BYTES : this.descriptor.maxControlBytes;
    return !this.closed && length <= limit && this.pending.size < MAX_PENDING_FRAMES && this.pendingBytes + length <= MAX_PENDING_BYTES;
  }
  send(kind: FrameKind, frame: Uint8Array): boolean {
    if (!this.canSend(kind,frame.byteLength)) return false;
    const sequence = this.nextSequence++;
    // Never transfer guest memory, a view's surrounding storage, or an SAB.
    const owned = new Uint8Array(frame);
    this.pending.set(sequence, owned.byteLength); this.pendingBytes += owned.byteLength;
    try {
      this.descriptor.port.postMessage({ type: kind, sequence, frame: owned }, [owned.buffer]);
      return true;
    } catch (error) {
      this.pending.delete(sequence); this.pendingBytes -= frame.byteLength;
      this.close(`segment port send failed: ${String(error)}`); return false;
    }
  }

  onWritable(listener: () => void): () => void { this.writableListeners.add(listener); return () => {this.writableListeners.delete(listener);}; }
  onFrame(listener: (kind: FrameKind, frame: Uint8Array, release: () => void) => void): () => void {
    this.frameListeners.add(listener); return () => { this.frameListeners.delete(listener); };
  }
  onClose(listener: (reason: string) => void): () => void {
    let subscribed = true;
    if (this.closed) queueMicrotask(() => { if (subscribed) listener(this.closeReason); });
    else this.closeListeners.add(listener);
    return () => { subscribed = false; this.closeListeners.delete(listener); };
  }
  close(reason = "the local segment port closed", notify = true): void {
    if (this.closed) return;
    this.closed = true; this.closeReason = reason;
    if (notify) {
      try { this.descriptor.port.postMessage({ type: "close", reason: reason.slice(0, 512) }); } catch { /* the port is already gone */ }
    }
    this.descriptor.port.removeEventListener("message", this.handleMessage);
    this.descriptor.port.removeEventListener("messageerror", this.handleMessageError);
    this.descriptor.port.removeEventListener("close", this.handlePortClose);
    this.descriptor.port.close(); this.pending.clear(); this.pendingBytes = 0;
    for (const listener of [...this.closeListeners]) listener(reason);
    this.closeListeners.clear(); this.frameListeners.clear(); this.writableListeners.clear();
  }
}
