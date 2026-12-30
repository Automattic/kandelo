import type { KernelExecContentIdentity } from '../kernel/wasm-module-cache';

/** Normal package-derived variants are addressed by the ordinary source digest.
 * The kernel still validates and binds the retained source/variant descriptors. */
export const SHARED_MEMORY_PROGRAM_ROOT = '/usr/libexec/kandelo/memory-group/';
export function sharedMemoryProgramPath(sourceSha256: string): string {
  if (!/^[a-f0-9]{64}$/.test(sourceSha256)) throw Error('Invalid shared-memory source digest');
  return SHARED_MEMORY_PROGRAM_ROOT + sourceSha256 + '/program.wasm';
}
export async function memoryGroupSourceDigest(bytes: ArrayBuffer): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
  return Array.from(digest, byte => byte.toString(16).padStart(2, '0')).join('');
}

const REMEMBERED_SOURCE_DIGESTS = 64;

/** Digests of recently launched executables, keyed by the identity the kernel
 * attests for their bytes: an authenticated archive extent, or a file version
 * that every write clears. Launching the same unchanged program again then
 * skips hashing it in JavaScript. The digest only names the variant to try;
 * Rust still checks that variant against the exact source it binds. */
export class MemoryGroupSourceDigests {
  readonly #archives = new Map<string, string>();
  // Versions are numbered per kernel instance, so each keeps its own table.
  readonly #versions = new WeakMap<WebAssembly.Instance, Map<bigint, string>>();

  async digest(bytes: ArrayBuffer, identity?: KernelExecContentIdentity): Promise<string> {
    if (identity === undefined) return memoryGroupSourceDigest(bytes);
    if ('archiveKey' in identity) {
      const key = Array.from(identity.archiveKey, byte => byte.toString(16).padStart(2, '0')).join('');
      return remember(this.#archives, key, bytes);
    }
    let versions = this.#versions.get(identity.kernel);
    if (!versions) {
      versions = new Map();
      this.#versions.set(identity.kernel, versions);
    }
    return remember(versions, identity.version, bytes);
  }
}

async function remember<K>(table: Map<K, string>, key: K, bytes: ArrayBuffer): Promise<string> {
  const known = table.get(key);
  if (known !== undefined) return known;
  const digest = await memoryGroupSourceDigest(bytes);
  table.set(key, digest);
  if (table.size > REMEMBERED_SOURCE_DIGESTS) table.delete(table.keys().next().value as K);
  return digest;
}
