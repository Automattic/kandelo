import { validatePrivateNetworkConfig, type PrivateNetworkConfig } from "../../../../host/src/networking/private-network-protocol";

function storageKey(computerId: string): string {
  return `kandelo.private-network.${computerId}`;
}

export function readPrivateNetwork(computerId: string | undefined): PrivateNetworkConfig | undefined {
  if (computerId === undefined) return;
  let saved: string | null;
  try {
    saved = localStorage.getItem(storageKey(computerId));
  } catch {
    // A profile that blocks storage has no saved gateway to attach.
    return;
  }
  if (saved === null) return;
  const { url, token } = JSON.parse(saved);
  if (typeof url !== "string" || typeof token !== "string") throw new Error("Invalid saved private network setting");
  return { url, token };
}

export function savePrivateNetwork(computerId: string, config?: PrivateNetworkConfig): void {
  if (config === undefined) {
    localStorage.removeItem(storageKey(computerId));
    return;
  }
  const url = validatePrivateNetworkConfig(config);
  localStorage.setItem(storageKey(computerId), JSON.stringify({ url: url.href, token: config.token }));
}
