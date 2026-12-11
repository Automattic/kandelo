import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { materializePublicAsset } from "./run-browser.js";

test("browser benchmarks refresh stale public images from checked package bytes", () => {
  const root = mkdtempSync(join(tmpdir(), "kandelo-benchmark-assets-"));
  try {
    const source = join(root, "verified-image");
    const target = join(root, "app.kandelo-disk");
    writeFileSync(source, "current ABI image");
    writeFileSync(target, "old ABI image");
    const requests: string[] = [];
    const selected = materializePublicAsset("programs/app.kandelo-disk", "app.kandelo-disk", root, (request) => {
      requests.push(request);
      return source;
    });
    assert.deepEqual(requests, ["programs/app.kandelo-disk"]);
    assert.equal(selected.resolverSelectedPath, source);
    assert.equal(selected.selectedPath, target);
    assert.equal(readFileSync(target, "utf8"), "current ABI image");
    writeFileSync(source, "rebuilt ABI image");
    materializePublicAsset("programs/app.kandelo-disk", "app.kandelo-disk", root, () => source);
    assert.equal(readFileSync(target, "utf8"), "rebuilt ABI image");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("public copies cannot satisfy missing or rejected package authority", () => {
  const root = mkdtempSync(join(tmpdir(), "kandelo-benchmark-assets-"));
  try {
    writeFileSync(join(root, "app.kandelo-disk"), "unverified image");
    const selected = materializePublicAsset("programs/app.kandelo-disk", "app.kandelo-disk", root, () => null);
    assert.equal(selected.selectedPath, null);
    assert.throws(() => materializePublicAsset("programs/app.kandelo-disk", "app.kandelo-disk", root, () => {
      throw new Error("package provenance rejected");
    }), /package provenance rejected/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});


test("sealed read-only images can be refreshed repeatedly without changing source permissions", () => {
  const root = mkdtempSync(join(tmpdir(), "kandelo-benchmark-sealed-"));
  try {
    const source = join(root, "verified-image");
    writeFileSync(source, "sealed bytes");
    chmodSync(source, 0o444);
    for (let refresh = 0; refresh < 3; refresh++) {
      const selected = materializePublicAsset("programs/app.kandelo-disk", "app.kandelo-disk", root, () => source);
      assert.equal(readFileSync(selected.selectedPath!, "utf8"), "sealed bytes");
      assert.equal(statSync(source).mode & 0o777, 0o444);
    }
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test("the public copy of a sealed image stays writable for the image builder", () => {
  // The benchmark copies sealed (read-only) package bytes into
  // apps/browser-demos/public/, where standalone image builders can write the
  // same file. A read-only public copy made that rebuild fail with EACCES.
  const root = mkdtempSync(join(tmpdir(), "kandelo-benchmark-public-mode-"));
  try {
    const source = join(root, "verified-image");
    writeFileSync(source, "sealed bytes");
    chmodSync(source, 0o444);
    const selected = materializePublicAsset("programs/app.kandelo-disk", "app.kandelo-disk", root, () => source);
    assert.equal(statSync(selected.selectedPath!).mode & 0o777, 0o644);
    writeFileSync(selected.selectedPath!, "rebuilt by the image builder");
    assert.equal(readFileSync(selected.selectedPath!, "utf8"), "rebuilt by the image builder");
    assert.equal(statSync(source).mode & 0o777, 0o444);
  } finally { rmSync(root, { recursive: true, force: true }); }
});
