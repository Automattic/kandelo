import { PCM_CONTROL } from "./pcm-transport.js";

/**
 * Calls `onChange` after the kernel changes the PCM device state (closed,
 * stopped, running or draining).
 *
 * WHY: an idle machine must go quiet for battery life, and most machines
 * never play a sound. The kernel notifies the header's `state` word whenever
 * it changes it (`publish_device_state` in crates/runtime-core/src/audio.rs),
 * so a host needs a timer only while audio is running or draining. A timer
 * that watched for the first sound instead would wake the machine for as long
 * as it exists.
 *
 * Playback starts, stops and drains only in the kernel Worker, where the
 * browser runs this, so WebKit cannot lose those wakes
 * (WEBKIT-WORKER-WAITASYNC-LOST-WAKE needs a notify from another thread).
 * Only an `open` can run in a process Worker. `WaitAsyncDeliveryBound` runs
 * then, because the kernel is listening for that thread's next request.
 */
export class PcmDeviceStateWatch {
  private stopped = false;

  constructor(
    private readonly words: Int32Array<SharedArrayBuffer>,
    private readonly onChange: () => void,
  ) {
    void this.run().catch((error) => {
      console.error("PCM device state watch failed", error);
    });
  }

  /** Release the wait too: it holds the kernel's memory. */
  stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    Atomics.notify(this.words, PCM_CONTROL.state);
  }

  private async run(): Promise<void> {
    let observed = Atomics.load(this.words, PCM_CONTROL.state);
    while (!this.stopped) {
      const wait = Atomics.waitAsync(this.words, PCM_CONTROL.state, observed);
      if (wait.async) await wait.value;
      if (this.stopped) return;
      // Read before reporting: a change during `onChange` ends the next wait.
      observed = Atomics.load(this.words, PCM_CONTROL.state);
      this.onChange();
    }
  }
}
