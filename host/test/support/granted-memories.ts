import { PROGRAM_CONTROL } from "../../src/generated/abi";
import { ProcessMemories, type ProcessMemoriesOptions } from "../../src/kernel/process-memories";

const { facts: FACT, effects: EFFECT } = PROGRAM_CONTROL;

/** Process memories of a kernel that always has room, and what it was told. */
export function grantedMemories(options: Partial<ProcessMemoriesOptions> = {}) {
  const facts: { kind: string; program: number; a?: number; b?: number }[] = [];
  const names = Object.fromEntries(Object.entries(FACT).map(([name, kind]) => [kind, name]));
  let next = 1;
  const memories: ProcessMemories = new ProcessMemories({
    alive: true,
    nextId: () => next++,
    told: () => Promise.resolve(),
    tell(fact) {
      facts.push({ ...fact, kind: names[fact.kind]! });
      if (fact.kind === FACT.memoryWanted) memories.perform(EFFECT.makeMemory, fact.program, 0);
    },
  }, { maxTotalBytes: 2 ** 30, ...options });
  return {
    memories,
    facts,
    /** The kernel's answer to the last request that is still open. */
    answer: (kind: "makeMemory" | "refuseMemory", program: number, errno = 0) =>
      memories.perform(EFFECT[kind], program, errno),
  };
}
