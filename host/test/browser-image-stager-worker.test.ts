import { afterEach, describe, expect, it, vi } from "vitest";
import type { ImageStagerRequest, ImageStagerResponse } from "../../apps/browser-demos/pages/kandelo/kernel-host/image-stager-protocol";

const { control } = vi.hoisted(() => ({ control: vi.fn() }));
vi.mock("../src/vfs/opfs-file-reference", () => ({ openOpfsFileReference: async (file: unknown) => file }));
vi.mock("../../images/vfs/lib/kandelo-image-fs", () => ({ KandeloImageFs: { createPositioned: () => ({ imagePolicyCall: control }) } }));
afterEach(() => { vi.unstubAllGlobals(); vi.resetModules(); control.mockReset(); });

describe("the image staging worker", () => {
  it.each(["success", "quota", "close-refused", "oversized", "shared"] as const)("stages unknown-length source windows with native hashing and close proof: %s", async scenario => {
    const source = scenario === "shared" ? new Uint8Array(new SharedArrayBuffer(7)).fill(19) : Uint8Array.of(11, 17, 23, 29, 31, 37, 41);
    let stored = new Uint8Array();
    const close = vi.fn(() => { if (scenario === "close-refused") throw new Error("close refused"); });
    const flush = vi.fn(() => { if (scenario === "quota") throw Object.assign(new Error("quota"), { code: "ENOSPC" }); });
    const file = { createSyncAccessHandle: async () => ({ close, flush,
      truncate: (length: number) => { stored = stored.slice(0, length); },
      write: (bytes: Uint8Array, { at }: { at: number }) => {
        const count = Math.min(3, bytes.length);
        const next = new Uint8Array(Math.max(stored.length, at + count));
        next.set(stored);
        next.set(bytes.subarray(0, count), at);
        stored = next;
        return count;
      },
    }) } as unknown as FileSystemFileHandle;
    control.mockImplementation((operation: number) => new Uint8Array(operation === 8 ? 32 : 112).fill(operation === 8 ? 171 : 0));
    let respond!: (reply: ImageStagerResponse) => void;
    const response = new Promise<ImageStagerResponse>(resolve => { respond = resolve; });
    let sent = false;
    const worker = { onmessage: null as ((event: MessageEvent<ImageStagerRequest>) => void) | null,
      postMessage: (message: ImageStagerResponse) => {
        if (message.type === "input-needed") {
          worker.onmessage?.({ data: { type: "input", bytes: sent ? null : source } } as MessageEvent<ImageStagerRequest>);
          sent = true;
        } else respond(message);
      } };
    vi.stubGlobal("self", worker);
    await import("../../apps/browser-demos/pages/kandelo/kernel-host/image-stager-worker");
    worker.onmessage?.({ data: { type: "stage", file, moduleBytes: new Uint8Array(), maximumLength: scenario === "oversized" ? 6 : 100 } } as unknown as MessageEvent<ImageStagerRequest>);
    const result = await response;
    expect(close).toHaveBeenCalledOnce();
    if (scenario === "success") {
      expect(result).toMatchObject({ type: "staged", closed: true, length: source.length, imageSha256: "ab".repeat(32) });
      expect(stored).toEqual(source);
      expect(flush).toHaveBeenCalledOnce();
    } else {
      expect(result).toMatchObject({ type: "error", closed: scenario !== "close-refused" });
      if (scenario === "quota") expect(result).toHaveProperty("errno", 28);
      if (scenario === "oversized" || scenario === "shared") expect(stored.length).toBe(0);
    }
  });

  it("has no file to close when the file cannot be opened", async () => {
    const file = { createSyncAccessHandle: async () => { throw new Error("access handle refused"); } } as unknown as FileSystemFileHandle;
    control.mockReturnValue(new Uint8Array(112));
    let respond!: (reply: ImageStagerResponse) => void;
    const response = new Promise<ImageStagerResponse>(resolve => { respond = resolve; });
    const worker = { onmessage: null as ((event: MessageEvent<ImageStagerRequest>) => void) | null, postMessage: respond };
    vi.stubGlobal("self", worker);
    await import("../../apps/browser-demos/pages/kandelo/kernel-host/image-stager-worker");
    worker.onmessage?.({ data: { type: "stage", file, moduleBytes: new Uint8Array(), maximumLength: 100 } } as unknown as MessageEvent<ImageStagerRequest>);
    expect(await response).toMatchObject({ type: "error", closed: true, message: expect.stringContaining("access handle refused") });
  });
});
