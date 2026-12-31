/**
 * Made-up addresses for names the browser reaches only through fetch. They
 * come from 198.18.0.0/15, the range reserved for benchmarking networks and
 * conventional for this kind of fake-address DNS: it is never routed on the
 * internet, and it cannot overlap a session's 10.89.0.0/24 or a virtual
 * link's subnet. Addresses are handed out in order, so two names never share
 * one and a connection always reaches the name the program asked for.
 */
export class SyntheticHostAddresses {
  private readonly byName = new Map<string, string>();
  private readonly byAddress = new Map<string, string>();
  private next = 1;

  resolve(hostname: string): Uint8Array {
    let key = this.byName.get(hostname);
    if (!key) {
      // 198.18.0.0/15 has 131,072 addresses; the first and last stay unused.
      if (this.next >= 0x1ffff) throw Object.assign(new Error("synthetic address space exhausted"), { errno: 11 });
      const offset = this.next++;
      key = `198.${18 + (offset >> 16)}.${(offset >> 8) & 0xff}.${offset & 0xff}`;
      this.byName.set(hostname, key);
      this.byAddress.set(key, hostname);
    }
    return new Uint8Array(key.split(".").map(Number));
  }

  hostname(addr: Uint8Array): string | undefined {
    return this.byAddress.get(Array.from(addr).join("."));
  }
}
