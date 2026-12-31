const DNS_MAX_WIRE_OCTETS = 255;
const DNS_MAX_LABEL_OCTETS = 63;

function nameNotFoundError(hostname: string): Error & { errno: number } {
  return Object.assign(new Error(`ENOENT: ${hostname}`), { errno: 2 });
}

/**
 * Validate an ASCII DNS hostname at the DNS wire-format boundary. A single
 * trailing dot is the root label and remains part of the caller's hostname;
 * it is removed only while checking the preceding labels.
 */
export function validateDnsHostname(hostname: string): void {
  const absoluteName = hostname.endsWith(".") ? hostname.slice(0, -1) : hostname;
  if (absoluteName.length === 0 || !/^[\x00-\x7f]+$/.test(absoluteName)) {
    throw nameNotFoundError(hostname);
  }

  let wireOctets = 1; // Terminal root label.
  for (const label of absoluteName.split(".")) {
    if (
      label.length === 0 ||
      label.length > DNS_MAX_LABEL_OCTETS ||
      !/^[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?$/.test(label)
    ) {
      throw nameNotFoundError(hostname);
    }
    wireOctets += 1 + label.length;
  }

  if (wireOctets > DNS_MAX_WIRE_OCTETS) {
    throw nameNotFoundError(hostname);
  }
}

/**
 * Whether a browser's fetch need not be asked for a name: `.invalid` is
 * reserved for names that do not exist. An alias stands for another name.
 */
export function isKnownNotToExist(hostname: string, aliases?: Record<string, string>): boolean {
  const name = hostname.endsWith(".") ? hostname.slice(0, -1) : hostname;
  const lower = name.toLowerCase();
  if (aliases && (Object.hasOwn(aliases, name) || Object.hasOwn(aliases, lower))) return false;
  return lower === "invalid" || lower.endsWith(".invalid");
}

/** Check a name that a Linux program looks up (linux/http-egress.ts). For
 * Kandelo's own programs the kernel does (`crates/runtime-core/src/host_names.rs`). */
export function validateSyntheticDnsHostname(hostname: string, aliases?: Record<string, string>): void {
  validateDnsHostname(hostname);
  if (isKnownNotToExist(hostname, aliases)) throw nameNotFoundError(hostname);
}
