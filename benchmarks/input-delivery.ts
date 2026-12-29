/**
 * The input-delivery suite's host side, the same on Node and in browsers:
 * send pointer moves as a page does, one report per move, to a program
 * blocked in read() on /dev/input/event1
 * (benchmarks/programs/input-delivery.c), and time them.
 */
import { hostPointerRecord } from "../host/web/src/input/host-input";

/** A move is three events and the device queues 1,024 for a reader. */
const MOVES_PER_WAVE = 300;
const WAVES = 60;
const SCREEN = { width: 1024, height: 768 };

export const INPUT_DELIVERY_ARGV = ["input-delivery", String(MOVES_PER_WAVE), String(WAVES)];

export interface InputDeliveryRun {
  /** Pass to the host as its stdout callback. */
  readonly onStdout: (data: Uint8Array) => void;
  /** Drive the program; `exited` is its exit status. */
  measure(reportInput: (records: Uint8Array) => void, exited: Promise<number>): Promise<Record<string, number>>;
}

export function inputDeliveryRun(): InputDeliveryRun {
  const decoder = new TextDecoder();
  let stdout = "";
  let check = () => {};
  return {
    onStdout(data) {
      stdout += decoder.decode(data, { stream: true });
      check();
    },
    async measure(reportInput, exited) {
      const ended = exited.then((status) => {
        throw new Error(`input-delivery exited early with status ${status}: ${stdout}`);
      });
      const printed = (line: string) => Promise.race([ended, new Promise<void>((resolve) => {
        check = () => { if (stdout.includes(`${line}\n`)) resolve(); };
        check();
      })]);

      await printed("ready");
      const start = performance.now();
      for (let wave = 0; wave < WAVES; wave++) {
        for (let i = 0; i < MOVES_PER_WAVE; i++) {
          // Both axes change on every move, so each one is a whole frame.
          reportInput(hostPointerRecord({ type: "pointermove", buttons: 0 }, { ...SCREEN, x: 100 + i, y: 100 + i }));
        }
        await printed(`wave ${wave}`);
      }
      const elapsed = performance.now() - start;
      const status = await exited;
      if (status !== 0) throw new Error(`input-delivery failed with status ${status}`);
      return { pointer_move_us: (elapsed * 1000) / (WAVES * MOVES_PER_WAVE) };
    },
  };
}
