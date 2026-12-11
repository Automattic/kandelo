import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { describe, expect, it } from "vitest";
import {
  readMariaDbTestResult,
  stageMariaDbTestSources,
  curatedMariaDbTestNames,
  useDeterministicMariaDbDumpDnsFixture,
} from "../../images/vfs/scripts/mariadb-test-source-copy";
import { readProductManifest } from "../../images/vfs/scripts/product-manifest";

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
    writeFileSync(join(root, "include", "have_debug.inc"), "# Upstream suite.pm checks the server build\n");
    for (const name of ["kill_mysqld.inc", "shutdown_mysqld.inc", "start_mysqld.inc"]) {
      writeFileSync(join(root, "include", name), "--write_line restart mysql.expect\n");
    }
    writeFileSync(join(root, "include", "have_stat_tables.inc"), "--echo check for statistics tables\n");
    writeFileSync(join(root, "include", "have_stat_tables.opt"), "--use-stat-tables='complementary'\n");
    writeFileSync(join(root, "include", "default_mysqld.cnf"), "[mysqld]\nuse_stat_tables=preferably\n");
    writeFileSync(join(root, "std_data", "fixture.dat"), "fixture");
    for (const entry of readProductManifest("mariadb-test#fixtures")) {
      if (entry.kind === "node" && entry.type === "f" && entry.artifactSource) {
        const path = join(root, entry.artifactSource);
        mkdirSync(dirname(path), { recursive: true });
        writeFileSync(path, "required fixture");
      }
    }
    run(root, join(root, "staged"));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

describe("MariaDB test source closure", () => {
  it("uses a reserved dump hostname and preserves the fixture bytes", () => {
    const legacyPrefix = Buffer.from([0xc4, 0x0a]);
    const options = Buffer.from([
      "--replace_regex /mariadb-dump\\.exe/mariadb-dump/ /'unknownhost' \\(.*\\)/'unknownhost'/",
      "--error 2",
      "--exec $MYSQL_DUMP -hunknownhost --dump-slave nulldb 2>&1",
      "",
    ].join("\n"));
    const input = Buffer.concat([legacyPrefix, options]);
    const result = Buffer.from(useDeterministicMariaDbDumpDnsFixture(input));
    expect(result.subarray(0, 2)).toEqual(legacyPrefix);
    expect(result.subarray(2).toString()).toContain("-hunknownhost.invalid --dump-slave");
    expect(result.subarray(2).toString()).toContain("/'unknownhost\\.invalid' \\(.*\\)/'unknownhost'/");
    expect(result.subarray(2).toString()).toContain("--error 2");
  });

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
      expect(readFileSync(join(stage, "suite/binlog/include/binlog_xa_prepare_connection.inc"), "utf8")).toBe(
        "required fixture",
      );
    });
  });

  it("delegates guest server control to the stock runner", () => {
    withMariaDbSource((root, stage) => {
      stageMariaDbTestSources(root, stage, { includeAll: false, curatedTests: ["selected"] });

      for (const name of ["kill_mysqld.inc", "shutdown_mysqld.inc", "start_mysqld.inc"]) {
        const searchPath = join("include", name);
        expect(readFileSync(join(stage, searchPath), "utf8")).toBe(
          "--skip Requires mysql-test-run server supervision\n--write_line restart mysql.expect\n",
        );
        expect(readFileSync(join(root, searchPath), "utf8")).toBe("--write_line restart mysql.expect\n");
      }
    });
  });

  it("keeps the upstream debug-build requirement in the packaged fixture", () => {
    withMariaDbSource((root, stage) => {
      stageMariaDbTestSources(root, stage, { includeAll: false, curatedTests: ["selected"] });

      const original = readFileSync(join(root, "include/have_debug.inc"), "utf8");
      const staged = readFileSync(join(stage, "include/have_debug.inc"), "utf8");
      expect(staged.startsWith(original)).toBe(true);
      expect(staged).toContain("information_schema.GLOBAL_VARIABLES WHERE VARIABLE_NAME = 'DEBUG_DBUG'");
      expect(staged).toContain("--skip Requires debug build");
      expect(original).not.toContain("--skip");
    });
  });

  it("applies the upstream statistics option and restores the configured server default between cases", () => {
    withMariaDbSource((root, stage) => {
      stageMariaDbTestSources(root, stage, { includeAll: false, curatedTests: ["selected"] });

      const stagedInclude = readFileSync(join(stage, "include/have_stat_tables.inc"), "utf8");
      expect(stagedInclude).toMatch(/^--echo check for statistics tables/);
      expect(stagedInclude).toContain("SET GLOBAL use_stat_tables = 'complementary';");
      expect(stagedInclude).toContain("SET SESSION use_stat_tables = 'complementary';");
      expect(readFileSync(join(stage, "include/kandelo-reset-stat-tables.inc"), "utf8")).toBe(
        "SET GLOBAL use_stat_tables = 'preferably';\n",
      );
      expect(readFileSync(join(root, "include/have_stat_tables.inc"), "utf8")).toBe(
        "--echo check for statistics tables\n",
      );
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

  it("compares the mysql.user EXPLAIN plan independently of bootstrap accounts", () => {
    withMariaDbSource((root, stage) => {
      const query = "EXPLAIN UPDATE v1, mysql.user SET v1.a = v1.a + 1;";
      const unrelated = "1\tSIMPLE\tt1\tALL\tNULL\tNULL\tNULL\tNULL\t3\t";
      const heading = "id\tselect_type\ttable\ttype\tpossible_keys\tkey\tkey_len\tref\trows\tExtra";
      const test = join(root, "main", "explain_non_select.test");
      const expected = join(root, "main", "explain_non_select.result");
      writeFileSync(test, `${query}\nDROP TABLE t1;\n`);
      writeFileSync(expected, [
        unrelated,
        query,
        heading,
        "1\tSIMPLE\tt1\tALL\tNULL\tNULL\tNULL\tNULL\t2\t",
        "1\tSIMPLE\tglobal_priv\tindex\tNULL\tPRIMARY\t420\tNULL\t5\tUsing index",
        "",
      ].join("\n"));

      stageMariaDbTestSources(root, stage, {
        includeAll: true,
        curatedTests: [],
      });
      expect(readFileSync(test, "utf8")).toBe(`${query}\nDROP TABLE t1;\n`);
      expect(readFileSync(join(stage, "main", "explain_non_select.test"), "utf8")).toContain(
        `--replace_column 9 #\n${query}\nDROP TABLE t1;\n`,
      );
      expect(Buffer.from(readMariaDbTestResult(expected)).toString("utf8")).toBe([
        unrelated,
        query,
        heading,
        "1\tSIMPLE\tt1\tALL\tNULL\tNULL\tNULL\tNULL\t#\t",
        "1\tSIMPLE\tglobal_priv\tindex\tNULL\tPRIMARY\t420\tNULL\t#\tUsing index",
        "",
      ].join("\n"));
    });
  });

  it("normalizes estimates only for the hostname-dependent selectivity query", () => {
    withMariaDbSource((root, stage) => {
      const query = "EXPLAIN\nSELECT * FROM t1 AS a NATURAL JOIN t1 AS b;";
      const heading = "id\tselect_type\ttable\ttype\tpossible_keys\tkey\tkey_len\tref\trows\tExtra";
      const a = "1\tSIMPLE\ta\tALL\tNULL\tNULL\tNULL\tNULL\t";
      const b = "1\tSIMPLE\tb\thash_ALL\tNULL\t#hash#$hj\t612\ttest.a.Host\t";
      const expected = join(root, "main", "selectivity_no_engine.result");
      const next = "\nDROP TABLE t1,t2,t3;\n";
      writeFileSync(join(root, "main", "selectivity_no_engine.test"), query + next);
      writeFileSync(expected, `${query}\n${heading}\n${a}5\tUsing where\n${b}5\tUsing join buffer${next}`);

      stageMariaDbTestSources(root, stage, {
        includeAll: true,
        curatedTests: [],
      });
      expect(readFileSync(join(stage, "main", "selectivity_no_engine.test"), "utf8")).toContain(
        "--replace_column 9 #\n" + query + next,
      );
      expect(Buffer.from(readMariaDbTestResult(expected)).toString("utf8")).toBe(
        `${query}\n${heading}\n${a}#\tUsing where\n${b}#\tUsing join buffer${next}`,
      );
    });
  });

  it("checks both dump streams with the original exit expectation", () => {
    withMariaDbSource((root, stage) => {
      const command = "--exec $MYSQL_DUMP --compact --master-data=2 test";
      const fixture = "mysqldump-no-binlog.test";
      const dumpPosition = "--replace_regex /MASTER_LOG_POS=[0-9]+/XX/";
      const executableName = "--replace_result mariadb-dump.exe mariadb-dump";
      const source = `${dumpPosition}\n${executableName}\n--error 2\n${command} 2>&1\n`;
      writeFileSync(join(root, "main", fixture), source);

      stageMariaDbTestSources(root, stage, { includeAll: true, curatedTests: [] });
      const staged = readFileSync(join(stage, "main", fixture), "utf8");
      const prefix = "$MYSQLTEST_VARDIR/mysqldump-no-binlog";
      expect(staged).toContain(`--error 2\n${command} > "${prefix}.stdout" 2> "${prefix}.stderr"\n`);
      expect(staged).toContain(`${executableName}\n--cat_file ${prefix}.stderr\n`);
      expect(staged).toContain(`${dumpPosition}\n--cat_file ${prefix}.stdout\n`);
      expect(staged).toContain(`--remove_file ${prefix}.stderr\n--remove_file ${prefix}.stdout\n`);
      expect(readFileSync(join(root, "main", fixture), "utf8")).toBe(source);
    });
  });

  it("compares both client streams and leaves the exit assertions intact", () => {
    withMariaDbSource((root, stage) => {
      const delimiter = '--exec $MYSQL test < "./main/mysql_delimiter.sql"';
      const sandbox = [
        String.raw`select 1; \! echo foo; select 0`,
        String.raw`select 2; \T echo foo; select 0`,
        String.raw`select 3; \. echo.foo; select 0`,
      ].map(query => `--exec $MYSQL --sandbox -Ne "${query}"`);
      const source = [
        '--exec $MYSQL test 2>&1 < "./main/mysql_delimiter.sql"',
        ...sandbox.flatMap(command => ["--error 1", `${command} 2>&1`]),
        "SELECT 4;",
        "",
      ].join("\n");
      const fixture = join(root, "main/mysql.test");
      writeFileSync(fixture, source);

      stageMariaDbTestSources(root, stage, { includeAll: true, curatedTests: [] });
      const prefix = "$MYSQLTEST_VARDIR/mysql-client";
      const capture = [
        `> "${prefix}.stdout" 2> "${prefix}.stderr"`,
        `--cat_file ${prefix}.stderr`,
        `--cat_file ${prefix}.stdout`,
        `--remove_file ${prefix}.stderr`,
        `--remove_file ${prefix}.stdout`,
      ].join("\n");
      expect(readFileSync(join(stage, "main/mysql.test"), "utf8")).toBe([
        `${delimiter} ${capture}`,
        ...sandbox.flatMap(command => ["--error 1", `${command} ${capture}`]),
        "SELECT 4;",
        "",
      ].join("\n"));
      expect(readFileSync(fixture, "utf8")).toBe(source);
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
