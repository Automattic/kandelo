/** What finds files by its own place, which a move of the source can break
 * without a type error. None of this needs a build. */
import { existsSync, realpathSync } from "node:fs";
import { resolve } from "node:path";
import { expect, it } from "vitest";
import { ownCheckout } from "../src/shared/binary-resolver";
import { nodeWorkerSources } from "../src/shared/node/worker-files";

it("knows that it runs in a checkout", () => {
  expect(ownCheckout()).toBe(realpathSync(resolve(import.meta.dirname, "../..")));
});

it("finds the source of each Node Worker", () => {
  expect(Object.values(nodeWorkerSources()).filter((path) => !existsSync(path))).toEqual([]);
});
