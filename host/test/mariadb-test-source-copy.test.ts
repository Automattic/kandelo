import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";
import {
  stageMariaDbTestSources,
  curatedMariaDbTestNames,
} from "../../images/vfs/scripts/mariadb-test-source-copy";

function withMariaDbSource(run: (root: string, stage: string) => void): void {
  const root = mkdtempSync(join(tmpdir(), "mariadb-test-source-"));
  try {
    mkdirSync(join(root, "main"));
    mkdirSync(join(root, "include"));
    mkdirSync(join(root, "std_data"));
    writeFileSync(join(root, "main", "selected.test"), "selected");
    writeFileSync(join(root, "main", "other.test"), "other");
    writeFileSync(join(root, "main", "helper.inc"), "sibling include");
    writeFileSync(join(root, "main", "fixture.sql"), "sibling SQL");
    writeFileSync(join(root, "main", "README"), "not a test");
    writeFileSync(join(root, "include", "helper.inc"), "include");
    writeFileSync(join(root, "std_data", "fixture.dat"), "fixture");
    run(root, join(root, "staged"));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

describe("MariaDB test source closure", () => {
  it("keeps the artifact and browser runner on one curated selection", () => {
    const repoRoot = resolve(import.meta.dirname, "../..");
    const runner = readFileSync(
      join(repoRoot, "scripts/run-browser-mariadb-tests.sh"),
      "utf8",
    );
    const names = curatedMariaDbTestNames();
    expect(names).toContain("bad_frm_crash_5029");
    expect(new Set(names).size).toBe(names.length);
    expect(runner).toContain("curatedMariaDbTestNames()");
  });

  it("copies every curated test and both required fixture trees", () => {
    withMariaDbSource((root, stage) => {
      expect(stageMariaDbTestSources(root, stage, {
        includeAll: false,
        curatedTests: ["selected"],
      })).toBe(1);

      expect(readFileSync(join(stage, "main/selected.test"), "utf8")).toBe("selected");
      expect(() => readFileSync(join(stage, "main/other.test"))).toThrow();
      expect(() => readFileSync(join(stage, "main/helper.inc"))).toThrow();
      expect(readFileSync(join(stage, "include/helper.inc"), "utf8")).toBe("include");
      expect(readFileSync(join(stage, "std_data/fixture.dat"), "utf8")).toBe("fixture");
    });
  });

  it("copies all tests and their sibling fixtures in all-tests mode", () => {
    withMariaDbSource((root, stage) => {
      expect(stageMariaDbTestSources(root, stage, {
        includeAll: true,
        curatedTests: [],
      })).toBe(2);

      expect(readFileSync(join(stage, "main/selected.test"), "utf8")).toBe("selected");
      expect(readFileSync(join(stage, "main/other.test"), "utf8")).toBe("other");
      expect(readFileSync(join(stage, "main/helper.inc"), "utf8")).toBe("sibling include");
      expect(readFileSync(join(stage, "main/fixture.sql"), "utf8")).toBe("sibling SQL");
      expect(() => readFileSync(join(stage, "main/README"))).toThrow();
    });
  });

  it("rejects a missing declared curated test", () => {
    withMariaDbSource((root, stage) => {
      unlinkSync(join(root, "main", "selected.test"));

      expect(() => stageMariaDbTestSources(root, stage, {
        includeAll: false,
        curatedTests: ["selected"],
      })).toThrow(/selected\.test/);
    });
  });

  it("rejects a non-regular .test source", () => {
    withMariaDbSource((root, stage) => {
      unlinkSync(join(root, "main", "selected.test"));
      mkdirSync(join(root, "main", "selected.test"));

      expect(() => stageMariaDbTestSources(root, stage, {
        includeAll: false,
        curatedTests: ["selected"],
      })).toThrow(/MariaDB test source entry is not a regular file/);
    });
  });

  it.each(["include", "std_data"] as const)(
    "rejects a missing required %s fixture tree",
    (fixtureName) => {
      withMariaDbSource((root, stage) => {
        rmSync(join(root, fixtureName), { recursive: true });

        expect(() => stageMariaDbTestSources(root, stage, {
          includeAll: false,
          curatedTests: ["selected"],
        })).toThrow();
      });
    },
  );

  it.each(["include", "std_data"] as const)(
    "rejects an empty required %s fixture tree",
    (fixtureName) => {
      withMariaDbSource((root, stage) => {
        rmSync(join(root, fixtureName), { recursive: true });
        mkdirSync(join(root, fixtureName));

        expect(() => stageMariaDbTestSources(root, stage, {
          includeAll: false,
          curatedTests: ["selected"],
        })).toThrow(/Required MariaDB test fixture tree is empty/);
      });
    },
  );
});
