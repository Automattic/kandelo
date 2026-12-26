import { linkSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, expect, it } from "vitest";
import { copySessionSeedTrees } from "../src/vfs/session-seed";

let top: string;
let session: string;
let source: string;

beforeEach(() => {
  top = mkdtempSync(join(tmpdir(), "kandelo-session-seed-"));
  [session, source] = ["session", "source"].map((name) => join(top, name)) as [string, string];
  mkdirSync(session);
  mkdirSync(join(source, "suite"), { recursive: true });
});

afterEach(() => {
  rmSync(top, { recursive: true, force: true });
});

it("gives the guest its own files, also of what is hard linked elsewhere", () => {
  const outside = join(top, "outside");
  writeFileSync(outside, "seed");
  linkSync(outside, join(source, "suite/fixture"));
  const [first, second] = copySessionSeedTrees(
    [{ sourcePath: source, destinationPath: "/a" }, { sourcePath: source, destinationPath: "/b" }],
    session,
  );
  expect(first).toMatchObject({ mountPoint: "/a", nosuid: true });
  expect(second).toMatchObject({ mountPoint: "/b", nosuid: true });
  writeFileSync(outside, "changed");
  writeFileSync(join(first!.hostPath, "suite/fixture"), "guest");
  expect(readFileSync(join(second!.hostPath, "suite/fixture"), "utf8")).toBe("seed");
  expect(readFileSync(outside, "utf8")).toBe("changed");
});

it("refuses links, which could lead out of the copy, and what is no directory", () => {
  const copy = (sourcePath: string) => () => copySessionSeedTrees([{ sourcePath, destinationPath: "/a" }], session);
  writeFileSync(join(top, "file"), "");
  expect(copy("relative")).toThrow("absolute path of a directory");
  expect(copy(join(top, "file"))).toThrow("absolute path of a directory");
  symlinkSync("../file", join(source, "link"));
  expect(copy(source)).toThrow("symlink or unsupported special entry");
});
