import { createHash } from "node:crypto";
import { expect, it, vi } from "vitest";
import { copyClosedLazyAssets, createClosedLazyAssetFetcher, createClosedLazyAssetSourceFetcher } from "../src/vfs/closed-lazy-assets";

const url = "https://example.com/tool.wasm";

it("answers for the supplied addresses and no others", async () => {
  const fetcher = createClosedLazyAssetFetcher([{ url, bytes: new Uint8Array([1, 2, 3]) }]);
  for (let time = 0; time < 2; time++) {
    const response = await fetcher(url);
    expect(response.headers.get("content-length")).toBe("3");
    expect(new Uint8Array(await response.arrayBuffer())).toEqual(new Uint8Array([1, 2, 3]));
  }
  await expect(fetcher(`${url}?other`)).rejects.toThrow(`do not include ${url}?other`);
  await expect(createClosedLazyAssetFetcher([])(url)).rejects.toThrow("do not include");
});

it("copies only what was supplied, so the caller can go on using its buffer", () => {
  const buffer = new Uint8Array([9, 1, 2, 9]);
  const [copy] = copyClosedLazyAssets([{ url, bytes: buffer.subarray(1, 3) }]);
  buffer.fill(0);
  expect(copy).toEqual({ url, bytes: new Uint8Array([1, 2]) });
  expect(copy!.bytes.buffer.byteLength).toBe(2);
});

const contents = new Uint8Array([4, 5, 6]);
const sha256 = createHash("sha256").update(contents).digest("hex");
const source = (sourceUrl: string, size = contents.length) => ({ url, sourceUrl, sha256, size });

it("fetches from the source instead of the recorded address, on request", async () => {
  const fetchImpl = vi.fn<typeof fetch>(async () => new Response(contents));
  const fetcher = createClosedLazyAssetSourceFetcher([source("https://mirror.example/tool")], fetchImpl);
  expect(fetchImpl).not.toHaveBeenCalled();
  const signal = new AbortController().signal;
  expect(new Uint8Array(await (await fetcher(url, { signal })).arrayBuffer())).toEqual(contents);
  expect(fetchImpl).toHaveBeenCalledExactlyOnceWith("https://mirror.example/tool", expect.objectContaining({ signal, credentials: "omit" }));
  await expect(fetcher("https://mirror.example/tool")).rejects.toThrow("do not include");
});

it.each([
  ["is longer", new Uint8Array([4, 5, 6, 7]), "does not have 3 bytes"],
  ["is shorter", new Uint8Array([4, 5]), "does not have 3 bytes"],
  ["differs", new Uint8Array([4, 5, 7]), "another SHA-256"],
])("refuses a source that %s", async (_how, bytes, message) => {
  const fetcher = createClosedLazyAssetSourceFetcher([source("https://mirror.example/tool")], async () => new Response(bytes));
  await expect(fetcher(url)).rejects.toThrow(message);
});

it("reports a source that is not there", async () => {
  const fetcher = createClosedLazyAssetSourceFetcher([source("https://mirror.example/tool")], async () => new Response("", { status: 404 }));
  await expect(fetcher(url)).rejects.toThrow("HTTP 404");
});

it("gets a public blob of ghcr.io with a token that anybody gets", async () => {
  const blob = `https://ghcr.io/v2/example/tap/tool/blobs/sha256:${sha256}`;
  const requests: Array<[string, string | null]> = [];
  const fetchImpl = async (input: string | URL | Request, init?: RequestInit) => {
    const authorization = new Headers(init?.headers).get("authorization");
    requests.push([String(input), authorization]);
    if (String(input).startsWith("https://ghcr.io/token?")) return Response.json({ token: "anybody" });
    return authorization === "Bearer anybody" ? new Response(contents) : new Response("", { status: 401 });
  };
  const fetcher = createClosedLazyAssetSourceFetcher([source(blob)], fetchImpl);
  expect(new Uint8Array(await (await fetcher(url)).arrayBuffer())).toEqual(contents);
  expect(requests).toEqual([
    [blob, null],
    ["https://ghcr.io/token?service=ghcr.io&scope=repository%3Aexample%2Ftap%2Ftool%3Apull", null],
    [blob, "Bearer anybody"],
  ]);
  // Another server that asks for a login gets no token.
  await expect(createClosedLazyAssetSourceFetcher([source("https://private.example/tool")], fetchImpl)(url)).rejects.toThrow("HTTP 401");
});
