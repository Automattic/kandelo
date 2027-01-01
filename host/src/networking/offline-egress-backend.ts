/**
 * A way out of the computer that leads nowhere.
 *
 * Programs get the same link as with a real one (eth0 at 10.0.2.15/24 behind a
 * gateway), but the gateway forwards nothing: a TCP connection beyond the
 * computer fails with EHOSTUNREACH, the answer the kernel already gives a UDP
 * datagram, and no name can be looked up. Loopback traffic never gets here.
 *
 * Why it exists: the browser host always boots a computer with this link, and
 * the Node host boots one only when an embedder asks for real host sockets
 * (TcpNetworkBackend). A conformance run on Node that must observe the same
 * computer as the browser, without reaching the host's network, boots this.
 */
import { ERRNO } from "../generated/abi";
import type { NetworkIO } from "../shared/types";

const fail = (errno: number): never => { throw Object.assign(new Error(`network errno ${errno}`), { errno }); };

export class OfflineEgressBackend implements NetworkIO {
  // This computer has no host ingress either. The kernel carries loopback;
  // publishing its listeners as Node servers leaks the guest port namespace
  // and makes independent conformance runs contend for port 49152.
  readonly keepsPorts = true;

  connect(): void { fail(ERRNO.EHOSTUNREACH); }
  connectStatus(): number { return ERRNO.EHOSTUNREACH; }
  send(): number { return fail(ERRNO.ENOTCONN); }
  recv(): Uint8Array { return fail(ERRNO.ENOTCONN); }
  close(): void {}
  // The same answer as on a computer without a network.
  getaddrinfo(): Uint8Array { return fail(ERRNO.ENOENT); }
}
