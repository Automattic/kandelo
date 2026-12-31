import { BrowserProcessMemoryFactory } from "../../../../host/src/kernel/browser/process-memory-factory";
import { grantedMemories } from "../../../../host/test/support/granted-memories";

self.onmessage = async (event: MessageEvent<4 | 8 | "refusal" | "reported-refusal">) => {
  const factory = new BrowserProcessMemoryFactory();
  const { memories } = grantedMemories({ createMemoryAsync: request => factory.allocate(request) });
  try {
    if (event.data === "reported-refusal") {
      const { memories, facts } = grantedMemories({
        createMemoryAsync: () => factory.allocate({ ptrWidth: 4, initialPages: 2, maximumPages: 1 }),
      });
      void memories.fresh({ ptrWidth: 4, initialPages: 1, maximumPages: 4 });
      while (facts.at(-1)?.kind === "memoryWanted") await new Promise(resolve => setTimeout(resolve, 5));
      self.postMessage({ kind: facts.at(-1)?.kind, live: memories.live.memories });
      return;
    }
    if (event.data === "refusal") {
      let errorName: string | undefined;
      try {
        await factory.allocate({ ptrWidth: 4, initialPages: 2, maximumPages: 1 });
      } catch (error) {
        errorName = error instanceof Error ? error.name : String(error);
      }
      await new Promise(resolve => setTimeout(resolve, 0));
      const memory = await factory.allocate({ ptrWidth: 4, initialPages: 1, maximumPages: 4 });
      self.postMessage({ errorName, healthyBytes: memory.buffer.byteLength });
      return;
    }
    const parent = await memories.fresh({
      ptrWidth: event.data, initialPages: 1, maximumPages: 4,
    });
    new Uint8Array(parent.memory.buffer).fill(79);
    const cloned = memories.forkClone(parent.memory, event.data, 4, () => {});
    new Uint8Array(parent.memory.buffer).fill(33);
    parent.release();
    const child = await cloned;
    const captured = new Uint8Array(child.memory.buffer).every(byte => byte === 79);
    const oldPages = child.memory.grow(event.data === 8 ? 1n as unknown as number : 1);
    const bytes = child.memory.buffer.byteLength;
    child.release();
    memories.close();
    self.postMessage({ captured, oldPages: Number(oldPages), bytes });
  } catch (error) {
    self.postMessage({ error: String(error) });
  } finally {
    factory.dispose();
  }
};
