import { describe, expect, it, vi } from "vitest";
import { COMPUTER_REQUEST } from "../src/shared/request-record";
import { NodeComputer, internals } from "../src/owner/node/computer";
import type { KernelToMainMessage } from "../src/owner/node/messages";
import type { LazyDownloadEvent } from "../src/vfs/lazy-download-event";
import { describeChanges, readComputerRequest } from "./support/computer-requests";

interface TestableNodeComputer {
  handleWorkerMessage(message: KernelToMainMessage, observationRealm?: number): void;
}

describe("NodeComputer diagnostics", () => {
  it("delivers host diagnostics without invoking the guest stderr callback", () => {
    const onHostDiagnostic = vi.fn();
    const onStderr = vi.fn();
    const host = new NodeComputer({ onHostDiagnostic, onStderr });
    const testable = internals(host) as unknown as TestableNodeComputer;

    testable.handleWorkerMessage({
      type: "host_diagnostic",
      pid: 42,
      source: "clone allocation",
      message: "host allocation failed",
    });

    expect(onHostDiagnostic).toHaveBeenCalledOnce();
    expect(onHostDiagnostic).toHaveBeenCalledWith({
      pid: 42,
      source: "clone allocation",
      message: "host allocation failed",
    });
    expect(onStderr).not.toHaveBeenCalled();
  });

  it("keeps actual stderr messages on the guest callback", () => {
    const onHostDiagnostic = vi.fn();
    const onStderr = vi.fn();
    const host = new NodeComputer({ onHostDiagnostic, onStderr });
    const testable = internals(host) as unknown as TestableNodeComputer;
    const data = new TextEncoder().encode("guest stderr\n");

    testable.handleWorkerMessage({ type: "stderr", pid: 7, data });

    expect(onStderr).toHaveBeenCalledWith(7, data);
    expect(onHostDiagnostic).not.toHaveBeenCalled();
  });

  it("ignores the dependency reports that node --watch makes the worker post", () => {
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    const host = new NodeComputer();
    const testable = internals(host) as unknown as TestableNodeComputer;

    try {
      testable.handleWorkerMessage(
        { "watch:import": ["file:///foo"] } as unknown as KernelToMainMessage,
      );
      testable.handleWorkerMessage(
        { "watch:require": ["/bar.js"] } as unknown as KernelToMainMessage,
      );

      expect(consoleError).not.toHaveBeenCalled();
    } finally {
      consoleError.mockRestore();
    }
  });
});

describe("NodeComputer lazy VFS transport events", () => {
  const event: LazyDownloadEvent = {
    id: "archive:/:sha256:0",
    kind: "tree",
    status: "started",
    url: "https://example.invalid/dash.bottle.tar.gz",
    mountPrefix: "/",
    loadedBytes: 0,
    totalBytes: 123,
    t: 42,
  };

  it("delivers worker events to both the option callback and subscribers", () => {
    const onLazyDownload = vi.fn();
    const subscribed = vi.fn();
    const host = new NodeComputer({}, { onLazyDownload });
    const unsubscribe = internals(host).subscribeLazyDownloads(subscribed);
    const testable = internals(host) as unknown as TestableNodeComputer;

    testable.handleWorkerMessage({ type: "lazy_download", event });

    expect(onLazyDownload).toHaveBeenCalledWith(event);
    expect(subscribed).toHaveBeenCalledWith(event);

    unsubscribe();
    testable.handleWorkerMessage({ type: "lazy_download", event });
    expect(onLazyDownload).toHaveBeenCalledTimes(2);
    expect(subscribed).toHaveBeenCalledOnce();
  });

  it("isolates throwing observers from the rest of delivery", () => {
    const host = new NodeComputer({}, {
      onLazyDownload: () => {
        throw new Error("option observer failed");
      },
    });
    internals(host).subscribeLazyDownloads(() => {
      throw new Error("first subscriber failed");
    });
    const survivingSubscriber = vi.fn();
    internals(host).subscribeLazyDownloads(survivingSubscriber);

    const testable = internals(host) as unknown as TestableNodeComputer;
    expect(() => {
      testable.handleWorkerMessage({ type: "lazy_download", event });
    }).not.toThrow();
    expect(survivingSubscriber).toHaveBeenCalledWith(event);
  });
});

describe("NodeComputer VFS change events", () => {
  const change = { kind: "modify" as const, path: "/home/maker/mcp/foo.json" };
  const pieces = [describeChanges([change])];

  it("watches a prefix in the kernel while subscribers exist and tells them all", () => {
    const postMessage = vi.fn();
    const host = new NodeComputer();
    (internals(host) as unknown as { worker: unknown }).worker = { postMessage };
    const testable = internals(host) as unknown as TestableNodeComputer;
    const first = vi.fn();
    const second = vi.fn();

    const offFirst = internals(host).subscribeVfsChanges("/home/maker/mcp", first);
    const offSecond = internals(host).subscribeVfsChanges("/home/maker/mcp", second);
    expect(postMessage).toHaveBeenCalledOnce();
    const { type, requestId, record } = postMessage.mock.calls[0]![0];
    expect(type).toBe("computer_request");
    expect(readComputerRequest({ record })).toMatchObject({ kind: COMPUTER_REQUEST.watch, name: "/home/maker/mcp" });

    const answer = { type: "computer_answer", requestId, pieces };
    testable.handleWorkerMessage(answer);
    expect(first).toHaveBeenCalledExactlyOnceWith({ ...change, t: expect.any(Number) });
    expect(second).toHaveBeenCalledOnce();

    offFirst();
    expect(postMessage).toHaveBeenCalledTimes(1);
    offSecond();
    offSecond();
    expect(postMessage.mock.calls.slice(1).map(([message]) => message)).toEqual([{ type: "computer_request_end", requestId }]);
    testable.handleWorkerMessage(answer);
    expect(first).toHaveBeenCalledTimes(1);
  });

  it("isolates throwing subscribers from the rest of delivery", () => {
    const host = new NodeComputer();
    const postMessage = vi.fn();
    (internals(host) as unknown as { worker: unknown }).worker = { postMessage };
    internals(host).subscribeVfsChanges("/home/maker/mcp", () => {
      throw new Error("first subscriber failed");
    });
    const survivingSubscriber = vi.fn();
    internals(host).subscribeVfsChanges("/home/maker/mcp", survivingSubscriber);

    const testable = internals(host) as unknown as TestableNodeComputer;
    expect(() => {
      testable.handleWorkerMessage({ type: "computer_answer", requestId: postMessage.mock.calls[0]![0].requestId, pieces });
    }).not.toThrow();
    expect(survivingSubscriber).toHaveBeenCalledOnce();
  });
});


describe("NodeComputer exact generation observations", () => {
  it("forwards copied scalar events and contains callback errors", () => {
    const callback = vi.fn((_event: import("../src/shared/process-generation-observation").ProcessGenerationEvent) => { throw Error("observer"); });
    const host = new NodeComputer({}, { onProcessGenerationEvent: callback });
    const testable = internals(host) as unknown as TestableNodeComputer;
    const event = { kind: "admitted" as const, pid: 41, executionId: 9 };
    expect(() => testable.handleWorkerMessage({ type: "process_generation_event", event }, 7)).not.toThrow();
    expect(callback).toHaveBeenCalledWith({ ...event, realmId: 7 });
    expect(Object.isFrozen(callback.mock.calls[0][0])).toBe(true);
    expect(callback.mock.calls[0][0]).not.toBe(event);
  });
});
