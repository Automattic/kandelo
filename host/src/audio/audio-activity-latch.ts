import { PcmDeviceStateWatch } from "./pcm-device-state-watch.js";
import { pcmGuestAudioActivity } from "./pcm-transport.js";

/**
 * Latched "a guest opened /dev/dsp on this machine" flag.
 *
 * Latched on purpose: a program that speaks one sentence into a sink the user
 * never enabled should keep the warning up after it exits, because that is the
 * case where losing the warning costs the user most. The kernel's `generation`
 * word is monotonic, so a short open/write/close before the latch looks still
 * leaves evidence behind.
 */
export class AudioActivityLatch {
  private stateWatch: PcmDeviceStateWatch | null = null;
  private latched = false;

  constructor(
    private readonly words: Int32Array<SharedArrayBuffer>,
    private readonly onActivate: () => void,
  ) {}

  get active(): boolean {
    return this.latched;
  }

  /** Begin (or resume) watching. A no-op once latched. */
  start(): void {
    if (this.latched || this.stateWatch !== null) return;
    this.stateWatch = new PcmDeviceStateWatch(this.words, () => this.check());
    this.check();
  }

  stop(): void {
    this.stateWatch?.stop();
    this.stateWatch = null;
  }

  private check(): void {
    if (this.latched || !pcmGuestAudioActivity(this.words)) return;
    this.latched = true;
    this.stop();
    this.onActivate();
  }
}
