import type { LazyFetch } from "./lazy-download-event";

/** The bytes of a deferred file or archive that an embedder has already, under
 * the address its image records. */
export interface ClosedLazyAsset {
  url: string;
  bytes: Uint8Array;
}

/** Copies that can move to the kernel's Worker while the caller keeps its own. */
export function copyClosedLazyAssets(assets: readonly ClosedLazyAsset[]): ClosedLazyAsset[] {
  return assets.map(({ url, bytes }) => ({ url, bytes: new Uint8Array(bytes) }));
}

/**
 * Answer for these addresses and no others: nothing falls back to the network.
 * The kernel compares what it gets with the size and digest in the image, as
 * it does for a download.
 */
export function createClosedLazyAssetFetcher(
  assets: readonly ClosedLazyAsset[],
): LazyFetch {
  const files = new Map(assets.map(({ url, bytes }) => [url, bytes]));
  return async (url) => {
    const bytes = files.get(url);
    if (bytes === undefined) throw new Error(`the files supplied for this computer do not include ${url}`);
    return new Response(bytes as BodyInit, { headers: { "content-length": String(bytes.byteLength) } });
  };
}

/**
 * Where to fetch a deferred file, instead of the address its image records.
 * The size and digest say which bytes are meant. The image can have none.
 */
export interface ClosedLazyAssetSource {
  url: string;
  sourceUrl: string;
  sha256: string;
  size: number;
}

/**
 * Fetch these files from their sources, each when a program first reads it.
 * Like {@link createClosedLazyAssetFetcher}, this answers for no other address.
 */
export function createClosedLazyAssetSourceFetcher(
  sources: readonly ClosedLazyAssetSource[],
  fetchImpl: typeof fetch = fetch,
): LazyFetch {
  const byUrl = new Map(sources.map((source) => [source.url, source]));
  return async (url, init) => {
    const source = byUrl.get(url);
    if (source === undefined) throw new Error(`the sources for this computer do not include ${url}`);
    const { sourceUrl, sha256, size } = source;
    const response = await fetchPublicBlob(fetchImpl, sourceUrl, init?.signal);
    if (!response.ok || response.body === null) {
      throw new Error(`the source of ${url} answered with HTTP ${response.status}`);
    }
    const bytes = await readExactly(response.body, size, url);
    if (hex(await crypto.subtle.digest("SHA-256", bytes)) !== sha256) {
      throw new Error(`the source of ${url} has another SHA-256`);
    }
    return new Response(bytes, { headers: { "content-length": String(size) } });
  };
}

const GHCR_BLOB = /^https:\/\/ghcr\.io\/v2\/(.+)\/blobs\/sha256:[0-9a-f]{64}$/;

/**
 * GitHub's container registry, which has Homebrew's bottles, gives a public
 * file only to a client with a token, and a token to any client that asks. It
 * redirects to its storage, where `fetch` does not send the token.
 */
async function fetchPublicBlob(fetchImpl: typeof fetch, url: string, signal?: AbortSignal): Promise<Response> {
  const init: RequestInit = { cache: "no-store", credentials: "omit", referrerPolicy: "no-referrer", signal };
  const response = await fetchImpl(url, init);
  const repository = GHCR_BLOB.exec(url)?.[1];
  if (response.status !== 401 || repository === undefined) return response;
  await response.body?.cancel();
  const scope = `repository:${repository}:pull`;
  const answer = await fetchImpl(`https://ghcr.io/token?${new URLSearchParams({ service: "ghcr.io", scope })}`, init);
  const token: unknown = answer.ok ? (await answer.json()).token : undefined;
  if (typeof token !== "string") throw new Error(`ghcr.io gave no token for ${repository}`);
  return await fetchImpl(url, { ...init, headers: { authorization: `Bearer ${token}` } });
}

/** Never keeps more than `size` bytes, whatever arrives. */
async function readExactly(body: ReadableStream<Uint8Array>, size: number, url: string): Promise<Uint8Array<ArrayBuffer>> {
  const bytes = new Uint8Array(size);
  let length = 0;
  for (const reader = body.getReader(); ;) {
    const { done, value } = await reader.read();
    if (done && length === size) return bytes;
    if (done || length + value.length > size) {
      await reader.cancel();
      throw new Error(`the source of ${url} does not have ${size} bytes`);
    }
    bytes.set(value, length);
    length += value.length;
  }
}

function hex(digest: ArrayBuffer): string {
  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
}
