import { encodeComputerRequest, COMPUTER_REQUEST, readFileAnswer } from "../../../../host/src/shared/request-record";
import type { Page } from "../../playwright-test";

const EVENT_BYTES = 24;
const EV_KEY = 1;
const EV_ABS = 3;
const TRACE = "/tmp/pointer-trace";
const MAX_TRACE_BYTES = 1 << 20;

/** What a program in the computer reads from its pointer, `/dev/input/event1`. */
export interface GuestPointer {
  /** Each press and release so far, as [code, 1 or 0]. */
  buttons(): Promise<[number, number][]>;
  /** Where the pointer last was on each axis, of 65535. */
  position(): Promise<[number | undefined, number | undefined]>;
}

/** Let `traceGuestPointer` read files of the computer that this page boots.
 *  Call it before the page loads. */
export async function installGuestPointerTrace(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const post = Worker.prototype.postMessage;
    Worker.prototype.postMessage = function (this: Worker, message: any, ...rest: any[]) {
      // The page asks only the kernel worker for things of the computer.
      if (message?.type === "computer_request") (globalThis as any).__inputKernelWorker = this;
      return Reflect.apply(post, this, [message, ...rest]);
    };
  });
}

/**
 * Copy the computer's pointer events to a file from now on. The kernel decides
 * what the page's pointer means (`runtime_core::input::pointer`), so only a
 * reader in the computer sees the presses, releases and positions that programs
 * get. `run` runs a shell command in the computer.
 */
export async function traceGuestPointer(page: Page, run: (command: string) => Promise<unknown>): Promise<GuestPointer> {
  // The device is open, and queues events, when the command returns.
  await run(`exec 3</dev/input/event1\n: >${TRACE}\n(cat <&3 >>${TRACE} &)`);
  const events = async () => {
    const pieces = await page.evaluate(record => new Promise<number[][]>((resolve, reject) => {
      const worker = (globalThis as any).__inputKernelWorker as Worker | undefined;
      if (!worker) return reject(new Error("the page has asked no kernel worker for anything"));
      // Far above the page's own request numbers, which have 32 bits.
      const requestId = (globalThis as any).__pointerRequest = ((globalThis as any).__pointerRequest ?? 2 ** 31) + 1;
      const all: number[][] = [];
      const onMessage = ({ data }: MessageEvent) => {
        if (data?.type !== "computer_answer" || data.requestId !== requestId) return;
        for (const piece of data.pieces as Uint8Array[]) all.push(Array.from(piece));
        if (data.end === undefined) return;
        worker.removeEventListener("message", onMessage);
        if (data.end === 0) resolve(all);
        else reject(new Error(`the pointer's trace cannot be read: errno ${data.end}`));
      };
      worker.addEventListener("message", onMessage);
      worker.postMessage({ type: "computer_request", requestId, record: Uint8Array.from(record) });
    }), Array.from(encodeComputerRequest(COMPUTER_REQUEST.readFile, TRACE, [0, MAX_TRACE_BYTES, 1])));
    const bytes = Buffer.from(readFileAnswer(pieces.map(piece => Uint8Array.from(piece))).data);
    return Array.from({ length: Math.floor(bytes.length / EVENT_BYTES) }, (_, i) => ({
      type: bytes.readUInt16LE(i * EVENT_BYTES + 16),
      code: bytes.readUInt16LE(i * EVENT_BYTES + 18),
      value: bytes.readInt32LE(i * EVENT_BYTES + 20),
    }));
  };
  return {
    buttons: async () => (await events()).filter(({ type }) => type === EV_KEY).map(({ code, value }) => [code, value]),
    position: async () => {
      const moves = (await events()).filter(({ type }) => type === EV_ABS);
      const last = (axis: number) => moves.filter(({ code }) => code === axis).at(-1)?.value;
      return [last(0), last(1)];
    },
  };
}
