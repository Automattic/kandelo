import { describe, expect, it, vi } from "vitest";

import { KernelReentrantEntryError } from "../src/kernel/entry-gate";
import { retryKernelEntryResult } from "../src/kernel/entry-retry";

describe("retryKernelEntryResult", () => {
  it("yields and retries a result-bearing entry rejected by temporary contention", async () => {
    const scheduled: Array<() => void> = [];
    const operation = vi
      .fn<() => number>()
      .mockImplementationOnce(() => {
        throw new KernelReentrantEntryError("process liveness query");
      })
      .mockImplementationOnce(() => 17);

    const result = retryKernelEntryResult(
      operation,
      (retry) => scheduled.push(retry),
    );

    expect(operation).toHaveBeenCalledOnce();
    expect(scheduled).toHaveLength(1);
    scheduled.shift()!();
    await expect(result).resolves.toBe(17);
    expect(operation).toHaveBeenCalledTimes(2);
  });

  it("asks again in a later turn, without a timer", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout"] });
    try {
      const order: string[] = [];
      let busy = true;
      const result = retryKernelEntryResult(() => {
        order.push(busy ? "refused" : "answered");
        if (busy) throw new KernelReentrantEntryError("state");
        return 17;
      });
      await Promise.resolve();
      expect(order).toEqual(["refused"]);
      busy = false;
      await expect(result).resolves.toBe(17);
      expect(order).toEqual(["refused", "answered"]);
    } finally { vi.useRealTimers(); }
  });

  it("does not retry an ordinary lifecycle failure", async () => {
    const scheduled = vi.fn<(retry: () => void) => void>();
    const failure = new Error("worker launch failed");

    await expect(
      retryKernelEntryResult(
        () => {
          throw failure;
        },
        scheduled,
      ),
    ).rejects.toBe(failure);
    expect(scheduled).not.toHaveBeenCalled();
  });
});
