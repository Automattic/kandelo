import { expect } from "../playwright-test";
import { opfsTest as test } from "./support/opfs-page";
import { persistentFailureInventory, planPersistentFailureCapture } from "./support/persistent-failure-inventory";

test("failure capture plans disclose every omission", () => {
  const files = [
    { name: "computer.g0.volume-redo", size: 125 * 1024 * 1024 },
    { name: "computer.g0.volume", size: 252 * 1024 * 1024 },
    { name: "computer.g1.volume", size: 301 * 1024 * 1024 },
  ];
  const full = planPersistentFailureCapture(files);
  expect(full.selected).toEqual(files);
  expect(full.omitted).toEqual([]);
  expect(full.plannedBytes).toBe(678 * 1024 * 1024);
  const bounded = planPersistentFailureCapture(files, 640 * 1024 * 1024);
  expect(bounded.selected).toEqual(files.slice(0, 2));
  expect(bounded.omitted).toEqual([{ ...files[2], reason: "capture byte limit" }]);
  expect(planPersistentFailureCapture([{ name: "computer.other", size: 0 }]).omitted)
    .toEqual([{ name: "computer.other", size: 0, reason: "unsupported capture filename" }]);
  expect(planPersistentFailureCapture([{ name: "computer.g0.volume", size: 0 }], 0).selected).toHaveLength(1);
  for (const invalid of [-1, Number.NaN, Number.POSITIVE_INFINITY, Number.MAX_SAFE_INTEGER + 1]) {
    expect(() => planPersistentFailureCapture(files, invalid)).toThrow("safe byte limit");
    expect(() => planPersistentFailureCapture([{ name: "computer.g0.volume", size: invalid }])).toThrow("safe file sizes");
  }
});

test("failure capture includes only the files of its computer", async ({ page }) => {
  await page.goto("/trap-signal-test.html");
  const prefix = `wordpress-workload-${crypto.randomUUID()}`;
  const names = [`${prefix}.g0.volume`, `${prefix}.activation0`, `${prefix}-other.g0.volume`, "unrelated.g0.volume"];
  const change = (present: boolean) => page.evaluate(async ({ names, present }) => {
    const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay", { create: true });
    for (const name of names) await (present ? directory.getFileHandle(name, { create: true }) : directory.removeEntry(name));
  }, { names, present });
  await change(true);
  try {
    const inventory = await persistentFailureInventory(page, prefix);
    expect(inventory.files.map(file => file.name).sort()).toEqual(names.slice(0, 2).sort());
    await expect(persistentFailureInventory(page, "unrelated")).rejects.toThrow("owned workload computer");
  } finally { await change(false); }
});
