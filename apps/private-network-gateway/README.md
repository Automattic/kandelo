# Kandelo private network gateway

This prototype attaches one Kandelo computer to an explicitly configured IPv4
gateway. The gateway uses the operating system's TCP and UDP sockets, bound to
a local private-network address. Start with the address of an enrolled
Tailscale device. A host configured for WireGuard can run the same gateway
with its WireGuard interface address and routes.

## Run on a Tailscale host

1. On a host with Tailscale running, get the interface address with
   `tailscale ip -4`. The gateway and the services it can reach are subject
   to the Tailscale device's access policy.
2. Create a local `gateway.json` like the example below. Substitute the host's
   address, the actual peer addresses and ports, and an independently generated
   token for this Kandelo computer. `openssl rand -hex 32` generates a token.
3. Run `npm ci` and then `npm start -- /path/to/gateway.json` in this directory.
4. In the Kandelo app, open a Library computer and choose **Network → Private
   network**. Enter the gateway URL and token, then choose **Apply and restart**.
   The setting follows that computer in this site's browser storage. **Turn off
   and restart** returns the computer to its normal networking options.

```json
{
  "socketAddress": "100.90.0.5",
  "listenHost": "127.0.0.1",
  "listenPort": 8788,
  "token": "replace-with-a-random-64-character-token",
  "origins": ["http://localhost:3000"],
  "tcp": ["100.90.0.7:22"],
  "udp": ["100.90.0.7:27015"],
  "publishTcp": [2222],
  "publishUdp": [27015],
  "names": { "peer": "100.90.0.7" }
}
```

Use `ws://127.0.0.1:8788/network` when the browser and gateway are on the
same machine. Set `origins` to the exact URL origin serving Kandelo. For a
remote gateway, use a trusted WSS endpoint. Either reverse-proxy `/network`
to the loopback listener with WebSocket upgrades, or configure
`"tls": { "cert": "/path/to/fullchain.pem", "key": "/path/to/key.pem" }` and
set `listenHost` to the address where the WSS endpoint should listen.
The gateway accepts one authenticated computer at a time. Use separate
gateway instances and tokens for different computers.

A Node embedder passes the same `privateNetwork: { url, token }` option to
`NodeKernelHost`. A browser embedder can pass it to `BrowserKernel`. Guest
programs use ordinary sockets in both cases. For example, an SSH client
can dial `peer` on port 22 using the configured alias. For an inbound service,
start a guest listener on a published port and dial the gateway's
private-network address and that port from a permitted peer. Published UDP
ports can send replies to peers that have sent to that port. The ordinary
outbound allowlist also applies. Outbound UDP sockets on other guest ports
receive replies from allowed destinations.

## Prototype scope

- Private mode replaces guest egress for the attached computer. Room
  attachment is mutually exclusive with it. The guest sees a NAT link
  (`10.0.2.15/24`), with IPv4 TCP, unicast UDP, and static DNS aliases.
- The gateway uses the host's VPN identity. Separate Tailscale identities
  require separately enrolled gateway hosts or namespaces. Guest-level
  Tailscale enrollment, live MagicDNS lookup, and IPv6 are future work.
- UDP preserves message boundaries, including empty datagrams. The WebSocket
  hop is ordered and reliable, so packet loss on that hop can delay later
  datagrams. This transport is a prototype for functional UDP connectivity,
  with a future datagram transport such as WebTransport for latency-sensitive
  workloads.
- Published ports bind to the configured gateway address at startup.
  Keep the gateway configuration and token private. The browser app stores
  the gateway token in same-origin local storage. Tailscale credentials stay
  with the gateway host.

Run `npm test` in this directory for local TCP and UDP coverage. With
Tailscale installed, `KANDELO_GATEWAY_TEST_IPV4="$(tailscale ip -4)" npm test`
runs the same checks on the local Tailscale interface address.
