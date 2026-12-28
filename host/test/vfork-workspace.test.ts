import { describe, expect, it } from "vitest";
import { BorrowedVforkWorkspace } from "../src/vfork-workspace";
import { threadSlotAt } from "../src/thread-slots";

const PAGE = 65_536;

function memory(): WebAssembly.Memory {
  return new WebAssembly.Memory({
    initial: 6,
    maximum: 6,
    shared: true,
  });
}

describe("borrowed vfork workspace", () => {
  it("gives the child a private syscall channel, room for its globals, and a scratch page", () => {
    const shared = new WebAssembly.Memory({
      initial: 10,
      maximum: 10,
      shared: true,
    });
    const parentChannelOffset = 2 * PAGE;
    const childControl = threadSlotAt(6 * PAGE, 4 * PAGE, { offset: 6 * PAGE, byteLength: PAGE });
    const workspace = new BorrowedVforkWorkspace(
      shared,
      {
        scratchAddress: childControl.controlOffset,
        scratchBytes: PAGE,
      },
      "private child control",
    );

    expect(childControl.channelOffset).not.toBe(parentChannelOffset);
    expect(childControl.channelOffset).not.toBe(childControl.forkSaveOffset);
    expect(childControl.channelOffset).not.toBe(childControl.controlOffset);
    expect(childControl.forkSaveOffset).not.toBe(childControl.controlOffset);
    const scratch = workspace.allocateScratch(16);
    expect(scratch).toBe(childControl.controlOffset);
    workspace.deallocateScratch(scratch, 16);
    workspace.assertAttachComplete();
  });

  it("allocates scratch in the order of a stack", () => {
    const shared = memory();
    const workspace = new BorrowedVforkWorkspace(shared, { scratchAddress: 3 * PAGE, scratchBytes: PAGE });
    const outer = workspace.allocateScratch(32);
    const inner = workspace.allocateScratch(64);
    new Uint8Array(shared.buffer, inner, 64).fill(0xa5);
    expect(() => workspace.deallocateScratch(outer, 32)).toThrow(
      "not LIFO-exact",
    );
    workspace.deallocateScratch(inner, 64);
    expect(new Uint8Array(shared.buffer, inner, 64)).toEqual(
      new Uint8Array(64),
    );
    workspace.deallocateScratch(outer, 32);
    workspace.assertAttachComplete();
  });

  it("rejects exhaustion and scratch that was not given back", () => {
    const workspace = new BorrowedVforkWorkspace(memory(), { scratchAddress: 3 * PAGE, scratchBytes: 16 });
    expect(() => workspace.allocateScratch(17)).toThrow("exceeds 16 admitted bytes");
    workspace.allocateScratch(16);
    expect(() => workspace.assertAttachComplete()).toThrow("retained 1");
  });
});
