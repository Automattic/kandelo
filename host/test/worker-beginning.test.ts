import { expect, it, vi } from "vitest";
import { createWorkerBeginning, giveUpWorkerThatNeverBegan, holdWorkerLifeLock } from "../src/supervisor/life-lock";

it("a Worker that was given up runs nothing, and lets its life lock go", async () => {
  const direct = { lifeLock: "worker-beginning-test", beginning: createWorkerBeginning() };
  expect(giveUpWorkerThatNeverBegan(direct.beginning)).toBe(true);
  const held = vi.fn();
  expect(await holdWorkerLifeLock(direct, held)).toBeUndefined();
  expect(held).not.toHaveBeenCalled();
  await navigator.locks.request(direct.lifeLock, () => {});
});

it("a Worker that began cannot be given up, and holds its lock until it lets go", async () => {
  const direct = { lifeLock: "worker-beginning-test", beginning: createWorkerBeginning() };
  const release = await holdWorkerLifeLock(direct, () => {});
  expect(giveUpWorkerThatNeverBegan(direct.beginning)).toBe(false);
  expect(await navigator.locks.request(direct.lifeLock, { ifAvailable: true }, (lock) => lock)).toBeNull();
  release!();
  await navigator.locks.request(direct.lifeLock, () => {});
});
