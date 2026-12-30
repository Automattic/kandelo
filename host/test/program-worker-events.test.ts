/**
 * What a program's Worker reports reaches the record of its process.
 * WHY TypeScript: the record and the events are the JavaScript host's own.
 */
import { EventEmitter } from "node:events";
import { expect, it } from "vitest";
import type { LibraryImage } from "../src/program/library-image";
import { programWorkerEvents, type ProgramWorkerEventsHost } from "../src/kernel/program-worker-events";
import { SharedLibraries } from "../src/kernel/shared-libraries";

const unread = () => { throw new Error("no library is read here"); };

it("a library that a Worker compiled is there for its process's later threads", () => {
  const files = { version: async () => 0, read: async () => null, admitTranslation: async () => undefined };
  const sharedLibraries = new SharedLibraries(files, unread);
  const [worker, replaced] = [new EventEmitter(), new EventEmitter()];
  const received = { version: 1 } as LibraryImage;
  const compiled = { version: 2 } as LibraryImage;
  const image = { worker, libraries: [received] as readonly LibraryImage[] };
  const told = new SharedArrayBuffer(4);
  const events = programWorkerEvents({
    kernel: () => ({ sharedLibraries }),
    current: () => image,
    intentionallyTerminated: new WeakSet(),
    programs: { hasEnded: () => false },
  } as unknown as ProgramWorkerEventsHost<never>);
  for (const source of [worker, replaced]) events.listen(source as never, 7);
  // The Worker of the program an exec replaced has nothing to add.
  replaced.emit("message", { type: "library_compiled", path: "/a.so", image: { version: 3 }, received: new SharedArrayBuffer(4) });
  worker.emit("message", { type: "library_compiled", path: "/b.so", image: compiled, received: told });
  expect(image.libraries).toEqual([received, compiled]);
  // The Worker waits for this before its program can fork or start a thread.
  expect(new Int32Array(told)[0]).toBe(1);
});

it("a library that the host compiled for a memory group is there for its program's later threads", async () => {
  const sharedLibraries = new SharedLibraries({
    version: async () => 0, read: async () => null, admitTranslation: async () => undefined }, unread);
  const compiled = { version: 2 } as LibraryImage;
  sharedLibraries.requested = async () => compiled;
  const worker = new EventEmitter();
  const image = { worker, libraries: [] as readonly LibraryImage[] };
  programWorkerEvents({
    kernel: () => ({ sharedLibraries }),
    current: () => image,
    intentionallyTerminated: new WeakSet(),
    programs: { hasEnded: () => false },
  } as unknown as ProgramWorkerEventsHost<never>).listen(worker as never, 7);
  // Two of its threads can open the library before the first has it.
  for (let i = 0; i < 2; i++) worker.emit("message", { type: "library_requested", path: "/b.so" });
  await new Promise((resolve) => setImmediate(resolve));
  expect(image.libraries).toEqual([compiled]);
});
