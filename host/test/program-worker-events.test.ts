/**
 * What a program's Worker reports reaches the record of its process.
 * WHY TypeScript: the record and the events are the JavaScript host's own.
 */
import { EventEmitter } from "node:events";
import { expect, it } from "vitest";
import type { LibraryImage } from "../src/library-image";
import { programWorkerEvents, type ProgramWorkerEventsHost } from "../src/program-worker-events";
import { SharedLibraries } from "../src/shared-libraries";

it("a library that a Worker compiled is there for its process's later threads", () => {
  const files = { version: async () => 0, read: async () => null, admitTranslation: async () => undefined };
  const sharedLibraries = new SharedLibraries(files);
  const [worker, replaced] = [new EventEmitter(), new EventEmitter()];
  const received = { version: 1 } as LibraryImage;
  const compiled = { version: 2 } as LibraryImage;
  const image = { worker, libraries: [received] as readonly LibraryImage[] };
  const events = programWorkerEvents({
    kernel: () => ({ sharedLibraries }),
    current: () => image,
    intentionallyTerminated: new WeakSet(),
    programs: { hasEnded: () => false },
  } as unknown as ProgramWorkerEventsHost<never>);
  for (const source of [worker, replaced]) events.listen(source as never, 7);
  // The Worker of the program an exec replaced has nothing to add.
  replaced.emit("message", { type: "library_compiled", path: "/a.so", image: { version: 3 } });
  worker.emit("message", { type: "library_compiled", path: "/b.so", image: compiled });
  expect(image.libraries).toEqual([received, compiled]);
});
