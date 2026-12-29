import { afterEach, describe, expect, it, vi } from "vitest";
import {
  CH_ARGS,
  CH_ARG_SIZE,
  CH_ERRNO,
  CH_REQUEST_FLAGS,
  CH_RETURN,
  CH_SIG_SIGNUM,
  CH_STATUS,
  CH_SYSCALL,
  CH_REQUEST_FLAG_DEFER_SIGNAL_DELIVERY,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_IDLE,
} from "../src/generated/abi";
import { CHECKPOINT_PARK_SYSCALL } from "../src/generated/program-extensions";
import { parkCheckpointedThread } from "../src/worker-main";

afterEach(() => { vi.restoreAllMocks(); });

const CHANNEL = 64;
// A whole channel (CH_TOTAL_SIZE) spans more than one Wasm page.
const channelMemory = () => new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });

function completeWith(
  memory: WebAssembly.Memory,
  result: bigint,
  errno: number,
  observe: (view: DataView) => void = () => {},
): void {
  vi.spyOn(Atomics, "wait").mockImplementation((words, index, expected) => {
    if (Atomics.load(words, index) !== expected) return "not-equal";
    const view = new DataView(memory.buffer);
    observe(view);
    view.setBigInt64(CHANNEL + CH_RETURN, result, true);
    view.setUint32(CHANNEL + CH_ERRNO, errno, true);
    Atomics.store(words, index, CHANNEL_STATUS_COMPLETE);
    return "ok";
  });
}

describe("checkpoint park request", () => {
  it("submits the park request and leaves the channel idle at the thaw", () => {
    const memory = channelMemory();
    const stale = new DataView(memory.buffer);
    for (let arg = 0; arg < 6; arg++) {
      stale.setBigInt64(CHANNEL + CH_ARGS + arg * CH_ARG_SIZE, 7n, true);
    }
    const request: number[] = [];
    completeWith(memory, 0n, 0, (view) => {
      request.push(
        view.getInt32(CHANNEL + CH_SYSCALL, true),
        view.getUint32(CHANNEL + CH_REQUEST_FLAGS, true),
      );
      for (let arg = 0; arg < 6; arg++) {
        request.push(Number(view.getBigInt64(CHANNEL + CH_ARGS + arg * CH_ARG_SIZE, true)));
      }
    });

    parkCheckpointedThread(memory, CHANNEL, "foo", vi.fn());

    expect(request).toEqual([
      CHECKPOINT_PARK_SYSCALL,
      CH_REQUEST_FLAG_DEFER_SIGNAL_DELIVERY,
      0, 0, 0, 0, 0, 0,
    ]);
    const view = new DataView(memory.buffer);
    expect(view.getUint32(CHANNEL + CH_REQUEST_FLAGS, true)).toBe(0);
    expect(view.getInt32(CHANNEL + CH_STATUS, true)).toBe(CHANNEL_STATUS_IDLE);
  });

  it("reports a refused park and still releases the channel", () => {
    const memory = channelMemory();
    completeWith(memory, -1n, 4);

    expect(() => parkCheckpointedThread(memory, CHANNEL, "foo", vi.fn())).toThrow(
      "foo: checkpoint park failed errno=4",
    );
    const view = new DataView(memory.buffer);
    expect(view.getUint32(CHANNEL + CH_REQUEST_FLAGS, true)).toBe(0);
    expect(view.getInt32(CHANNEL + CH_STATUS, true)).toBe(CHANNEL_STATUS_IDLE);
  });
});

describe("checkpoint park ended by a teardown", () => {
  it("leaves through the exit call when the host queued SIGKILL, and releases the channel", () => {
    const memory = channelMemory();
    const exit = vi.fn();
    completeWith(memory, -1n, 4, (view) => view.setUint32(CHANNEL + CH_SIG_SIGNUM, 9, true));

    parkCheckpointedThread(memory, CHANNEL, "foo", exit);

    expect(exit).toHaveBeenCalledExactlyOnceWith(128 + 9);
    const view = new DataView(memory.buffer);
    expect(view.getUint32(CHANNEL + CH_REQUEST_FLAGS, true)).toBe(0);
    expect(view.getInt32(CHANNEL + CH_STATUS, true)).toBe(CHANNEL_STATUS_IDLE);
  });
});
