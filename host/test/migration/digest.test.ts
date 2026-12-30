import { describe, expect, it } from "vitest";
import type { MachineCheckpoint } from "../../src/migration/checkpoint";
import { differingRegions, machineDigest } from "../../src/migration/digest";

function checkpoint(processes: [pid: number, memory?: number[]][], groups: [resource: bigint, memory: number[]][]) {
  return {
    kernelMemory: new Uint8Array([Math.random() * 256]),
    processes: processes.map(([pid, memory]) => ({ pid, memory: memory && new Uint8Array(memory) })),
    groupMemories: groups.map(([resource, memory]) => ({ resource, maximumPages: 1, memory: new Uint8Array(memory) })),
  } as unknown as MachineCheckpoint;
}

describe("machine digest", () => {
  it("digests each program memory, in the order of the pids, then of the groups", async () => {
    const digests = await machineDigest(checkpoint([[9, [1, 2]], [3, [1, 2, 3]], [5]], [[7n, []], [4n, [1]]]));
    expect(digests.map(({ region, bytes }) => [region, bytes]))
      .toEqual([["process:3", 3], ["process:9", 2], ["group:4", 1], ["group:7", 0]]);
    expect(digests[3]!.sha256).toBe("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
  });

  it("digests a memory that workers share", async () => {
    const shared = new Uint8Array(new SharedArrayBuffer(2));
    shared.set([1, 2]);
    const machine = checkpoint([[3]], []);
    machine.processes[0]!.memory = shared;
    expect(await machineDigest(machine)).toEqual(await machineDigest(checkpoint([[3, [1, 2]]], [])));
  });

  it("names the regions that two machines do not hold alike", async () => {
    const foo = await machineDigest(checkpoint([[3, [1]], [4, [2]], [5, [3]]], [[7n, [4]]]));
    const bar = await machineDigest(checkpoint([[3, [1]], [4, [9]], [6, [3]]], [[7n, [4]]]));
    expect(differingRegions(foo, foo)).toEqual([]);
    expect(differingRegions(foo, bar)).toEqual(["process:4", "process:5", "process:6"]);
  });
});
