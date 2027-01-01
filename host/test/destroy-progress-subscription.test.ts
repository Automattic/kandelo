import { describe, expect, it } from "vitest";
import type { DestroyProgressEvent } from "../src/owner/browser/messages";
import type { BrowserComputerInternals } from "../src/owner/browser/computer";
import type { NodeComputerInternals } from "../src/owner/node/computer";

/** The shape both hosts must expose. */
type DestroyProgressSubscriber = {
  subscribeDestroyProgress(
    cb: (event: DestroyProgressEvent) => void,
  ): () => void;
};

describe("destroy progress subscription", () => {
  it("is exposed by the browser host", () => {
    type Check = BrowserComputerInternals extends DestroyProgressSubscriber ? true : false;
    const satisfied: Check = true;
    expect(satisfied).toBe(true);
  });

  it("is exposed by the node host with the same signature", () => {
    type Check = NodeComputerInternals extends DestroyProgressSubscriber ? true : false;
    const satisfied: Check = true;
    expect(satisfied).toBe(true);
  });
});
