import { describe, expect, it } from "vitest";
import type { DestroyProgressEvent } from "../src/owner/browser/messages";
import type { BrowserMachine } from "../src/owner/browser/computer";
import type { NodeMachine } from "../src/owner/node/computer";

/** The shape both hosts must expose. */
type DestroyProgressSubscriber = {
  subscribeDestroyProgress(
    cb: (event: DestroyProgressEvent) => void,
  ): () => void;
};

describe("destroy progress subscription", () => {
  it("is exposed by the browser host", () => {
    type Check = BrowserMachine extends DestroyProgressSubscriber ? true : false;
    const satisfied: Check = true;
    expect(satisfied).toBe(true);
  });

  it("is exposed by the node host with the same signature", () => {
    type Check = NodeMachine extends DestroyProgressSubscriber ? true : false;
    const satisfied: Check = true;
    expect(satisfied).toBe(true);
  });
});
