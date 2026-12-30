import { expect, test } from "../playwright-test";
import { resolve } from "node:path";

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE] Two
// Workers create instances on a shared memory through the host's wrapper
// while a third grows it to its maximum. On an affected engine hundreds of
// plain instantiations in this test start with an old size; through the
// wrapper none may, on any engine. The small maximum covers a memory that
// becomes full while an instance is created.
//
// The check needs no quiet moment: memory.grow(0) returns the true size, and
// sizes only increase, so memory.size read after it must not be smaller.

// (module (import "env" "memory" (memory 1 65536 shared))
//   (func (export "size") (result i32) (memory.size)))
const SIZE_MODULE = [
  0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 127, 2, 18, 1, 3, 101, 110, 118, 6, 109, 101, 109, 111, 114, 121,
  2, 3, 1, 128, 128, 4, 3, 2, 1, 0, 7, 8, 1, 4, 115, 105, 122, 101, 0, 0, 10, 6, 1, 4, 0, 63, 0, 11,
];

for (const { maximum, rounds } of [{ maximum: 2048, rounds: 4 }, { maximum: 8, rounds: 100 }]) {
  test(`instances created during grows know the memory's size (maximum ${maximum} pages)`, async ({ page, baseURL }) => {
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async ({ hostUrl, wasm, maximum, rounds }) => {
      const url = (body: string) => URL.createObjectURL(new Blob([body], { type: "text/javascript" }));
      const starterUrl = url(`
        const { instantiateOnProcessMemory } = await import(${JSON.stringify(hostUrl)});
        const kept = []; // never collected, so only the size is under test
        onmessage = ({ data: { memory, module, control } }) => {
          const words = new Int32Array(control);
          Atomics.add(words, 0, 1);
          while (Atomics.load(words, 1) === 0);
          let created = 0, stale = 0;
          while (Atomics.load(words, 2) === 0) {
            const instance = instantiateOnProcessMemory(memory, 4, () => {
              created++;
              const made = new WebAssembly.Instance(module, { env: { memory } });
              kept.push(made);
              return made;
            });
            const live = memory.grow(0);
            if (instance.exports.size() < live) stale++;
          }
          postMessage({ created, stale });
        };
        postMessage("loaded");`);
      const growerUrl = url(`
        onmessage = ({ data: { memory, control, starters } }) => {
          const words = new Int32Array(control);
          while (Atomics.load(words, 0) < starters);
          Atomics.store(words, 1, 1);
          let grows = 0;
          try { for (;;) { memory.grow(1); grows++; for (let i = 0; i < 2000; i++) Atomics.load(words, 0); } } catch {}
          Atomics.store(words, 2, 1);
          postMessage({ grows });
        };`);
      const next = <T,>(worker: Worker) => new Promise<T>((done, fail) => {
        worker.onmessage = ({ data }) => done(data as T);
        worker.onerror = (event) => fail(new Error(event.message));
      });
      const starters = [0, 1].map(() => new Worker(starterUrl, { type: "module" }));
      await Promise.all(starters.map((worker) => next(worker)));
      const grower = new Worker(growerUrl);
      const module = await WebAssembly.compile(new Uint8Array(wasm));
      const total = { created: 0, stale: 0, grows: 0 };
      for (let round = 0; round < rounds; round++) {
        const memory = new WebAssembly.Memory({ initial: 1, maximum, shared: true });
        const control = new SharedArrayBuffer(12);
        const answers = [
          next<{ grows: number }>(grower),
          ...starters.map((worker) => next<{ created: number; stale: number }>(worker)),
        ];
        for (const worker of starters) worker.postMessage({ memory, module, control });
        grower.postMessage({ memory, control, starters: starters.length });
        for (const answer of await Promise.all(answers)) {
          if ("grows" in answer) total.grows += answer.grows;
          else { total.created += answer.created; total.stale += answer.stale; }
        }
      }
      return total;
    }, {
      hostUrl: new URL(`/@fs/${resolve(import.meta.dirname, "../../../host/src/program/instance-memory-size.ts")}`, baseURL).href,
      wasm: SIZE_MODULE,
      maximum,
      rounds,
    });
    // The run means something only if instances were created while it grew.
    expect(result.grows).toBeGreaterThan(200);
    expect(result.created).toBeGreaterThan(200);
    expect(result.stale).toBe(0);
  });
}
