import { describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { imageLazyReferences } from "../../scripts/vfs-image-lazy-references";
import { isExternalLazyReference } from "../src/vfs/vfs-asset-group-reference";

describe("an image's lazy references", () => {
  it("leave out files that load from an outside web address", () => {
    const fs = KandeloImageFs.create();
    const digest = "ab".repeat(32);
    fs.ensureDirRecursive("/usr/share");
    fs.registerLazyFile("/usr/share/program", "kandelo-lazy:programs/program.wasm", 7, 0o644, digest);
    fs.registerLazyFile("/usr/share/data", "https://demo.invalid/data.zip", 9, 0o644, digest);
    expect(imageLazyReferences(fs.exportContainer())).toEqual([
      { kind: "file", address: "kandelo-lazy:programs/program.wasm", bytes: 7 },
    ]);
  });

  it("count only an https address as outside", () => {
    expect(isExternalLazyReference("https://demo.invalid/data.zip")).toBe(true);
    for (const own of ["kandelo-lazy:programs/a.wasm", "binaries/programs/a.wasm", "http://demo.invalid/a", "https:a"]) {
      expect(isExternalLazyReference(own), own).toBe(false);
    }
  });
});
