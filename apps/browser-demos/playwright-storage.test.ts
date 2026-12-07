import assert from "node:assert/strict";
import { linkSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { chmodSync, existsSync, mkdirSync } from "node:fs";
import { browserStorageHome, ownedBrowserStorageRoot, removeBrowserStorageRoot,
  removeNewWritableStreams, removeTreeBestEffort, runTemporaryDirectory, writableStreamFiles } from "./playwright-storage";

test("the browser home lives in one owned root and is removed with it", async () => {
  const previous = process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT;
  delete process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT;
  try {
    const webkit = browserStorageHome("webkit");
    const root = ownedBrowserStorageRoot()!;
    assert.equal(webkit, join(root, "webkit"));
    assert.equal(browserStorageHome("webkit"), webkit);
    writeFileSync(join(webkit, "storage"), "persistent");
    assert.equal(readFileSync(join(webkit, "storage"), "utf8"), "persistent");
    await removeBrowserStorageRoot(root);
    assert.equal(ownedBrowserStorageRoot(), undefined);
    assert.throws(() => readdirSync(root), { code: "ENOENT" });
  } finally {
    const root = ownedBrowserStorageRoot();
    if (root !== undefined) await removeBrowserStorageRoot(root);
    if (previous === undefined) delete process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT;
    else process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT = previous;
  }
});

test("a home already holds the directories macOS would protect from deletion", { skip: process.platform !== "darwin" }, async () => {
  const previous = process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT;
  delete process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT;
  try {
    const home = browserStorageHome("webkit");
    assert.deepEqual(readdirSync(home).sort(), ["Documents", "Downloads", "Library"]);
    assert.deepEqual(readdirSync(join(home, "Library")), ["Application Support"]);
  } finally {
    const root = ownedBrowserStorageRoot();
    if (root !== undefined) await removeBrowserStorageRoot(root);
    if (previous === undefined) delete process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT;
    else process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT = previous;
  }
});

test("cleanup refuses unowned paths", async () => {
  await assert.rejects(removeBrowserStorageRoot(tmpdir()), /another runner/);
});

test("only the runner that created a root can remove it", async () => {
  const previous = process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT;
  delete process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT;
  browserStorageHome("webkit");
  const root = ownedBrowserStorageRoot()!;
  try {
    writeFileSync(join(root, "owner.json"), JSON.stringify({ pid: 0 }));
    assert.equal(ownedBrowserStorageRoot(), undefined);
    await assert.rejects(removeBrowserStorageRoot(root), /another runner/);
    assert.equal(readdirSync(root).includes("webkit"), true);
  } finally {
    writeFileSync(join(root, "owner.json"), JSON.stringify({ pid: process.pid }));
    await removeBrowserStorageRoot(root);
    if (previous === undefined) delete process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT;
    else process.env.KANDELO_PLAYWRIGHT_STORAGE_ROOT = previous;
  }
});

test("staging cleanup preserves baseline, unrelated, linked and open files", () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-staging-cleanup-"));
  const old = "FileSystemWritableStreamABC123";
  const fresh = "FileSystemWritableStreamDEF456";
  const held = "FileSystemWritableStreamGHI789";
  const linked = "FileSystemWritableStreamJKL012";
  const symbolic = "FileSystemWritableStreamMNO345";
  try {
    writeFileSync(join(directory, old), "old");
    const baseline = writableStreamFiles(directory);
    writeFileSync(join(directory, fresh), "new");
    writeFileSync(join(directory, held), "open");
    writeFileSync(join(directory, "unrelated"), "preserve");
    linkSync(join(directory, "unrelated"), join(directory, linked));
    symlinkSync(join(directory, "unrelated"), join(directory, symbolic));
    const removed = removeNewWritableStreams(directory, baseline, () => false,
      path => path !== join(directory, held));
    assert.equal(removed.files, 1);
    assert.ok(removed.bytes >= 0);
    assert.deepEqual(readdirSync(directory).sort(), [old, held, linked, symbolic, "unrelated"].sort());
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("active browsers prevent staging cleanup", () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-staging-cleanup-"));
  try {
    writeFileSync(join(directory, "FileSystemWritableStreamABC123"), "held");
    assert.deepEqual(removeNewWritableStreams(directory, new Set(), () => true,
      () => { throw new Error("must not inspect files"); }), { files: 0, bytes: 0 });
    assert.equal(readdirSync(directory).length, 1);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("ownership inspection failure leaves staging files untouched", () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-staging-cleanup-"));
  try {
    const path = join(directory, "FileSystemWritableStreamABC123");
    writeFileSync(path, "preserve");
    assert.throws(() => removeNewWritableStreams(directory, new Set(), () => false,
      () => { throw new Error("inspection failed"); }), /inspection failed/);
    assert.equal(readFileSync(path, "utf8"), "preserve");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("another browser starting during inspection prevents deletion", () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-staging-cleanup-"));
  try {
    writeFileSync(join(directory, "FileSystemWritableStreamABC123"), "held");
    let checks = 0;
    const removed = removeNewWritableStreams(directory, new Set(), () => ++checks > 1, () => true);
    assert.equal(removed.files, 0);
    assert.equal(readdirSync(directory).length, 1);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("changed staging file identity prevents deletion", () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-staging-cleanup-"));
  try {
    const path = join(directory, "FileSystemWritableStreamABC123");
    writeFileSync(path, "original");
    const removed = removeNewWritableStreams(directory, new Set(), () => false, () => {
      writeFileSync(path, "changed while inspecting");
      return true;
    });
    assert.equal(removed.files, 0);
    assert.equal(readFileSync(path, "utf8"), "changed while inspecting");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("staging cleanup rejects a redirected directory", () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-staging-cleanup-"));
  try {
    symlinkSync(directory, join(directory, "redirect"));
    assert.throws(() => removeNewWritableStreams(join(directory, "redirect"), new Set(),
      () => false, () => true), /owned directory/);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("best-effort removal keeps only what the OS refuses", () => {
  // A read-only directory stands in for macOS's protected profile folders:
  // its entry cannot be unlinked, so it and its ancestors stay, and every
  // sibling (the Vite copies, in a real run) is removed.
  const root = mkdtempSync(join(tmpdir(), "kandelo-best-effort-"));
  const locked = join(root, "profile", "Documents");
  mkdirSync(locked, { recursive: true });
  writeFileSync(join(locked, "kept"), "x");
  mkdirSync(join(root, "vite-copy", "deep"), { recursive: true });
  writeFileSync(join(root, "vite-copy", "deep", "snapshot"), "y".repeat(1024));
  writeFileSync(join(root, "profile", "cache"), "z");
  symlinkSync("/", join(root, "link-to-root"));
  chmodSync(locked, 0o500);
  try {
    const refused = removeTreeBestEffort(root);
    assert.deepEqual(refused, [join(locked, "kept")]);
    assert.equal(existsSync(join(root, "vite-copy")), false);
    assert.equal(existsSync(join(root, "profile", "cache")), false);
    assert.equal(existsSync(join(root, "link-to-root")), false);
    assert.equal(existsSync(join(locked, "kept")), true);
  } finally {
    chmodSync(locked, 0o700);
    rmSync(root, { recursive: true, force: true });
  }
});

test("best-effort removal refuses a directory swapped for a link while it is walked", () => {
  const root = mkdtempSync(join(tmpdir(), "kandelo-best-effort-swap-"));
  const outside = mkdtempSync(join(tmpdir(), "kandelo-best-effort-outside-"));
  try {
    mkdirSync(join(root, "walked"));
    writeFileSync(join(root, "walked", "a"), "x");
    writeFileSync(join(outside, "a"), "keep");
    const refused = removeTreeBestEffort(root, {
      afterList: (directory) => {
        if (directory !== join(root, "walked")) return;
        // The swap: the listed directory becomes a link to another tree
        // whose entries share its names.
        rmSync(directory, { recursive: true });
        symlinkSync(outside, directory);
      },
    });
    assert.ok(refused.includes(join(root, "walked")), String(refused));
    assert.equal(readFileSync(join(outside, "a"), "utf8"), "keep");
  } finally {
    rmSync(root, { recursive: true, force: true });
    rmSync(outside, { recursive: true, force: true });
  }
});

test("the run directory is trusted only by its real path under the worktree", () => {
  const worktree = mkdtempSync(join(tmpdir(), "kandelo-run-tmp-"));
  const elsewhere = mkdtempSync(join(tmpdir(), "kandelo-run-elsewhere-"));
  try {
    const scratch = join(worktree, ".scratch", "validation-scratch");
    mkdirSync(join(scratch, "run-1", "tmp"), { recursive: true });
    const env = (tmp: string, id = "run-1") => ({ TMPDIR: `${tmp}/`, KANDELO_PLAYWRIGHT_RUN_ID: id });
    const real = runTemporaryDirectory(env(join(scratch, "run-1", "tmp")), worktree);
    assert.ok(real?.endsWith(join(".scratch", "validation-scratch", "run-1", "tmp")), String(real));
    // tmp itself a link to another directory.
    mkdirSync(join(scratch, "run-2"));
    symlinkSync(elsewhere, join(scratch, "run-2", "tmp"));
    assert.equal(runTemporaryDirectory(env(join(scratch, "run-2", "tmp"), "run-2"), worktree), undefined);
    // An ancestor (the run directory) a link: the shape matches, the real path does not.
    mkdirSync(join(elsewhere, "tmp"));
    symlinkSync(elsewhere, join(scratch, "run-3"));
    assert.equal(runTemporaryDirectory(env(join(scratch, "run-3", "tmp"), "run-3"), worktree), undefined);
    // The id must name the run directory, never climb out of it.
    assert.equal(runTemporaryDirectory(env(join(scratch, "run-1", "tmp"), ".."), worktree), undefined);
    assert.equal(runTemporaryDirectory(env(join(scratch, "run-1", "tmp"), "run-2"), worktree), undefined);
    // Review 9b M7: each refusal is reported with its reason; a trusted
    // directory and a run without a run directory report nothing.
    const reasons: string[] = [];
    const report = (reason: string) => reasons.push(reason);
    runTemporaryDirectory(env(join(scratch, "run-2", "tmp"), "run-2"), worktree, report);
    runTemporaryDirectory(env(join(scratch, "run-3", "tmp"), "run-3"), worktree, report);
    runTemporaryDirectory(env(join(scratch, "run-1", "tmp"), ".."), worktree, report);
    runTemporaryDirectory(env(join(scratch, "run-1", "tmp")), worktree, report);
    runTemporaryDirectory({ TMPDIR: "/tmp" }, worktree, report);
    assert.equal(reasons.length, 3, reasons.join("\n"));
    assert.match(reasons[0]!, /symbolic link/);
    assert.match(reasons[1]!, /real path/);
    assert.match(reasons[2]!, /not a plain name/);
  } finally {
    rmSync(worktree, { recursive: true, force: true });
    rmSync(elsewhere, { recursive: true, force: true });
  }
});
