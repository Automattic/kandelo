import { afterEach, expect, it, vi } from "vitest";
import type { ComposeImageJob, ComposeImageResult } from "../../apps/browser-demos/pages/kandelo/kernel-host/image-composer";
import type { ComposerToMainMessage, MainToComposerMessage } from "../../apps/browser-demos/pages/kandelo/kernel-host/image-composer-protocol";

const { workers } = vi.hoisted(() => ({
  workers: [] as Array<{
    onmessage: ((event: MessageEvent<ComposerToMainMessage>) => void) | null;
    onerror: ((event: ErrorEvent) => void) | null;
    onmessageerror: (() => void) | null;
    sent: MainToComposerMessage[];
    reply(message: ComposerToMainMessage): void;
    terminate: ReturnType<typeof vi.fn>;
  }>,
}));
vi.mock("../../apps/browser-demos/pages/kandelo/kernel-host/image-composer-worker.ts?worker", () => ({ default: class {
  onmessage: ((event: MessageEvent<ComposerToMainMessage>) => void) | null = null;
  onerror: ((event: ErrorEvent) => void) | null = null;
  onmessageerror: (() => void) | null = null;
  sent: MainToComposerMessage[] = [];
  terminate = vi.fn();
  constructor() { workers.push(this); }
  postMessage(message: MainToComposerMessage) { this.sent.push(message); }
  reply(message: ComposerToMainMessage) { this.onmessage?.({ data: message } as MessageEvent<ComposerToMainMessage>); }
} }));
import { composeImageInWorker } from "../../apps/browser-demos/pages/kandelo/kernel-host/image-composer-client";

afterEach(() => { workers.length = 0; });

const job = (): ComposeImageJob => ({ imageBytes: new Uint8Array(), maxVfsByteLength: 65536, imageLabel: "probe",
  requestedProfileId: null, requestedProfileSource: null, descriptor: {} as never });
const image = { imageBytes: new Uint8Array([7]) } as unknown as ComposeImageResult;

it("reports progress and gives the image after its worker has ended", async () => {
  const onTick = vi.fn();
  const pending = composeImageInWorker(job(), { onTick, isCurrent: () => true, supersededError: () => new Error("superseded") });
  const worker = workers[0]!;
  worker.reply({ type: "tick", message: "assembling" });
  expect(onTick).toHaveBeenCalledExactlyOnceWith("assembling");
  expect(worker.terminate).not.toHaveBeenCalled();
  worker.reply({ type: "done", ...image });
  await expect(pending).resolves.toEqual(image);
  expect(worker.terminate).toHaveBeenCalledOnce();
});

it.each(["error", "worker-error", "message-error", "tick-error", "superseded"] as const)("ends its worker after %s", async failure => {
  let current = true;
  const pending = composeImageInWorker(job(), {
    onTick: () => { throw new Error("tick callback failed"); }, isCurrent: () => current, supersededError: () => new Error("superseded"),
  });
  const refused = expect(pending).rejects.toMatchObject({ "error": { message: "composer failed", errno: 12 },
    "worker-error": { message: "image composer worker error: worker failed" },
    "message-error": { message: "image composer worker sent an uncloneable message" },
    "tick-error": { message: "tick callback failed" }, "superseded": { message: "superseded" } }[failure]);
  const worker = workers[0]!;
  if (failure === "error") worker.reply({ type: "error", message: "composer failed", errno: 12 });
  if (failure === "worker-error") worker.onerror?.({ message: "worker failed" } as ErrorEvent);
  if (failure === "message-error") worker.onmessageerror?.();
  if (failure === "tick-error") worker.reply({ type: "tick", message: "writing" });
  if (failure === "superseded") { current = false; worker.reply({ type: "done", ...image }); }
  await refused;
  expect(worker.terminate).toHaveBeenCalledOnce();
  expect(worker.onmessage).toBeNull();
});
