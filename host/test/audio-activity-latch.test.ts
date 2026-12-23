import { describe, expect, it, vi } from "vitest";
import { AudioActivityLatch } from "../src/audio/audio-activity-latch";
import {
  PCM_CONTROL,
  PcmStreamState,
  pcmControlWords,
  storeU32,
  type PcmTransportDescriptor,
} from "../src/audio/pcm-transport";
import {
  createPcmTransport,
  deliverWakes,
  publishDeviceState,
} from "./pcm-test-helpers";

function neverOpened(): PcmTransportDescriptor {
  return createPcmTransport({ generation: 0, state: PcmStreamState.Closed });
}

function open(device: PcmTransportDescriptor): void {
  storeU32(pcmControlWords(device), PCM_CONTROL.generation, 1);
  publishDeviceState(device, PcmStreamState.Stopped);
}

describe("AudioActivityLatch", () => {
  it("latches and notifies once when a guest opens the device", async () => {
    const device = neverOpened();
    const onActivate = vi.fn();
    const latch = new AudioActivityLatch(pcmControlWords(device), onActivate);
    latch.start();
    await deliverWakes();
    expect(latch.active).toBe(false);

    open(device);
    await deliverWakes();
    expect(latch.active).toBe(true);

    publishDeviceState(device, PcmStreamState.Running);
    await deliverWakes();
    expect(onActivate).toHaveBeenCalledTimes(1);
  });

  // An idle machine must stay quiet, so nothing here may poll.
  it("uses no timer while it waits", () => {
    vi.useFakeTimers();
    const latch = new AudioActivityLatch(pcmControlWords(neverOpened()), () => {});
    try {
      latch.start();
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      latch.stop();
      vi.useRealTimers();
    }
  });

  // A subscriber may come and go. Because the signal is latched and generation
  // is monotonic, a later start() catches up on an open that nobody watched.
  it("catches up on an open that happened while stopped", async () => {
    const device = neverOpened();
    const onActivate = vi.fn();
    const latch = new AudioActivityLatch(pcmControlWords(device), onActivate);
    latch.start();
    latch.stop();
    open(device);
    publishDeviceState(device, PcmStreamState.Closed);
    await deliverWakes();
    expect(onActivate).not.toHaveBeenCalled();
    latch.start();
    expect(latch.active).toBe(true);
    expect(onActivate).toHaveBeenCalledTimes(1);
  });
});
